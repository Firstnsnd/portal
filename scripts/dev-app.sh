#!/usr/bin/env bash
set -euo pipefail

# Assemble the debug binary into a minimal Portal-dev.app and launch it —
# the dev counterpart of build-dmg.sh's bundle assembly.
#
# Why: `cargo run` executes target/debug/portal as a bare binary, and
# UNUserNotificationCenter refuses unbundled processes (it raises instead
# of answering nil), so OS notifications never fire in a plain dev run.
# The same debug binary inside a bundle gets the full feature set: the
# authorization prompt, click-through routing, and relaunch-on-tap after
# quit. A bare `cargo run` meanwhile degrades to the osascript fallback
# (banner only, no click-through) — see crates/portal-core/src/notify/macos.rs.
#
# The dev bundle carries its own bundle ID (com.portal.dev), so its
# notification permission is asked and recorded independently of the
# release app's (com.portal.app); the Dock and menu bar say "Portal-dev"
# so the two are easy to tell apart. Only one Portal can hold the
# single-instance IPC socket — quit the other build first, or its "open
# here" requests land there.

APP_DIR="target/debug/bundle"
APP_PATH="${APP_DIR}/Portal-dev.app"
BINARY="target/debug/portal"

echo "==> Building debug binary..."
cargo build
if [ ! -f "${BINARY}" ]; then
    echo "ERROR: ${BINARY} not found."
    exit 1
fi

echo "==> Assembling ${APP_PATH}..."
rm -rf "${APP_PATH}"
mkdir -p "${APP_PATH}/Contents/MacOS" "${APP_PATH}/Contents/Resources"

cp "${BINARY}" "${APP_PATH}/Contents/MacOS/portal"
cp assets/portal.icns "${APP_PATH}/Contents/Resources/portal.icns"
printf 'APPL????' > "${APP_PATH}/Contents/PkgInfo"

cat > "${APP_PATH}/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key><string>English</string>
    <key>CFBundleDisplayName</key><string>Portal-dev</string>
    <key>CFBundleExecutable</key><string>portal</string>
    <key>CFBundleIconFile</key><string>portal.icns</string>
    <key>CFBundleIdentifier</key><string>com.portal.dev</string>
    <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
    <key>CFBundleName</key><string>Portal-dev</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>dev</string>
    <key>CFBundleVersion</key><string>dev</string>
    <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
    <key>LSMinimumSystemVersion</key><string>12.0</string>
    <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
EOF

echo "==> Ad-hoc signing..."
codesign --force --deep --sign - "${APP_PATH}"

echo "==> Registering with LaunchServices..."
LSREGISTER="/System/Library/Frameworks/CoreServices.framework/Versions/A/Frameworks/LaunchServices.framework/Versions/A/Support/lsregister"
"${LSREGISTER}" -f "${APP_PATH}" \
    || echo "    (lsregister failed — relaunch-on-tap may need the first manual launch)"

echo "==> Launching Portal-dev..."
open "${APP_PATH}"
echo "==> Done. After code changes, rerun \`make dev\`."
