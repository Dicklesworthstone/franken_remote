#!/bin/bash
# Build and sign the companion for the iOS source in this checkout.
# Source builds require Node.js 18+ for the matching tested browser package.
set -euo pipefail
if [[ $# != 3 ]]; then
  echo 'Usage: bash build.sh --from-source|verified-v0.1.0-tarball new-output-directory developer-id-identity' >&2
  exit 2
fi
archive=$1
out=$2
identity=$3
root=$(cd "$(dirname "$0")/../.." && pwd)
source_paths=(Cargo.toml Cargo.lock rust-toolchain.toml .cargo crates
  scripts/build-browser-host.cjs scripts/build-web.cjs web)
if [[ "$archive" != --from-source ]]; then
  digest=$(shasum -a 256 "$archive" | cut -d' ' -f1)
  [[ "$digest" == "2e8622e753dcefecfcbbe458af44166022efe86a377898d4f4430a2b29ecff12" ]] || { echo 'Unexpected Mac host archive' >&2; exit 1; }
  if ! git -C "$root" diff --quiet 1d40725c6480b1df61cedc11d2201f26b0b00bd0 -- "${source_paths[@]}"; then
    echo 'The v0.1.0 host does not match this checkout. Build with --from-source.' >&2
    exit 1
  fi
fi
if [[ -n "$(git -C "$root" ls-files --others --exclude-standard -- "${source_paths[@]}")" ]]; then
  echo 'Untracked host or browser source files prevent recording the host revision.' >&2
  exit 1
fi
mkdir "$out"
out=$(cd "$out" && pwd)
app="$out/FrankenRemote Host.app"
resources="$app/Contents/Resources"
helpers="$app/Contents/Helpers"
icons="$out/AppIcon.iconset"
mkdir -p "$app/Contents/MacOS" "$helpers" "$resources" "$icons"
if [[ "$archive" == --from-source ]]; then
  : "${FR_NATIVE_OPUS_LIBRARY_DIR:?Set FR_NATIVE_OPUS_LIBRARY_DIR to the trusted directory containing libopus.a}"
  [[ "$FR_NATIVE_OPUS_LIBRARY_DIR" == /* && -f "$FR_NATIVE_OPUS_LIBRARY_DIR/libopus.a" ]] || {
    echo 'The configured macOS Opus archive is missing or its directory is not absolute.' >&2
    exit 1
  }
  lipo "$FR_NATIVE_OPUS_LIBRARY_DIR/libopus.a" -verify_arch arm64
  target=${CARGO_TARGET_DIR:-"$out/target"}
  [[ "$target" == /* ]] || { echo 'CARGO_TARGET_DIR must be absolute.' >&2; exit 1; }
  if ! command -v node >/dev/null 2>&1 || ! node -e 'process.exit(Number(process.versions.node.split(".")[0]) >= 18 ? 0 : 1)'; then
    echo 'Browser hosting needs Node.js 18 or later to build and test its client (brew install node).' >&2
    exit 1
  fi
  export CARGO_TARGET_DIR="$target"
  # Retain this app build's exact tested pair through every helper dependency
  # rebuild, including the separate observation-indicator feature set.
  export FR_WEB_ASSET_DIR="$out/browser-bundle"
  revision() {
    git -C "$root" rev-parse HEAD
    git -C "$root" diff --binary HEAD -- "${source_paths[@]}" | shasum -a 256
  }
  before=$(revision)
  export RUSTUP_TOOLCHAIN
  RUSTUP_TOOLCHAIN=$(cd "$root" && unset RUSTUP_TOOLCHAIN && rustup show active-toolchain | cut -d' ' -f1)
  build=(cargo build --locked --release --manifest-path "$root/Cargo.toml" --target-dir "$target")
  node "$root/scripts/build-browser-host.cjs" --install-tools "$FR_WEB_ASSET_DIR"
  "${build[@]}" -p fr-native --features macos-media,macos-input,macos-desktop,macos-session-monitor,macos-host-audio,macos-audio \
    --bin fr --bin fr-media-worker --bin fr-input-agent --bin fr-session-monitor --bin fr-opus-worker
  "${build[@]}" -p fr-native --no-default-features --features macos-observation-indicator --bin fr-observation-indicator
  [[ "$(revision)" == "$before" ]] || { echo 'The host or browser source changed during the build.' >&2; exit 1; }
  bin="$target/release"
  cp "$root/LICENSE" "$resources/LICENSE.txt"
  printf '%s\n' "$before" > "$resources/host-revision.txt"
else
  mkdir "$out/upstream"
  tar -xzf "$archive" -C "$out/upstream"
  source="$out/upstream/franken_remote-v0.1.0-aarch64-apple-darwin"
  bin="$source/bin"
  cp "$source/LICENSE" "$resources/LICENSE.txt"
  cp "$source/COMMIT" "$resources/host-revision.txt"
fi
cp "$root/mobile/macos-host/Info.plist" "$app/Contents/Info.plist"
for name in fr frd fr-input-agent fr-media-worker fr-observation-indicator fr-opus-worker fr-session-monitor; do
  lipo "$bin/$name" -verify_arch arm64
  cp "$bin/$name" "$helpers/$name"
  codesign --force --options runtime --timestamp --identifier "com.frankenremote.$name" --sign "$identity" "$helpers/$name"
done
icon="$root/mobile/ios/FrankenRemote/App/Assets.xcassets/AppIcon.appiconset/AppIcon.png"
for points in 16 32 128 256 512; do
  sips -z "$points" "$points" "$icon" --out "$icons/icon_${points}x${points}.png" >/dev/null
  pixels=$((points * 2))
  sips -z "$pixels" "$pixels" "$icon" --out "$icons/icon_${points}x${points}@2x.png" >/dev/null
done
iconutil -c icns "$icons" -o "$resources/AppIcon.icns"
xcrun swiftc -parse-as-library -target arm64-apple-macos14.0 -module-cache-path "$out/modules" -O \
  "$root/mobile/ios/FrankenRemote/Core/MachineRoute.swift" \
  "$root/mobile/ios/FrankenRemote/Core/MachineSetupCode.swift" \
  "$root/mobile/ios/FrankenRemote/Core/MachineSetupCodeImage.swift" \
  "$root/mobile/macos-host/Host.swift" "$root/mobile/macos-host/HostSetupCodeView.swift" "$root/mobile/macos-host/HostSetupStatus.swift" \
  -o "$app/Contents/MacOS/FrankenRemoteHost"
codesign --force --options runtime --timestamp --sign "$identity" "$app"
codesign --verify --strict --deep "$app"
mkdir "$out/installer"
ditto "$app" "$out/installer/FrankenRemote Host.app"
ln -s /Applications "$out/installer/Applications"
hdiutil create -quiet -fs HFS+ -format UDZO -volname "FrankenRemote Host" -srcfolder "$out/installer" "$out/FrankenRemote-Host-macOS.dmg"
codesign --timestamp --sign "$identity" "$out/FrankenRemote-Host-macOS.dmg"
