use std::fmt;
use std::fs::{self, File};
use std::io;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use objc2_foundation::{
    NSSearchPathDirectory, NSSearchPathDomainMask, NSSearchPathForDirectoriesInDomains,
};

pub const DEFAULT_PORT: u16 = 8848;
const STOP_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug)]
pub enum NacosError {
    BundledRuntimeMissing,
    StartFailed(String),
    StopFailed(String),
    InvalidConfiguration(String),
    Io(String),
}

impl fmt::Display for NacosError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NacosError::BundledRuntimeMissing => {
                write!(f, "App 内未找到内置的 Nacos 运行时，请检查资源打包。")
            }
            NacosError::StartFailed(detail) => write!(f, "启动 Nacos 失败：\n{}", detail),
            NacosError::StopFailed(detail) => write!(f, "停止 Nacos 失败：\n{}", detail),
            NacosError::InvalidConfiguration(detail) => {
                write!(f, "配置无效：{}", detail)
            }
            NacosError::Io(detail) => write!(f, "{}", detail),
        }
    }
}

impl From<io::Error> for NacosError {
    fn from(error: io::Error) -> Self {
        NacosError::Io(error.to_string())
    }
}

/// 用户可编辑的运行配置，持久化在 Application Support/Nacos/nacos.properties。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NacosSettings {
    pub port: u16,
    pub xms_mb: u32,
    pub xmx_mb: u32,
    pub standalone: bool,
    pub auth_enabled: bool,
    pub context_path: String,
}

impl Default for NacosSettings {
    fn default() -> Self {
        Self {
            port: DEFAULT_PORT,
            xms_mb: 16,
            xmx_mb: 64,
            standalone: true,
            auth_enabled: false,
            context_path: "/nacos".to_string(),
        }
    }
}

impl NacosSettings {
    pub fn validate(&self) -> Result<(), NacosError> {
        if self.port < 1024 {
            return Err(NacosError::InvalidConfiguration(
                "端口需在 1024-65535 之间".to_string(),
            ));
        }
        if self.xms_mb < 16 {
            return Err(NacosError::InvalidConfiguration(
                "最小堆内存（Xms）不能小于 16 MB".to_string(),
            ));
        }
        if self.xmx_mb < self.xms_mb {
            return Err(NacosError::InvalidConfiguration(
                "最大堆内存（Xmx）不能小于最小堆内存（Xms）".to_string(),
            ));
        }
        if self.xmx_mb > 8192 {
            return Err(NacosError::InvalidConfiguration(
                "最大堆内存（Xmx）不能超过 8192 MB".to_string(),
            ));
        }
        if !self.context_path.starts_with('/') {
            return Err(NacosError::InvalidConfiguration(
                "上下文路径必须以 / 开头".to_string(),
            ));
        }
        Ok(())
    }

    fn parse(text: &str) -> Self {
        let mut settings = Self::default();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "port" => {
                    if let Ok(port) = value.parse() {
                        settings.port = port;
                    }
                }
                "xms_mb" => {
                    if let Ok(xms) = value.parse() {
                        settings.xms_mb = xms;
                    }
                }
                "xmx_mb" => {
                    if let Ok(xmx) = value.parse() {
                        settings.xmx_mb = xmx;
                    }
                }
                "standalone" => settings.standalone = value != "false",
                "auth_enabled" => settings.auth_enabled = value == "true",
                "context_path" if !value.is_empty() => {
                    settings.context_path = value.to_string();
                }
                _ => {}
            }
        }
        settings
    }

    fn serialize(&self) -> String {
        format!(
            "# Nacos 启动配置（由 Nacos 菜单栏应用维护）\n\
             port={}\n\
             xms_mb={}\n\
             xmx_mb={}\n\
             standalone={}\n\
             auth_enabled={}\n\
             context_path={}\n",
            self.port,
            self.xms_mb,
            self.xmx_mb,
            self.standalone,
            self.auth_enabled,
            self.context_path
        )
    }
}

struct RunningProcess {
    child: Child,
    port: u16,
    context_path: String,
}

/// 管理内置 Nacos：JRE 与 Nacos 服务端直接使用 App 包内资源，
/// 仅将可写配置/日志/数据释放到 Application Support。
pub struct NacosManager {
    data_root: PathBuf,
    conf_directory: PathBuf,
    logs_directory: PathBuf,
    data_directory: PathBuf,
    settings_file: PathBuf,
    bundled_nacos_directory: PathBuf,
    bundled_jre_directory: PathBuf,
    process: Option<RunningProcess>,
}

impl NacosManager {
    pub fn new(runtime_resources: PathBuf) -> Self {
        let data_root = application_support_directory().join("Nacos");
        Self {
            conf_directory: data_root.join("conf"),
            logs_directory: data_root.join("logs"),
            data_directory: data_root.join("data"),
            settings_file: data_root.join("nacos.properties"),
            bundled_nacos_directory: runtime_resources.join("nacos"),
            bundled_jre_directory: runtime_resources.join("jre"),
            data_root,
            process: None,
        }
    }

    // MARK: - 路径

    pub fn data_root(&self) -> &Path {
        &self.data_root
    }

    pub fn logs_directory(&self) -> &Path {
        &self.logs_directory
    }

    fn java_executable(&self) -> PathBuf {
        self.bundled_jre_directory
            .join("Contents/Home/bin/java")
    }

    fn server_jar(&self) -> PathBuf {
        self.bundled_nacos_directory.join("nacos-server.jar")
    }

    // MARK: - 配置

    pub fn settings(&self) -> NacosSettings {
        fs::read_to_string(&self.settings_file)
            .map(|text| NacosSettings::parse(&text))
            .unwrap_or_default()
    }

    pub fn save_settings(&self, settings: &NacosSettings) -> Result<(), NacosError> {
        settings.validate()?;
        write_atomic(&self.settings_file, settings.serialize().as_bytes())?;
        self.apply_settings_to_configuration(settings)?;
        Ok(())
    }

    /// 将应用级配置写入 application.properties，保留其余原有内容。
    fn apply_settings_to_configuration(&self, settings: &NacosSettings) -> Result<(), NacosError> {
        let config_path = self.conf_directory.join("application.properties");
        let existing = fs::read_to_string(&config_path).unwrap_or_default();
        let mut lines: Vec<String> = existing.lines().map(|l| l.to_string()).collect();
        let mut overrides = vec![
            ("server.port".to_string(), settings.port.to_string()),
            (
                "server.servlet.contextPath".to_string(),
                settings.context_path.clone(),
            ),
            (
                "nacos.core.auth.enabled".to_string(),
                settings.auth_enabled.to_string(),
            ),
        ];

        if settings.auth_enabled {
            // 开启鉴权时 Nacos 2.x 要求提供 token 密钥与服务端身份标识，缺失时自动补齐
            overrides.extend(auth_defaults_from(&lines));
        }

        for (key, value) in overrides {
            let assignment = format!("{}={}", key, value);
            let prefix = format!("{}=", key);
            let mut replaced = false;
            for line in lines.iter_mut() {
                let trimmed = line.trim_start();
                if trimmed.starts_with('#') {
                    continue;
                }
                if trimmed.starts_with(&prefix) {
                    *line = assignment.clone();
                    replaced = true;
                    break;
                }
            }
            if !replaced {
                lines.push(assignment);
            }
        }
        let mut text = lines.join("\n");
        text.push('\n');
        write_atomic(&config_path, text.as_bytes())?;
        Ok(())
    }

    // MARK: - 首次安装

    pub fn prepare_runtime(&self) -> Result<(), NacosError> {
        let bundled_java = self.java_executable();
        let bundled_jar = self.server_jar();
        if !bundled_java.exists() || !bundled_jar.exists() {
            return Err(NacosError::BundledRuntimeMissing);
        }

        fs::create_dir_all(&self.data_root)?;
        fs::create_dir_all(&self.conf_directory)?;
        fs::create_dir_all(&self.logs_directory)?;
        fs::create_dir_all(&self.data_directory)?;

        let bundled_conf = self.bundled_nacos_directory.join("conf");
        sync_configuration(&bundled_conf, &self.conf_directory)?;

        let settings = self.settings();
        if !self.settings_file.exists() {
            write_atomic(&self.settings_file, settings.serialize().as_bytes())?;
        }
        self.apply_settings_to_configuration(&settings)?;
        Ok(())
    }

    // MARK: - 状态

    fn reap_exited_child(&mut self) {
        let exited = match self.process.as_mut() {
            Some(process) => match process.child.try_wait() {
                Ok(Some(_)) => true,
                Ok(None) => false,
                Err(_) => true,
            },
            None => false,
        };
        if exited {
            self.process = None;
        }
    }

    pub fn is_running(&mut self) -> bool {
        self.reap_exited_child();
        if self.process.is_some() {
            return true;
        }
        if let Some(pid) = self.pid_from_file() {
            return process_is_alive(pid);
        }
        false
    }

    pub fn pid(&mut self) -> Option<u32> {
        self.reap_exited_child();
        if let Some(process) = &self.process {
            return Some(process.child.id());
        }
        self.pid_from_file()
    }

    fn pid_from_file(&self) -> Option<u32> {
        let text = fs::read_to_string(self.data_root.join("nacos.pid")).ok()?;
        text.trim().parse().ok()
    }

    pub fn active_port(&mut self) -> u16 {
        if let Some(process) = &self.process {
            if process_is_alive(process.child.id()) {
                return process.port;
            }
        }
        self.settings().port
    }

    pub fn active_context_path(&mut self) -> String {
        if let Some(process) = &self.process {
            if process_is_alive(process.child.id()) {
                return process.context_path.clone();
            }
        }
        self.settings().context_path
    }

    /// 端口是否已被其他进程占用。
    fn port_in_use(port: u16) -> bool {
        TcpStream::connect_timeout(
            &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
            Duration::from_millis(300),
        )
        .is_ok()
    }

    // MARK: - 进程控制

    pub fn start(&mut self) -> Result<bool, NacosError> {
        self.prepare_runtime()?;
        if self.is_running() {
            return Ok(false);
        }

        let settings = self.settings();
        settings.validate()?;

        if Self::port_in_use(settings.port) {
            return Err(NacosError::StartFailed(format!(
                "端口 {} 已被占用，请关闭占用该端口的程序或在配置中更换端口。",
                settings.port
            )));
        }

        // 清理可能残留的 pid 文件
        let _ = fs::remove_file(self.data_root.join("nacos.pid"));

        let start_out_path = self.logs_directory.join("start.out");
        let start_out = File::create(&start_out_path)
            .map_err(|error| NacosError::StartFailed(error.to_string()))?;
        let start_out_err = start_out
            .try_clone()
            .map_err(|error| NacosError::StartFailed(error.to_string()))?;

        let conf_argument = format!("file:{}/", path_string(&self.conf_directory));
        let logback_argument = format!(
            "file:{}",
            path_string(&self.conf_directory.join("nacos-logback.xml"))
        );
        let home_argument = format!("-Dnacos.home={}", path_string(&self.data_root));
        let loader_argument = format!(
            "-Dloader.path={}",
            path_string(&self.bundled_nacos_directory)
        );
        let heap_min = format!("-Xms{}m", settings.xms_mb);
        let heap_max = format!("-Xmx{}m", settings.xmx_mb);
        let standalone = format!("-Dnacos.standalone={}", settings.standalone);

        let mut command = Command::new(self.java_executable());
        command
            .current_dir(&self.data_root)
            .arg(&heap_min)
            .arg(&heap_max)
            .arg("-Xss640k")
            .arg("-XX:+UseSerialGC")
            .arg("-XX:ActiveProcessorCount=2")
            .arg("-XX:MaxMetaspaceSize=128m")
            .arg("-XX:ReservedCodeCacheSize=24m")
            .arg("-XX:TieredStopAtLevel=1")
            .arg("-XX:CICompilerCount=1")
            .arg("-Dfile.encoding=UTF-8")
            .arg("-Djava.awt.headless=true")
            .arg(&standalone)
            .arg(&home_argument)
            .arg(&loader_argument)
            .arg("-jar")
            .arg(self.server_jar())
            .arg(format!(
                "--spring.config.additional-location={}",
                conf_argument
            ))
            .arg(format!("--logging.config={}", logback_argument))
            .arg("--server.max-http-header-size=524288")
            .arg("nacos.nacos")
            .stdin(Stdio::null())
            .stdout(Stdio::from(start_out))
            .stderr(Stdio::from(start_out_err));

        let child = command
            .spawn()
            .map_err(|error| NacosError::StartFailed(error.to_string()))?;
        let pid = child.id();
        let _ = write_atomic(
            &self.data_root.join("nacos.pid"),
            format!("{}\n", pid).as_bytes(),
        );

        self.process = Some(RunningProcess {
            child,
            port: settings.port,
            context_path: settings.context_path,
        });
        Ok(true)
    }

    pub fn stop(&mut self) -> Result<(), NacosError> {
        let Some(pid) = self.pid() else {
            self.process = None;
            let _ = fs::remove_file(self.data_root.join("nacos.pid"));
            return Ok(());
        };

        send_signal(pid, libc::SIGTERM);
        self.wait_for_exit(pid, STOP_TIMEOUT);
        if self.process_alive(pid) {
            send_signal(pid, libc::SIGKILL);
            self.wait_for_exit(pid, Duration::from_secs(3));
        }
        if self.process_alive(pid) {
            return Err(NacosError::StopFailed(format!("进程 {} 无法终止", pid)));
        }

        self.process = None;
        let _ = fs::remove_file(self.data_root.join("nacos.pid"));
        Ok(())
    }

    /// 等待进程退出；自己启动的子进程需先通过 try_wait 回收僵尸状态。
    fn wait_for_exit(&mut self, pid: u32, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            self.reap_exited_child();
            if self.process.is_none() {
                // 子进程已被回收，确认不再是本进程的子进程即可返回。
                return;
            }
            if !process_is_alive(pid) {
                return;
            }
            thread::sleep(Duration::from_millis(200));
        }
        self.reap_exited_child();
    }

    fn process_alive(&mut self, pid: u32) -> bool {
        self.reap_exited_child();
        process_is_alive(pid)
    }

    pub fn restart(&mut self) -> Result<(), NacosError> {
        self.stop()?;
        self.start()?;
        Ok(())
    }

}

/// 开启鉴权时补齐 Nacos 必需的两个配置：
/// 1. nacos.core.auth.plugin.nacos.token.secret.key（Base64 编码、至少 32 字节明文）
/// 2. nacos.core.auth.server.identity.key / value（服务端间身份标识）
/// 已存在非空值时沿用，避免覆盖用户自行配置的密钥。
fn auth_defaults_from(lines: &[String]) -> Vec<(String, String)> {
    let mut defaults = Vec::new();
    let current = |key: &str| -> Option<String> {
        lines.iter().find_map(|line| {
            let trimmed = line.trim_start();
            if trimmed.starts_with('#') {
                return None;
            }
            let (name, value) = trimmed.split_once('=')?;
            if name.trim() == key {
                let value = value.trim();
                if value.is_empty() {
                    None
                } else {
                    Some(value.to_string())
                }
            } else {
                None
            }
        })
    };

    if current("nacos.core.auth.plugin.nacos.token.secret.key").is_none() {
        // 默认密钥仅用于本地开发环境，正式环境请在 application.properties 中替换为自己的密钥
        defaults.push((
            "nacos.core.auth.plugin.nacos.token.secret.key".to_string(),
            "VG9wTW9kZWFoTmFjb3NBdXRoU2VjcmV0S2V5Rm9yTG9jYWxEZXYyMDI2".to_string(),
        ));
    }
    if current("nacos.core.auth.server.identity.key").is_none() {
        defaults.push((
            "nacos.core.auth.server.identity.key".to_string(),
            "nacos".to_string(),
        ));
    }
    if current("nacos.core.auth.server.identity.value").is_none() {
        defaults.push((
            "nacos.core.auth.server.identity.value".to_string(),
            "nacos".to_string(),
        ));
    }
    defaults
}

fn path_string(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn send_signal(pid: u32, signal: i32) {
    unsafe {
        libc::kill(pid as i32, signal);
    }
}

fn process_is_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

fn application_support_directory() -> PathBuf {
    let paths = NSSearchPathForDirectoriesInDomains(
        NSSearchPathDirectory::ApplicationSupportDirectory,
        NSSearchPathDomainMask::UserDomainMask,
        true,
    );
    if let Some(first) = paths.firstObject() {
        return PathBuf::from(first.to_string());
    }
    let home = std::env::var("HOME").unwrap_or_default();
    PathBuf::from(home)
        .join("Library")
        .join("Application Support")
}

fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let unique = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temp_name = format!(
        ".{}.tmp-{}-{}",
        path.file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default(),
        std::process::id(),
        unique
    );
    let temp_path = path.with_file_name(temp_name);
    fs::write(&temp_path, data)?;
    match fs::rename(&temp_path, path) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = fs::remove_file(&temp_path);
            Err(error)
        }
    }
}

fn copy_recursive(source: &Path, destination: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(source)?;
    if metadata.file_type().is_dir() {
        fs::create_dir_all(destination)?;
        for entry in fs::read_dir(source)? {
            let entry = entry?;
            copy_recursive(&entry.path(), &destination.join(entry.file_name()))?;
        }
        fs::set_permissions(destination, metadata.permissions())?;
    } else if metadata.file_type().is_symlink() {
        let target = fs::read_link(source)?;
        std::os::unix::fs::symlink(target, destination)?;
    } else {
        fs::copy(source, destination)?;
        fs::set_permissions(destination, metadata.permissions())?;
    }
    Ok(())
}

fn remove_path_if_exists(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_dir() {
                fs::remove_dir_all(path)
            } else {
                fs::remove_file(path)
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// 首次释放内置默认配置；内置配置升级时备份并覆盖，用户运行配置由 nacos.properties 维护。
fn sync_configuration(bundled_conf: &Path, conf_directory: &Path) -> io::Result<()> {
    fs::create_dir_all(conf_directory)?;
    let marker = conf_directory.join(".bundled-conf-marker");
    let bundled_snapshot = snapshot_directory(bundled_conf)?;
    let previous = fs::read_to_string(&marker).unwrap_or_default();
    let bundled_changed = previous != bundled_snapshot;

    for entry in fs::read_dir(bundled_conf)?.flatten() {
        let file_name = entry.file_name();
        let destination = conf_directory.join(&file_name);
        let exists = destination.exists();

        if !exists {
            copy_recursive(&entry.path(), &destination)?;
        } else if bundled_changed && !previous.is_empty() && file_name == "application.properties" {
            let backup_dir = conf_directory.join("backup");
            fs::create_dir_all(&backup_dir)?;
            let backup_file = backup_dir.join(format!(
                "application.properties.{}",
                timestamp()
            ));
            copy_recursive(&destination, &backup_file)?;
            remove_path_if_exists(&destination)?;
            copy_recursive(&entry.path(), &destination)?;
        }
    }
    write_atomic(&marker, bundled_snapshot.as_bytes())?;
    Ok(())
}

fn snapshot_directory(directory: &Path) -> io::Result<String> {
    let mut files: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(directory)?.flatten() {
        if entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
            files.push(entry.path());
        }
    }
    files.sort();
    let mut result = String::new();
    for file in files {
        let name = file
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let metadata = fs::metadata(&file)?;
        let len = metadata.len();
        let modified = metadata
            .modified()
            .ok()
            .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        result.push_str(&format!("{}:{}:{};", name, len, modified));
    }
    Ok(result)
}

fn timestamp() -> String {
    let seconds = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    seconds.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn temp_root(prefix: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!("{}-{}-{}", prefix, std::process::id(), unique));
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn test_manager(root: &Path, bundled: PathBuf) -> NacosManager {
        NacosManager {
            data_root: root.to_path_buf(),
            conf_directory: root.join("conf"),
            logs_directory: root.join("logs"),
            data_directory: root.join("data"),
            settings_file: root.join("nacos.properties"),
            bundled_nacos_directory: bundled.clone(),
            bundled_jre_directory: bundled,
            process: None,
        }
    }

    fn make_bundled(root: &Path) -> PathBuf {
        let bundled = root.join("bundled");
        let nacos = bundled.join("nacos");
        let jre_bin = bundled.join("jre/Contents/Home/bin");
        fs::create_dir_all(&nacos).unwrap();
        fs::create_dir_all(&jre_bin).unwrap();
        fs::write(nacos.join("nacos-server.jar"), b"fake-jar").unwrap();
        fs::create_dir_all(nacos.join("conf")).unwrap();
        fs::write(nacos.join("conf/application.properties"), "server.port=8848\n").unwrap();
        let java = jre_bin.join("java");
        fs::write(&java, b"#!/bin/bash\n").unwrap();
        fs::set_permissions(&java, fs::Permissions::from_mode(0o755)).unwrap();
        bundled
    }

    #[test]
    fn settings_round_trip_and_validation() {
        let settings = NacosSettings {
            port: 9848,
            xms_mb: 32,
            xmx_mb: 128,
            standalone: true,
            auth_enabled: true,
            context_path: "/nacos".to_string(),
        };
        settings.validate().unwrap();
        let parsed = NacosSettings::parse(&settings.serialize());
        assert_eq!(parsed, settings);

        assert!(NacosSettings { port: 80, ..settings.clone() }.validate().is_err());
        assert!(NacosSettings { xms_mb: 128, xmx_mb: 64, ..settings.clone() }.validate().is_err());
        assert!(NacosSettings { context_path: "nacos".to_string(), ..settings.clone() }.validate().is_err());
    }

    #[test]
    fn prepare_runtime_syncs_conf_and_settings() {
        let root = temp_root("nacos-manager");
        let bundled = make_bundled(&root);
        let mut manager = test_manager(&root.join("data"), bundled);
        // 测试用目录结构中，源码设置的是 bundled_nacos_directory = bundled.join("nacos")，
        // test_manager 直接把 bundled 传入二者；这里改为分别指向实际目录。
        manager.bundled_nacos_directory = root.join("bundled/nacos");
        manager.bundled_jre_directory = root.join("bundled/jre");

        manager.prepare_runtime().unwrap();
        assert!(manager.data_root.join("nacos.properties").exists());
        assert!(manager.conf_directory.join("application.properties").exists());

        // 保存配置同步到 application.properties
        let mut settings = manager.settings();
        settings.port = 9848;
        settings.auth_enabled = true;
        manager.save_settings(&settings).unwrap();
        let text = fs::read_to_string(manager.conf_directory.join("application.properties")).unwrap();
        assert!(text.contains("server.port=9848"));
        assert!(text.contains("nacos.core.auth.enabled=true"));
        assert!(text.contains("nacos.core.auth.plugin.nacos.token.secret.key="));
        assert!(text.contains("nacos.core.auth.server.identity.key="));

        // 关闭鉴权后保留用户已有密钥，不重复覆盖
        settings.auth_enabled = false;
        manager.save_settings(&settings).unwrap();
        let text = fs::read_to_string(manager.conf_directory.join("application.properties")).unwrap();
        assert!(text.contains("nacos.core.auth.enabled=false"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn status_reflects_pid_file() {
        let root = temp_root("nacos-status");
        let bundled = make_bundled(&root);
        let mut manager = test_manager(&root.join("data"), bundled);
        fs::create_dir_all(&manager.data_root).unwrap();
        assert!(!manager.is_running());
        fs::write(manager.data_root.join("nacos.pid"), format!("{}\n", std::process::id())).unwrap();
        // 当前测试进程自身是存在的
        assert!(manager.pid().is_some());
        let _ = fs::remove_dir_all(&root);
    }
}
