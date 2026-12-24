# 内置运行时

- `Vendor/jre`：Zulu OpenJDK 8 JRE（macOS aarch64，版本 8.98.0.201 / 8.0.514），仅保留运行 Nacos 所需文件。
- `Vendor/nacos`：Nacos 2.5.1 standalone 服务端（`nacos-server.jar` + 默认 `conf`），许可证见同目录 `LICENSE` / `NOTICE`。

两个目录均随仓库提交，构建时由 `scripts/build_app.sh` 复制进 `Nacos.app/Contents/Resources/`，应用运行时不依赖系统 Java 或外部 Nacos。
