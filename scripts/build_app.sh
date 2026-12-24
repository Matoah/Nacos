#!/bin/bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BUILD_DIR="$ROOT_DIR/build"
APP_DIR="$BUILD_DIR/Nacos.app"
CONTENTS_DIR="$APP_DIR/Contents"
RESOURCES_DIR="$CONTENTS_DIR/Resources"
ICONSET_DIR="$BUILD_DIR/AppIcon.iconset"

cd "$ROOT_DIR"

if [[ ! -f "$ROOT_DIR/Vendor/nacos/nacos-server.jar" ]]; then
    echo "error: 未找到 Vendor/nacos/nacos-server.jar，请确认内置 Nacos 运行时已随仓库提供。" >&2
    exit 1
fi
if [[ ! -x "$ROOT_DIR/Vendor/jre/Contents/Home/bin/java" ]]; then
    echo "error: 未找到 Vendor/jre/Contents/Home/bin/java，请确认内置 JRE 已随仓库提供。" >&2
    exit 1
fi

cargo build --release --bin Nacos

rm -rf "$APP_DIR" "$ICONSET_DIR"
mkdir -p "$CONTENTS_DIR/MacOS" "$RESOURCES_DIR" "$ICONSET_DIR"

cp "$ROOT_DIR/target/release/Nacos" "$CONTENTS_DIR/MacOS/Nacos"
cp "$ROOT_DIR/resources/Info.plist" "$CONTENTS_DIR/Info.plist"
printf 'APPL????' > "$CONTENTS_DIR/PkgInfo"

cp "$ROOT_DIR"/resources/AppIcon.appiconset/icon_*.png "$ICONSET_DIR/"
iconutil -c icns "$ICONSET_DIR" -o "$RESOURCES_DIR/AppIcon.icns"

cp -R "$ROOT_DIR/Vendor/nacos" "$RESOURCES_DIR/nacos"
cp -R "$ROOT_DIR/Vendor/jre" "$RESOURCES_DIR/jre"
find "$RESOURCES_DIR" -name '.DS_Store' -delete

codesign --force --deep --sign - "$APP_DIR" >/dev/null

echo "已生成：$APP_DIR"
