#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
export MACOSX_DEPLOYMENT_TARGET=13.0
cargo build --locked --release --workspace
out="$PWD/dist/rust"
mkdir -p "$out"
stage=$(mktemp -d "$out/build.XXXXXX")
icon_tmp=""
cleanup() {
  rm -rf "$stage"
  if [[ -n "$icon_tmp" ]]; then
    rm -rf "$icon_tmp"
  fi
}
trap cleanup EXIT
app="$stage/IQUNIX-DRIVE.app"
mkdir -p "$app/Contents/"{MacOS,Resources,Helpers}
cp target/release/iqunix-desktop "$app/Contents/MacOS/IQUNIX-DRIVE"
cp target/release/iqunixctl "$app/Contents/Helpers/"
chmod 755 "$app/Contents/MacOS/IQUNIX-DRIVE" "$app/Contents/Helpers/iqunixctl"
ditto Resources/VIAKeyboardDefinitions "$app/Contents/Resources/VIAKeyboardDefinitions"
if [[ -f dist/AppIcon.icns ]]; then
  cp dist/AppIcon.icns "$app/Contents/Resources/AppIcon.icns"
else
  # iconutil can fail when writing inside the external workspace volume, so
  # render and convert the icon in a temporary directory on the system volume.
  icon_tmp=$(mktemp -d "${TMPDIR:-/tmp}/iqunix-drive-icon.XXXXXX")
  swiftc scripts/make-icon.swift -o "$icon_tmp/make-icon"
  "$icon_tmp/make-icon" "$icon_tmp/AppIcon.iconset"
  iconutil -c icns "$icon_tmp/AppIcon.iconset" -o "$icon_tmp/AppIcon.icns"
  cp "$icon_tmp/AppIcon.icns" "$app/Contents/Resources/AppIcon.icns"
fi
plist="$app/Contents/Info.plist"
plutil -create xml1 "$plist"
for pair in CFBundleExecutable=IQUNIX-DRIVE CFBundleName=IQUNIX-DRIVE CFBundleDisplayName=IQUNIX-DRIVE CFBundleIdentifier=com.iqunix.drive.rust CFBundlePackageType=APPL CFBundleVersion=3 CFBundleShortVersionString=0.3.0 LSMinimumSystemVersion=13.0 CFBundleIconFile=AppIcon.icns; do
  plutil -insert "${pair%%=*}" -string "${pair#*=}" "$plist"
done
plutil -insert NSHighResolutionCapable -bool true "$plist"
plutil -lint "$plist"
codesign --force --sign - "$app/Contents/Helpers/iqunixctl"
codesign --force --sign - "$app"
codesign --verify --strict --deep "$app"
ditto -c -k --keepParent "$app" "$stage/IQUNIX-DRIVE-0.3.0.zip"
rm -rf "$out/IQUNIX-DRIVE.app"
mv "$app" "$stage/IQUNIX-DRIVE-0.3.0.zip" "$out/"
echo "$out/IQUNIX-DRIVE.app"
