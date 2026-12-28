#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

TARGET="${1:-}"
VERSION="$(awk -F'"' '/^version *= *"/ {print $2; exit}' Cargo.toml)"
APP_NAME="Mi HyperConnect Lite"
BUNDLE_ID="io.aurum807.mi-hyperconnect-lite"
APP_DIR="$ROOT_DIR/dist/${APP_NAME}.app"
CONTENTS_DIR="$APP_DIR/Contents"
MACOS_DIR="$CONTENTS_DIR/MacOS"
RESOURCES_DIR="$CONTENTS_DIR/Resources"

if [[ -n "$TARGET" ]]; then
    echo "==> Building release binary for $TARGET..."
    cargo build --release --target "$TARGET"
    BIN_PATH="$ROOT_DIR/target/$TARGET/release/mi-hyperconnect"
else
    echo "==> Building release binary for host ($(uname -m))..."
    cargo build --release
    BIN_PATH="$ROOT_DIR/target/release/mi-hyperconnect"
fi

echo "==> Creating app bundle at $APP_DIR..."
rm -rf "$APP_DIR"
mkdir -p "$MACOS_DIR" "$RESOURCES_DIR"
cp "$BIN_PATH" "$MACOS_DIR/mi-hyperconnect"
chmod +x "$MACOS_DIR/mi-hyperconnect"

# Generate AppIcon.icns from docs/images/logo.svg when macOS icon tools are available.
ICON_PLIST=""
if command -v qlmanage >/dev/null 2>&1 && command -v sips >/dev/null 2>&1 && command -v iconutil >/dev/null 2>&1; then
    ICON_TMP="$(mktemp -d)"
    trap 'rm -rf "$ICON_TMP"' EXIT
    if qlmanage -t -s 1024 -o "$ICON_TMP" "$ROOT_DIR/docs/images/logo.svg" >/dev/null 2>&1; then
        SRC_PNG="$ICON_TMP/logo.svg.png"
        if [[ -f "$SRC_PNG" ]]; then
            ICONSET="$ICON_TMP/AppIcon.iconset"
            mkdir -p "$ICONSET"
            for size in 16 32 128 256 512; do
                sips -z "$size" "$size" "$SRC_PNG" --out "$ICONSET/icon_${size}x${size}.png" >/dev/null
                size2=$((size * 2))
                sips -z "$size2" "$size2" "$SRC_PNG" --out "$ICONSET/icon_${size}x${size}@2x.png" >/dev/null
            done
            if iconutil -c icns "$ICONSET" -o "$RESOURCES_DIR/AppIcon.icns" >/dev/null 2>&1; then
                ICON_PLIST=$'    <key>CFBundleIconFile</key>\n    <string>AppIcon</string>'
                echo "==> Generated AppIcon.icns"
            fi
        fi
    fi
fi

cat > "$CONTENTS_DIR/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>${APP_NAME}</string>
    <key>CFBundleDisplayName</key>
    <string>小米互联轻量版</string>
    <key>CFBundleIdentifier</key>
    <string>${BUNDLE_ID}</string>
    <key>CFBundleVersion</key>
    <string>${VERSION}</string>
    <key>CFBundleShortVersionString</key>
    <string>${VERSION}</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleExecutable</key>
    <string>mi-hyperconnect</string>
${ICON_PLIST}
    <key>LSMinimumSystemVersion</key>
    <string>12.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSLocalNetworkUsageDescription</key>
    <string>用于在局域网内发现并连接小米设备，进行文件互传与剪贴板同步。</string>
    <key>NSBluetoothAlwaysUsageDescription</key>
    <string>用于在连接手机热点时通过低功耗蓝牙发现小米设备并建立高速局域网连接。</string>
    <key>NSBonjourServices</key>
    <array>
        <string>_lyra-mdns._udp</string>
    </array>
</dict>
</plist>
EOF

if command -v codesign >/dev/null 2>&1; then
    echo "==> Ad-hoc signing app bundle..."
    codesign --force --deep --sign - "$APP_DIR"
fi

echo "==> Done: $APP_DIR"
echo "    Double-click it in Finder, or run:"
echo "    open \"$APP_DIR\""
