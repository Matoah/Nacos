# Nacos

macOS 菜单栏应用，内置并管理 Nacos 服务端（Rust 重构版）。

## 功能

- 常驻菜单栏（不显示 Dock 图标），随应用启动自动启动内置 Nacos 2.5.1（standalone 模式）
- 菜单实时显示状态、端口、控制台地址，支持一键打开控制台、启动 / 停止 / 重启
- 配置窗口：服务端口、上下文路径、JVM 最小/最大堆内存、是否开启鉴权，保存后写入
  `~/Library/Application Support/Nacos/`
- 打开数据目录 / 日志目录，退出应用时优雅停止 Nacos

## 与旧版 Swift 应用的关系

界面与交互保持原版菜单栏体验（该版本使用菜单栏图标 `bonjour`、菜单含「退出Nacos」），
并将原外部 `/opt/homebrew/etc/nacos` 的运行方式改为 App 内置运行时：

- `Vendor/nacos`：Nacos 2.5.1 服务端（`nacos-server.jar` + 默认 `conf`）
- `Vendor/jre`：精简版 Zulu OpenJDK 8 JRE（macOS aarch64），无需系统 Java

## 构建

```bash
./scripts/build_app.sh
```

产物位于 `build/Nacos.app`，可直接拖入 `/Applications`。

## 行为说明

- 运行时数据（配置、日志、Derby 数据）位于
  `~/Library/Application Support/Nacos/`，首次启动自动释放内置默认配置。
- JVM 参数针对低内存占用调优（`-Xms16m -Xmx64m -XX:+UseSerialGC -XX:TieredStopAtLevel=1`），
  可在配置窗口中调整堆内存。
- 应用本身常驻内存约 30 MB；Nacos 服务端（JVM）约 400 MB。
