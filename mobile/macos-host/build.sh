#!/bin/bash
# Build into a new directory. The public upstream tarball remains intact.
set -euo pipefail
if [[ $# != 3 ]]; then
  echo 'Usage: bash build.sh v0.1.0-mac-tarball new-output-directory developer-id-identity' >&2
  exit 2
fi
archive=$1
out=$2
identity=$3
root=$(cd "$(dirname "$0")/../.." && pwd)
digest=$(shasum -a 256 "$archive" | cut -d' ' -f1)
[[ "$digest" == "2e8622e753dcefecfcbbe458af44166022efe86a377898d4f4430a2b29ecff12" ]] || { echo 'Unexpected Mac host archive' >&2; exit 1; }
mkdir "$out"
app="$out/FrankenRemote Host.app"
resources="$app/Contents/Resources"
helpers="$app/Contents/Helpers"
icons="$out/AppIcon.iconset"
mkdir -p "$app/Contents/MacOS" "$helpers" "$resources" "$icons" "$out/upstream"
tar -xzf "$archive" -C "$out/upstream"
source="$out/upstream/franken_remote-v0.1.0-aarch64-apple-darwin"
cp "$source/LICENSE" "$resources/LICENSE.txt"
cp "$source/COMMIT" "$resources/host-revision.txt"
cp "$root/mobile/macos-host/Info.plist" "$app/Contents/Info.plist"
for name in fr frd fr-input-agent fr-media-worker fr-observation-indicator fr-opus-worker fr-session-monitor; do
  cp "$source/bin/$name" "$helpers/$name"
  codesign --force --options runtime --timestamp --identifier "com.frankenremote.$name" --sign "$identity" "$helpers/$name"
done
icon="$root/mobile/ios/FrankenRemote/App/Assets.xcassets/AppIcon.appiconset/AppIcon.png"
for points in 16 32 128 256 512; do
  sips -z "$points" "$points" "$icon" --out "$icons/icon_${points}x${points}.png" >/dev/null
  pixels=$((points * 2))
  sips -z "$pixels" "$pixels" "$icon" --out "$icons/icon_${points}x${points}@2x.png" >/dev/null
done
iconutil -c icns "$icons" -o "$resources/AppIcon.icns"
xcrun swiftc -parse-as-library -target arm64-apple-macos14.0 -module-cache-path "$out/modules" -O "$root/mobile/ios/FrankenRemote/Core/MachineRoute.swift" "$root/mobile/macos-host/Host.swift" -o "$app/Contents/MacOS/FrankenRemoteHost"
codesign --force --options runtime --timestamp --sign "$identity" "$app"
codesign --verify --strict --deep "$app"
mkdir "$out/installer"
ditto "$app" "$out/installer/FrankenRemote Host.app"
ln -s /Applications "$out/installer/Applications"
hdiutil create -quiet -fs HFS+ -format UDZO -volname "FrankenRemote Host" -srcfolder "$out/installer" "$out/FrankenRemote-Host-macOS.dmg"
codesign --timestamp --sign "$identity" "$out/FrankenRemote-Host-macOS.dmg"
