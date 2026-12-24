use std::cell::{Cell, RefCell};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSAlert, NSAlertStyle, NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSBackingStoreType, NSButton, NSColor, NSControlStateValueOff, NSControlStateValueOn,
    NSEventModifierFlags, NSFont, NSImage, NSMenu, NSMenuItem, NSStatusBar, NSStatusItem,
    NSTextField, NSVariableStatusItemLength, NSWindow, NSWindowDelegate, NSWindowStyleMask,
    NSWorkspace,
};
use objc2_foundation::{
    NSBundle, NSNotification, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString,
    NSTimer, NSURL,
};

use crate::nacos_manager::{NacosManager, NacosSettings, DEFAULT_PORT};

const STATE_STOPPED: u8 = 0;
const STATE_STARTING: u8 = 1;
const STATE_RUNNING: u8 = 2;

fn ns(value: &str) -> Retained<NSString> {
    NSString::from_str(value)
}

fn status_symbol_image(name: &str, description: &str) -> Option<Retained<NSImage>> {
    NSImage::imageWithSystemSymbolName_accessibilityDescription(&ns(name), Some(&ns(description)))
}

pub(crate) struct AppDelegateIvars {
    status_item: RefCell<Option<Retained<NSStatusItem>>>,
    status_menu_item: RefCell<Option<Retained<NSMenuItem>>>,
    port_menu_item: RefCell<Option<Retained<NSMenuItem>>>,
    address_menu_item: RefCell<Option<Retained<NSMenuItem>>>,
    start_menu_item: RefCell<Option<Retained<NSMenuItem>>>,
    stop_menu_item: RefCell<Option<Retained<NSMenuItem>>>,
    restart_menu_item: RefCell<Option<Retained<NSMenuItem>>>,
    nacos: RefCell<NacosManager>,
    state: Arc<AtomicU8>,
    poll_timer: RefCell<Option<Retained<NSTimer>>>,
    settings_window: RefCell<Option<Retained<NSWindow>>>,
    settings_port_field: RefCell<Option<Retained<NSTextField>>>,
    settings_xms_field: RefCell<Option<Retained<NSTextField>>>,
    settings_xmx_field: RefCell<Option<Retained<NSTextField>>>,
    settings_context_field: RefCell<Option<Retained<NSTextField>>>,
    settings_auth_checkbox: RefCell<Option<Retained<NSButton>>>,
    settings_status_label: RefCell<Option<Retained<NSTextField>>>,
    quit_requested: Cell<bool>,
}

define_class!(
    // SAFETY:
    // - NSObject 没有子类化限制。
    // - AppDelegate 不实现 Drop。
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = AppDelegateIvars]
    pub(crate) struct AppDelegate;

    impl AppDelegate {
        #[unsafe(method(openConsole))]
        fn open_console(&self) {
            self.open_console_action();
        }

        #[unsafe(method(startNacos))]
        fn start_nacos_action(&self) {
            self.start_nacos(false);
        }

        #[unsafe(method(stopNacos))]
        fn stop_nacos_action(&self) {
            self.stop_nacos_user();
        }

        #[unsafe(method(restartNacos))]
        fn restart_nacos_action(&self) {
            self.restart_nacos();
        }

        #[unsafe(method(openSettings))]
        fn open_settings(&self) {
            self.show_settings_window();
        }

        #[unsafe(method(saveSettings))]
        fn save_settings_action(&self) {
            self.save_settings();
        }

        #[unsafe(method(restoreDefaults))]
        fn restore_defaults_action(&self) {
            self.restore_default_settings();
        }

        #[unsafe(method(openDataDirectory))]
        fn open_data_directory(&self) {
            let path = self
                .ivars()
                .nacos
                .borrow()
                .data_root()
                .to_string_lossy()
                .to_string();
            self.open_path(&path);
        }

        #[unsafe(method(openLogs))]
        fn open_logs(&self) {
            let path = self
                .ivars()
                .nacos
                .borrow()
                .logs_directory()
                .to_string_lossy()
                .to_string();
            self.open_path(&path);
        }

        #[unsafe(method(quitApp))]
        fn quit_app(&self) {
            self.stop_nacos_silently();
            self.ivars().quit_requested.set(true);
            NSApplication::sharedApplication(self.mtm()).terminate(None);
        }

        #[unsafe(method(refreshStatus:))]
        fn refresh_status(&self, _timer: &NSTimer) {
            self.refresh_menu();
        }
    }

    unsafe impl NSObjectProtocol for AppDelegate {}

    unsafe impl NSApplicationDelegate for AppDelegate {
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn application_did_finish_launching(&self, _notification: &NSNotification) {
            self.did_finish_launching();
        }

        #[unsafe(method(applicationWillTerminate:))]
        fn application_will_terminate(&self, _notification: &NSNotification) {
            if !self.ivars().quit_requested.get() {
                self.stop_nacos_silently();
            }
        }
    }

    unsafe impl NSWindowDelegate for AppDelegate {
        #[unsafe(method(windowWillClose:))]
        fn window_will_close(&self, _notification: &NSNotification) {
            // 配置窗口关闭后恢复纯菜单栏模式（隐藏 Dock 图标）
            NSApplication::sharedApplication(self.mtm())
                .setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        }
    }
);

impl AppDelegate {
    pub(crate) fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let runtime_resources = NSBundle::mainBundle()
            .resourceURL()
            .and_then(|url| url.path())
            .map(|path| PathBuf::from(path.to_string()))
            .unwrap_or_else(|| PathBuf::from("."));
        let this = Self::alloc(mtm).set_ivars(AppDelegateIvars {
            status_item: RefCell::new(None),
            status_menu_item: RefCell::new(None),
            port_menu_item: RefCell::new(None),
            address_menu_item: RefCell::new(None),
            start_menu_item: RefCell::new(None),
            stop_menu_item: RefCell::new(None),
            restart_menu_item: RefCell::new(None),
            nacos: RefCell::new(NacosManager::new(runtime_resources)),
            state: Arc::new(AtomicU8::new(STATE_STOPPED)),
            poll_timer: RefCell::new(None),
            settings_window: RefCell::new(None),
            settings_port_field: RefCell::new(None),
            settings_xms_field: RefCell::new(None),
            settings_xmx_field: RefCell::new(None),
            settings_context_field: RefCell::new(None),
            settings_auth_checkbox: RefCell::new(None),
            settings_status_label: RefCell::new(None),
            quit_requested: Cell::new(false),
        });
        unsafe { msg_send![super(this), init] }
    }

    fn as_any(&self) -> &AnyObject {
        self.as_ref()
    }

    // MARK: - 启动

    fn did_finish_launching(&self) {
        let mtm = self.mtm();
        let app = NSApplication::sharedApplication(mtm);
        // 隐藏 Dock 图标（与 Swift 原版一致）
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

        self.setup_status_bar();
        self.start_nacos(false);
        self.start_poll_timer();
        self.install_signal_handlers();
    }

    fn setup_status_bar(&self) {
        let mtm = self.mtm();
        let status_bar = NSStatusBar::systemStatusBar();
        let status_item = status_bar.statusItemWithLength(NSVariableStatusItemLength);

        if let Some(button) = status_item.button(mtm) {
            if let Some(image) = status_symbol_image("bonjour", "Nacos控制器") {
                button.setImage(Some(&image));
            }
        }

        let menu = NSMenu::new(mtm);

        // 状态区（不可点击）
        let status_menu_item = Self::disabled_item(mtm, "状态：已停止");
        menu.addItem(&status_menu_item);
        *self.ivars().status_menu_item.borrow_mut() = Some(status_menu_item);

        let port_menu_item = Self::disabled_item(mtm, &format!("端口：{}", DEFAULT_PORT));
        menu.addItem(&port_menu_item);
        *self.ivars().port_menu_item.borrow_mut() = Some(port_menu_item);

        let address_menu_item =
            Self::disabled_item(mtm, &format!("控制台：http://127.0.0.1:{}/nacos", DEFAULT_PORT));
        menu.addItem(&address_menu_item);
        *self.ivars().address_menu_item.borrow_mut() = Some(address_menu_item);

        menu.addItem(&NSMenuItem::separatorItem(mtm));

        let open_console_item = Self::action_item(
            mtm,
            "打开控制台",
            self.as_any(),
            sel!(openConsole),
            None,
        );
        menu.addItem(&open_console_item);

        menu.addItem(&NSMenuItem::separatorItem(mtm));

        let start_item = Self::action_item(
            mtm,
            "启动 Nacos",
            self.as_any(),
            sel!(startNacos),
            None,
        );
        menu.addItem(&start_item);
        *self.ivars().start_menu_item.borrow_mut() = Some(start_item);

        let stop_item = Self::action_item(
            mtm,
            "停止 Nacos",
            self.as_any(),
            sel!(stopNacos),
            None,
        );
        menu.addItem(&stop_item);
        *self.ivars().stop_menu_item.borrow_mut() = Some(stop_item);

        let restart_item = Self::action_item(
            mtm,
            "重启 Nacos",
            self.as_any(),
            sel!(restartNacos),
            None,
        );
        menu.addItem(&restart_item);
        *self.ivars().restart_menu_item.borrow_mut() = Some(restart_item);

        let settings_item = Self::action_item(
            mtm,
            "配置…",
            self.as_any(),
            sel!(openSettings),
            Some(","),
        );
        menu.addItem(&settings_item);

        menu.addItem(&NSMenuItem::separatorItem(mtm));

        let data_dir_item = Self::action_item(
            mtm,
            "打开数据目录",
            self.as_any(),
            sel!(openDataDirectory),
            None,
        );
        menu.addItem(&data_dir_item);

        let logs_item = Self::action_item(
            mtm,
            "打开日志目录",
            self.as_any(),
            sel!(openLogs),
            None,
        );
        menu.addItem(&logs_item);

        menu.addItem(&NSMenuItem::separatorItem(mtm));

        // 保留原 Swift 版菜单项："退出Nacos"
        let quit_item = Self::action_item(
            mtm,
            "退出Nacos",
            self.as_any(),
            sel!(quitApp),
            Some("q"),
        );
        menu.addItem(&quit_item);

        status_item.setMenu(Some(&menu));
        *self.ivars().status_item.borrow_mut() = Some(status_item);

        self.refresh_menu();
    }

    fn disabled_item(mtm: MainThreadMarker, title: &str) -> Retained<NSMenuItem> {
        let item = NSMenuItem::new(mtm);
        item.setTitle(&ns(title));
        item.setEnabled(false);
        item
    }

    fn action_item(
        mtm: MainThreadMarker,
        title: &str,
        target: &AnyObject,
        action: objc2::runtime::Sel,
        key: Option<&str>,
    ) -> Retained<NSMenuItem> {
        let item = NSMenuItem::new(mtm);
        item.setTitle(&ns(title));
        unsafe {
            item.setAction(Some(action));
            item.setTarget(Some(target));
        }
        if let Some(key) = key {
            item.setKeyEquivalent(&ns(key));
            item.setKeyEquivalentModifierMask(NSEventModifierFlags::Command);
        }
        item
    }

    fn start_poll_timer(&self) {
        let timer = unsafe {
            NSTimer::scheduledTimerWithTimeInterval_target_selector_userInfo_repeats(
                1.0,
                self.as_any(),
                sel!(refreshStatus:),
                None,
                true,
            )
        };
        *self.ivars().poll_timer.borrow_mut() = Some(timer);
    }

    /// 处理退出信号（如系统关机、kill -TERM），确保内置 Nacos 随应用一起停止。
    fn install_signal_handlers(&self) {
        static INSTALLED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        INSTALLED.get_or_init(|| {
            for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
                let handler = signal_handler as *const () as libc::sighandler_t;
                unsafe {
                    libc::signal(signal, handler);
                }
            }
        });
    }

    // MARK: - 状态刷新

    fn refresh_menu(&self) {
        let mut manager = self.ivars().nacos.borrow_mut();
        let running = manager.is_running();
        let port = manager.active_port();
        let settings = manager.settings();

        if !running {
            self.ivars().state.store(STATE_STOPPED, Ordering::Relaxed);
        }
        let state = self.ivars().state.load(Ordering::Relaxed);
        let ready = running && state == STATE_RUNNING;

        let status_text = if !running {
            "状态：已停止".to_string()
        } else if state == STATE_RUNNING {
            "状态：运行中".to_string()
        } else {
            "状态：启动中…".to_string()
        };

        if let Some(item) = self.ivars().status_menu_item.borrow().as_ref() {
            item.setTitle(&ns(&status_text));
            if ready {
                item.setImage(status_symbol_image("checkmark.circle.fill", "运行中").as_deref());
            } else if running {
                item.setImage(status_symbol_image("clock", "启动中").as_deref());
            } else {
                item.setImage(status_symbol_image("stop.circle", "已停止").as_deref());
            }
        }
        if let Some(item) = self.ivars().port_menu_item.borrow().as_ref() {
            item.setTitle(&ns(&format!("端口：{}", port)));
        }
        if let Some(item) = self.ivars().address_menu_item.borrow().as_ref() {
            let context = if !running {
                settings.context_path.clone()
            } else {
                manager.active_context_path()
            };
            item.setTitle(&ns(&format!(
                "控制台：http://127.0.0.1:{}{}",
                port, context
            )));
        }
        if let Some(item) = self.ivars().start_menu_item.borrow().as_ref() {
            item.setEnabled(!running);
        }
        if let Some(item) = self.ivars().stop_menu_item.borrow().as_ref() {
            item.setEnabled(running);
        }
        if let Some(item) = self.ivars().restart_menu_item.borrow().as_ref() {
            item.setEnabled(running);
        }
    }

    fn open_console_action(&self) {
        let mut manager = self.ivars().nacos.borrow_mut();
        let port = manager.active_port();
        let context = if manager.is_running() {
            manager.active_context_path()
        } else {
            manager.settings().context_path
        };
        let url_text = format!("http://127.0.0.1:{}{}", port, context);
        drop(manager);
        if let Some(url) = NSURL::URLWithString(&ns(&url_text)) {
            let _ = NSWorkspace::sharedWorkspace().openURL(&url);
        }
    }

    // MARK: - Nacos 启停

    fn start_nacos(&self, silent_if_running: bool) {
        let (started, port) = {
            let mut manager = self.ivars().nacos.borrow_mut();
            match manager.start() {
                Ok(started) => (started, manager.active_port()),
                Err(error) => {
                    drop(manager);
                    self.show_alert(&error.to_string());
                    self.refresh_menu();
                    return;
                }
            }
        };
        let _ = silent_if_running;

        if started {
            println!("Nacos服务已启动");
        }
        self.ivars().state.store(STATE_STARTING, Ordering::Relaxed);
        self.spawn_readiness_monitor(port);
        self.refresh_menu();
    }

    /// 后台检测端口就绪，避免主线程长时间阻塞。
    fn spawn_readiness_monitor(&self, port: u16) {
        let state = Arc::clone(&self.ivars().state);
        let pid = self.ivars().nacos.borrow_mut().pid().unwrap_or(0);
        state.store(STATE_STARTING, Ordering::Relaxed);
        thread::spawn(move || {
            for _ in 0..180 {
                if state.load(Ordering::Relaxed) == STATE_STOPPED {
                    return;
                }
                if pid != 0 && !process_alive(pid) {
                    state.store(STATE_STOPPED, Ordering::Relaxed);
                    return;
                }
                if TcpStream::connect_timeout(
                    &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
                    Duration::from_millis(300),
                )
                .is_ok()
                {
                    if state.load(Ordering::Relaxed) != STATE_STOPPED {
                        state.store(STATE_RUNNING, Ordering::Relaxed);
                    }
                    return;
                }
                thread::sleep(Duration::from_millis(500));
            }
            state.store(STATE_STOPPED, Ordering::Relaxed);
        });
    }

    fn stop_nacos_user(&self) {
        let result = self.ivars().nacos.borrow_mut().stop();
        self.ivars().state.store(STATE_STOPPED, Ordering::Relaxed);
        match result {
            Ok(()) => println!("Nacos服务已停止"),
            Err(error) => self.show_alert(&error.to_string()),
        }
        self.refresh_menu();
    }

    fn stop_nacos_silently(&self) {
        let _ = self.ivars().nacos.borrow_mut().stop();
        self.ivars().state.store(STATE_STOPPED, Ordering::Relaxed);
    }

    fn restart_nacos(&self) {
        let result = self.ivars().nacos.borrow_mut().restart();
        match result {
            Ok(()) => {
                let port = self.ivars().nacos.borrow_mut().active_port();
                self.ivars().state.store(STATE_STARTING, Ordering::Relaxed);
                self.spawn_readiness_monitor(port);
            }
            Err(error) => self.show_alert(&error.to_string()),
        }
        self.refresh_menu();
    }

    // MARK: - 配置窗口

    fn show_settings_window(&self) {
        let mtm = self.mtm();
        // 配置窗口需要接收键盘输入，临时切到常规应用模式（显示 Dock 图标），关闭后恢复
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Regular);
        if let Some(window) = self.ivars().settings_window.borrow().as_ref() {
            self.fill_settings_fields();
            window.makeKeyAndOrderFront(None);
            app.activate();
            return;
        }

        let window = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(520.0, 380.0)),
                NSWindowStyleMask::Titled
                    | NSWindowStyleMask::Closable
                    | NSWindowStyleMask::Miniaturizable,
                NSBackingStoreType::Buffered,
                false,
            )
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setTitle(&ns("Nacos 配置"));
        window.setContentMinSize(NSSize::new(520.0, 380.0));

        let content = window.contentView().expect("window must have content view");

        let title = Self::label(mtm, "Nacos 运行配置", 24.0, 334.0, 460.0, 24.0);
        title.setFont(Some(&NSFont::boldSystemFontOfSize(16.0)));
        content.addSubview(&title);

        let subtitle = Self::label(
            mtm,
            "保存后需重启 Nacos 生效；更多参数可在数据目录 conf/application.properties 中调整。",
            24.0,
            306.0,
            472.0,
            20.0,
        );
        subtitle.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        subtitle.setTextColor(Some(&NSColor::secondaryLabelColor()));
        content.addSubview(&subtitle);

        content.addSubview(&Self::label(mtm, "服务端口", 24.0, 268.0, 120.0, 20.0));
        let port_field = Self::text_field(mtm, "", 156.0, 264.0, 120.0);
        content.addSubview(&port_field);
        *self.ivars().settings_port_field.borrow_mut() = Some(port_field);

        content.addSubview(&Self::label(mtm, "上下文路径", 24.0, 232.0, 120.0, 20.0));
        let context_field = Self::text_field(mtm, "", 156.0, 228.0, 300.0);
        content.addSubview(&context_field);
        *self.ivars().settings_context_field.borrow_mut() = Some(context_field);

        content.addSubview(&Self::label(mtm, "最小堆内存（MB）", 24.0, 196.0, 130.0, 20.0));
        let xms_field = Self::text_field(mtm, "", 156.0, 192.0, 100.0);
        content.addSubview(&xms_field);
        *self.ivars().settings_xms_field.borrow_mut() = Some(xms_field);

        content.addSubview(&Self::label(mtm, "最大堆内存（MB）", 24.0, 160.0, 130.0, 20.0));
        let xmx_field = Self::text_field(mtm, "", 156.0, 156.0, 100.0);
        content.addSubview(&xmx_field);
        *self.ivars().settings_xmx_field.borrow_mut() = Some(xmx_field);

        let memory_hint = Self::label(
            mtm,
            "越大越稳定，越小越省内存（建议 64–256 MB）",
            24.0,
            128.0,
            472.0,
            20.0,
        );
        memory_hint.setFont(Some(&NSFont::systemFontOfSize(11.0)));
        memory_hint.setTextColor(Some(&NSColor::secondaryLabelColor()));
        content.addSubview(&memory_hint);

        let auth_checkbox = unsafe {
            NSButton::checkboxWithTitle_target_action(
                &ns("开启 Nacos 鉴权（nacos.core.auth.enabled）"),
                None,
                None,
                mtm,
            )
        };
        auth_checkbox.setFrame(NSRect::new(NSPoint::new(24.0, 92.0), NSSize::new(450.0, 22.0)));
        content.addSubview(&auth_checkbox);
        *self.ivars().settings_auth_checkbox.borrow_mut() = Some(auth_checkbox);

        let status_label = Self::label(mtm, "", 24.0, 58.0, 472.0, 20.0);
        status_label.setFont(Some(&NSFont::systemFontOfSize(12.0)));
        status_label.setTextColor(Some(&NSColor::secondaryLabelColor()));
        content.addSubview(&status_label);
        *self.ivars().settings_status_label.borrow_mut() = Some(status_label);

        let open_dir = unsafe {
            NSButton::buttonWithTitle_target_action(
                &ns("打开数据目录"),
                Some(self.as_any()),
                Some(sel!(openDataDirectory)),
                mtm,
            )
        };
        open_dir.setFrame(NSRect::new(NSPoint::new(24.0, 16.0), NSSize::new(120.0, 32.0)));
        content.addSubview(&open_dir);

        let restore = unsafe {
            NSButton::buttonWithTitle_target_action(
                &ns("恢复默认"),
                Some(self.as_any()),
                Some(sel!(restoreDefaults)),
                mtm,
            )
        };
        restore.setFrame(NSRect::new(NSPoint::new(156.0, 16.0), NSSize::new(100.0, 32.0)));
        content.addSubview(&restore);

        let save = unsafe {
            NSButton::buttonWithTitle_target_action(
                &ns("保存配置"),
                Some(self.as_any()),
                Some(sel!(saveSettings)),
                mtm,
            )
        };
        save.setFrame(NSRect::new(NSPoint::new(376.0, 16.0), NSSize::new(120.0, 32.0)));
        content.addSubview(&save);

        window.setDelegate(Some(ProtocolObject::from_ref(self)));
        window.center();
        window.makeKeyAndOrderFront(None);
        NSApplication::sharedApplication(mtm).activate();
        *self.ivars().settings_window.borrow_mut() = Some(window);

        self.fill_settings_fields();
    }

    fn label(
        mtm: MainThreadMarker,
        text: &str,
        x: f64,
        y: f64,
        width: f64,
        height: f64,
    ) -> Retained<NSTextField> {
        let field = NSTextField::labelWithString(&ns(text), mtm);
        field.setFrame(NSRect::new(
            NSPoint::new(x, y),
            NSSize::new(width, height),
        ));
        field
    }

    fn text_field(
        mtm: MainThreadMarker,
        value: &str,
        x: f64,
        y: f64,
        width: f64,
    ) -> Retained<NSTextField> {
        let field = NSTextField::textFieldWithString(&ns(value), mtm);
        field.setFrame(NSRect::new(
            NSPoint::new(x, y),
            NSSize::new(width, 24.0),
        ));
        field
    }

    fn fill_settings_fields(&self) {
        let settings = self.ivars().nacos.borrow().settings();
        if let Some(field) = self.ivars().settings_port_field.borrow().as_ref() {
            field.setStringValue(&ns(&settings.port.to_string()));
        }
        if let Some(field) = self.ivars().settings_context_field.borrow().as_ref() {
            field.setStringValue(&ns(&settings.context_path));
        }
        if let Some(field) = self.ivars().settings_xms_field.borrow().as_ref() {
            field.setStringValue(&ns(&settings.xms_mb.to_string()));
        }
        if let Some(field) = self.ivars().settings_xmx_field.borrow().as_ref() {
            field.setStringValue(&ns(&settings.xmx_mb.to_string()));
        }
        if let Some(checkbox) = self.ivars().settings_auth_checkbox.borrow().as_ref() {
            checkbox.setState(if settings.auth_enabled {
                NSControlStateValueOn
            } else {
                NSControlStateValueOff
            });
        }
        if let Some(label) = self.ivars().settings_status_label.borrow().as_ref() {
            label.setStringValue(&ns(""));
        }
    }

    fn restore_default_settings(&self) {
        let defaults = NacosSettings::default();
        if let Some(field) = self.ivars().settings_port_field.borrow().as_ref() {
            field.setStringValue(&ns(&defaults.port.to_string()));
        }
        if let Some(field) = self.ivars().settings_context_field.borrow().as_ref() {
            field.setStringValue(&ns(&defaults.context_path));
        }
        if let Some(field) = self.ivars().settings_xms_field.borrow().as_ref() {
            field.setStringValue(&ns(&defaults.xms_mb.to_string()));
        }
        if let Some(field) = self.ivars().settings_xmx_field.borrow().as_ref() {
            field.setStringValue(&ns(&defaults.xmx_mb.to_string()));
        }
        if let Some(checkbox) = self.ivars().settings_auth_checkbox.borrow().as_ref() {
            checkbox.setState(NSControlStateValueOff);
        }
        if let Some(label) = self.ivars().settings_status_label.borrow().as_ref() {
            label.setStringValue(&ns("已恢复默认值，点击“保存配置”后生效。"));
        }
    }

    fn save_settings(&self) {
        let port_text = self
            .ivars()
            .settings_port_field
            .borrow()
            .as_ref()
            .map(|f| f.stringValue().to_string())
            .unwrap_or_default();
        let xms_text = self
            .ivars()
            .settings_xms_field
            .borrow()
            .as_ref()
            .map(|f| f.stringValue().to_string())
            .unwrap_or_default();
        let xmx_text = self
            .ivars()
            .settings_xmx_field
            .borrow()
            .as_ref()
            .map(|f| f.stringValue().to_string())
            .unwrap_or_default();
        let context_text = self
            .ivars()
            .settings_context_field
            .borrow()
            .as_ref()
            .map(|f| f.stringValue().to_string())
            .unwrap_or_default();
        let auth_enabled = self
            .ivars()
            .settings_auth_checkbox
            .borrow()
            .as_ref()
            .map(|c| c.state() == NSControlStateValueOn)
            .unwrap_or(false);

        let (Ok(port), Ok(xms_mb), Ok(xmx_mb)) = (
            port_text.trim().parse::<u16>(),
            xms_text.trim().parse::<u32>(),
            xmx_text.trim().parse::<u32>(),
        ) else {
            self.set_settings_status("请输入有效的端口与内存数字。", true);
            return;
        };

        let mut settings = self.ivars().nacos.borrow().settings();
        settings.port = port;
        settings.xms_mb = xms_mb;
        settings.xmx_mb = xmx_mb;
        settings.auth_enabled = auth_enabled;
        settings.context_path = context_text.trim().to_string();

        let save_result = self.ivars().nacos.borrow_mut().save_settings(&settings);
        match save_result {
            Ok(()) => {
                self.set_settings_status("配置已保存，重启 Nacos 后生效。", false);
                self.refresh_menu();
            }
            Err(error) => self.set_settings_status(&error.to_string(), true),
        }
    }

    fn set_settings_status(&self, message: &str, is_error: bool) {
        if let Some(label) = self.ivars().settings_status_label.borrow().as_ref() {
            label.setStringValue(&ns(message));
            let color = if is_error {
                NSColor::systemRedColor()
            } else {
                NSColor::secondaryLabelColor()
            };
            label.setTextColor(Some(&color));
        }
    }

    // MARK: - 通用

    fn open_path(&self, path: &str) {
        let url = NSURL::fileURLWithPath_isDirectory(&ns(path), true);
        let _ = NSWorkspace::sharedWorkspace().openURL(&url);
    }

    fn show_alert(&self, message: &str) {
        let mtm = self.mtm();
        let alert = NSAlert::new(mtm);
        alert.setMessageText(&ns(message));
        alert.setAlertStyle(NSAlertStyle::Warning);
        alert.addButtonWithTitle(&ns("确定"));
        alert.runModal();
    }
}

fn process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

extern "C" fn signal_handler(_signal: libc::c_int) {
    // 信号处理器中只做异步信号安全的清理动作：结束本进程启动的 Nacos 子进程。
    if let Ok(pid_text) = std::fs::read_to_string(pid_file_path()) {
        if let Ok(pid) = pid_text.trim().parse::<i32>() {
            if pid > 0 {
                unsafe {
                    libc::kill(pid, libc::SIGTERM);
                }
            }
        }
    }
    unsafe {
        libc::_exit(0);
    }
}

fn pid_file_path() -> std::path::PathBuf {
    let home = std::env::var("HOME").unwrap_or_default();
    std::path::PathBuf::from(home)
        .join("Library/Application Support/Nacos/nacos.pid")
}
