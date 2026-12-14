#!/bin/sh
# Explicit target-SDK build of the existing libopus boundary. Cargo build
# scripts download nothing. Stdout contains only the verified archive directory.
# Usage: sh build-opus.sh <Rust iOS target> <absolute cache directory>
set -eu

triple=${1:?Rust iOS target required}
cache=${2:?absolute cache directory required}
case "$cache" in /*) ;; *) echo "error: Opus cache must be absolute" >&2; exit 1 ;; esac
case "$triple" in
    aarch64-apple-ios) sdk=iphoneos; arch=arm64; target=arm64-apple-ios17.0; host=aarch64-apple-darwin ;;
    aarch64-apple-ios-sim) sdk=iphonesimulator; arch=arm64; target=arm64-apple-ios17.0-simulator; host=aarch64-apple-darwin ;;
    x86_64-apple-ios) sdk=iphonesimulator; arch=x86_64; target=x86_64-apple-ios17.0-simulator; host=x86_64-apple-darwin ;;
    *) echo "error: unsupported iOS Opus target '$triple'" >&2; exit 1 ;;
esac

version=1.6.1
# Xiph release digest: https://opus-codec.org/downloads/
source_sha=6ffcb593207be92584df15b32466ed64bbec99109f007c82205f0194572411a1
sdkroot=$(xcrun --sdk "$sdk" --show-sdk-path)
compiler=$(xcrun --sdk "$sdk" --find clang)
mkdir -p "$cache"
cache=$(cd "$cache" && pwd)
# Changed script/compiler/SDK means a distinct target archive.
key=$({ shasum -a 256 "$0"; "$compiler" --version; printf '%s\n' "$sdkroot" "$target"; xcrun --sdk "$sdk" --show-sdk-version; } | shasum -a 256 | cut -d ' ' -f 1)
receipt="$cache/$triple-$key.receipt"
if [ -f "$receipt" ]; then
    library=$(sed -n '1p' "$receipt")
    digest=$(sed -n '2p' "$receipt")
    case "$library" in
        "$cache"/*/lib)
            if [ -f "$library/libopus.a" ] && [ -n "$digest" ] &&
               [ "$(shasum -a 256 "$library/libopus.a" | cut -d ' ' -f 1)" = "$digest" ]; then
                xcrun lipo "$library/libopus.a" -verify_arch "$arch"
                printf '%s\n' "$library"
                exit 0
            fi
            ;;
    esac
fi

# Upstream configure rejects source paths containing spaces. Compile in an
# absolute, space-free private staging directory even when the checkout/cache
# lives in a folder such as iCloud Drive. Concurrent builds stay independent;
# failed build files remain inspectable.
work=$(mktemp -d /tmp/fr-ios-opus.XXXXXXXX)
entry=$(mktemp -d "$cache/$triple.XXXXXXXX")
archive=${FR_IOS_OPUS_SOURCE:-$cache/opus-$version.tar.gz}
if [ ! -f "$archive" ]; then
    if [ -n "${FR_IOS_OPUS_SOURCE:-}" ]; then
        echo "error: FR_IOS_OPUS_SOURCE does not name a source archive" >&2
        exit 1
    fi
    curl --fail --location --retry 3 --proto '=https' --tlsv1.2 \
        "https://downloads.xiph.org/releases/opus/opus-$version.tar.gz" -o "$entry/source.tar.gz" >&2
    printf '%s  %s\n' "$source_sha" "$entry/source.tar.gz" | shasum -a 256 -c - >&2
    mv "$entry/source.tar.gz" "$archive"
fi
printf '%s  %s\n' "$source_sha" "$archive" | shasum -a 256 -c - >&2
tar -xzf "$archive" -C "$work"
mkdir -p "$work/build" "$work/sdk/lib"
# Autoconf expands CFLAGS as a word list. Keep SDK paths out of that list;
# the wrapper passes the actual SDK/target as separate, quoted arguments.
cat > "$work/build/fr-opus-cc" <<'COMPILER'
#!/bin/sh
exec xcrun --sdk "$FR_OPUS_SDK" clang -target "$FR_OPUS_TARGET" \
    -isysroot "$FR_OPUS_SDKROOT" "$@"
COMPILER
chmod +x "$work/build/fr-opus-cc"
echo "build-opus.sh: Opus $version for $target" >&2
(
    cd "$work/build"
    export FR_OPUS_SDK="$sdk" FR_OPUS_TARGET="$target" FR_OPUS_SDKROOT="$sdkroot"
    # Retain standard Opus PLC, excluding neural models and enhancements.
    CC=./fr-opus-cc AR="xcrun --sdk $sdk ar" RANLIB="xcrun --sdk $sdk ranlib" \
    CFLAGS="-O2 -fPIC" LDFLAGS= \
        "$work/opus-$version/configure" --host="$host" --prefix="$work/sdk" \
        --disable-shared --enable-static --with-pic --disable-doc \
        --disable-extra-programs --disable-dred --disable-deep-plc --disable-osce \
        --disable-rtcd --disable-asm --disable-intrinsics
    make -j "${FR_CARGO_JOBS:-2}"
    cp .libs/libopus.a "$work/sdk/lib/libopus.a"
) >&2
xcrun lipo "$work/sdk/lib/libopus.a" -verify_arch "$arch"
mkdir -p "$entry/lib"
cp "$work/sdk/lib/libopus.a" "$entry/lib/libopus.a"
cp "$work/opus-$version/COPYING" "$entry/OPUS-LICENSE.txt"
library="$entry/lib"
digest=$(shasum -a 256 "$library/libopus.a" | cut -d ' ' -f 1)
printf '%s\n%s\n' "$library" "$digest" > "$entry/complete.receipt"
mv "$entry/complete.receipt" "$receipt"
printf '%s\n' "$library"
