#!/usr/bin/env python3
"""Exercise the installer's real source-build functions with recorded builders.

No packages are installed and no Rust compilation is claimed by these tests.
The browser recipe's subprocess ordering is tested separately in
test_browser_host_build.cjs; generated-WASM and native builds remain real gates.
"""

from __future__ import annotations

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parent.parent
PROGRAM = r'''
FR_INSTALL_LIB_ONLY=1
source "$FR_TEST_INSTALLER"
OS="$FR_TEST_OS"
if [ "$OS" = darwin ]; then PKG=brew; else PKG=apt; fi
CLIENT_ONLY="$FR_TEST_CLIENT_ONLY"
HOST="$FR_TEST_HOST"
AUDIO="$FR_TEST_AUDIO"
NO_DEPS="$FR_TEST_NO_DEPS"
QUIET=1
CACHE_DIR="$FR_TEST_ROOT/cache with spaces"
SRC_DIR="$CACHE_DIR/src"
BUILD_TARGET_DIR="$CACHE_DIR/target"
TMP="$FR_TEST_ROOT/temporary install"
mkdir -p "$TMP" "$CACHE_DIR"
record() {
  printf '%s\0' "$@" >>"$FR_TEST_LOG"
  printf '\n' >>"$FR_TEST_LOG"
}
ensure_build_prerequisites() { record prerequisites; }
checkout_source() { INSTALLED_COMMIT=0123456789abcdef; record checkout "$@"; }
rustup() { record rustup "$@"; }
run_cargo() { record cargo "${FR_WEB_ASSET_DIR:-}" "${FR_NATIVE_OPUS_LIBRARY_DIR:-}" "$@"; }
install_linux_packages() { record packages "$@"; return 1; }
ask_yn() { record question "$@"; return 0; }
run_with_spinner() { record spinner "$1"; shift; "$@"; }
brew() {
  record brew "$@"
  if [ "$1" = --prefix ]; then printf '%s\n' "$FR_TEST_ROOT/opus sdk"; fi
  if [ "$1" = install ] && [ "$2" = node ]; then FR_TEST_NODE_READY=1; fi
}
node() {
  record node "${CARGO_TARGET_DIR:-}" "$@"
  if [ "$1" = -e ]; then [ "$FR_TEST_NODE_READY" = 1 ] || return 1; fi
  if [ "$1" = "$SRC_DIR/scripts/build-browser-host.cjs" ]; then
    [ "$FR_TEST_FAIL_BROWSER" = 0 ] || return 7
  fi
}
select_binaries
# Deliberately call in a conditional: a failed browser build must explicitly
# stop the installer even when a surrounding caller disables errexit.
if build_from_source; then
  record complete "$INSTALLED_SOURCE" "$PAYLOAD_DIR"
else
  exit $?
fi
'''


def build(*, client_only=False, host=False, no_deps=False, historical=False,
          fail=False, os_name="linux", audio=False, node_ready=True):
    directory = Path(tempfile.mkdtemp(prefix="fr-installer-browser-"))
    source = directory / "cache with spaces" / "src"
    scripts = source / "scripts"
    scripts.mkdir(parents=True)
    if not historical:
        (scripts / "build-browser-host.cjs").write_text(
            (ROOT / "scripts" / "build-browser-host.cjs").read_text(encoding="utf-8"),
            encoding="utf-8",
        )
    log = directory / "calls"
    environment = {
        **os.environ,
        "FR_TEST_INSTALLER": str(ROOT / "install.sh"),
        "FR_TEST_OS": os_name,
        "FR_TEST_AUDIO": str(int(audio)),
        "FR_TEST_NODE_READY": str(int(node_ready)),
        "FR_TEST_ROOT": str(directory),
        "FR_TEST_LOG": str(log),
        "FR_TEST_CLIENT_ONLY": str(int(client_only)),
        "FR_TEST_HOST": str(int(host)),
        "FR_TEST_NO_DEPS": str(int(no_deps)),
        "FR_TEST_FAIL_BROWSER": str(int(fail)),
        # A caller's old bundle must not select the new host's assets.
        "FR_WEB_ASSET_DIR": "/older-build/browser-package",
    }
    result = subprocess.run(
        ["bash", "-c", PROGRAM], env=environment, cwd=ROOT,
        capture_output=True, text=True, timeout=15,
    )
    calls = [
        line.rstrip(b"\0").decode().split("\0")
        for line in log.read_bytes().splitlines()
    ]
    return result, calls, directory, source


class BrowserInstallerTests(unittest.TestCase):
    def host_build(self, *, host=False, no_deps=False):
        result, calls, directory, source = build(host=host, no_deps=no_deps)
        self.assertEqual(result.returncode, 0, result.stderr)
        browser = [call for call in calls if call[0] == "node" and call[2] != "-e"]
        self.assertEqual(len(browser), 1)
        expected = [str(source / "scripts" / "build-browser-host.cjs")]
        if not no_deps:
            expected.append("--install-tools")
        bundle = str(directory / "temporary install" / "browser-bundle")
        expected.append(bundle)
        self.assertEqual(browser[0][2:], expected)
        self.assertEqual(browser[0][1], str(source.parent / "target"))
        cargo = [call for call in calls if call[0] == "cargo"]
        self.assertEqual(len(cargo), 1)
        self.assertIn("fr-native", cargo[0])
        self.assertNotIn("frd", cargo[0])  # The common recipe owns its build.
        self.assertEqual(cargo[0][1], bundle)
        self.assertLess(calls.index(browser[0]), calls.index(cargo[0]))
        self.assertIn("fr-observation-indicator", cargo[0])
        self.assertEqual(calls[-1][0:2], ["complete", "source"])

    def test_full_linux_source_install_embeds_its_own_tested_bundle(self):
        self.host_build()

    def test_host_setup_source_install_uses_the_same_browser_build(self):
        self.host_build(host=True)

    def test_no_deps_never_authorizes_generator_installation(self):
        self.host_build(host=True, no_deps=True)

    def test_macos_host_keeps_its_bundle_across_all_later_native_builds(self):
        for audio in (False, True):
            with self.subTest(audio=audio):
                result, calls, directory, source = build(os_name="darwin", audio=audio)
                self.assertEqual(result.returncode, 0, result.stderr)
                browser = [call for call in calls if call[0] == "node" and call[2] != "-e"]
                self.assertEqual(len(browser), 1)
                bundle = str(directory / "temporary install" / "browser-bundle")
                self.assertEqual(browser[0][2:], [
                    str(source / "scripts" / "build-browser-host.cjs"), "--install-tools", bundle,
                ])
                cargo = [call for call in calls if call[0] == "cargo"]
                self.assertEqual(len(cargo), 2)
                for call in cargo:
                    self.assertIn("fr-native", call)
                    self.assertNotIn("frd", call)
                    self.assertEqual(call[1], bundle)
                    self.assertLess(calls.index(browser[0]), calls.index(call))
                    if audio:
                        self.assertEqual(call[2], str(directory / "opus sdk" / "lib"))
                features = cargo[0][cargo[0].index("--features") + 1].split(",")
                self.assertIn("macos-media", features)
                self.assertIn("macos-input", features)
                self.assertIn("macos-session-monitor", features)
                self.assertEqual("macos-host-audio" in features, audio)
                self.assertEqual("macos-audio" in features, audio)
                self.assertEqual("macos-microphone" in features, audio)
                self.assertIn("--no-default-features", cargo[1])
                self.assertIn("macos-observation-indicator", cargo[1])
                self.assertIn("fr-observation-indicator", cargo[1])
                self.assertEqual(calls[-1][0:2], ["complete", "source"])

    def test_macos_can_provision_node_only_with_dependency_permission(self):
        result, calls, _, _ = build(os_name="darwin", node_ready=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn(["brew", "install", "node"], calls)
        self.assertFalse(any(call[0] == "packages" for call in calls))
        self.assertTrue(any(call[0] == "question" for call in calls))

    def test_macos_no_deps_refuses_missing_node_without_installing_or_building(self):
        result, calls, _, _ = build(os_name="darwin", node_ready=False, no_deps=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(any(call[0] in ("brew", "packages", "question", "cargo", "complete") for call in calls))
        self.assertIn("Node.js 18", result.stderr)

    def test_macos_no_deps_reuses_tools_without_authorizing_generator_installation(self):
        result, calls, _, _ = build(os_name="darwin", no_deps=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        browser = [call for call in calls if call[0] == "node" and call[2] != "-e"]
        self.assertEqual(len(browser), 1)
        self.assertNotIn("--install-tools", browser[0])
        self.assertFalse(any(call[0] in ("brew", "packages", "question") for call in calls))

    def test_client_only_never_invokes_node_or_the_browser_builder(self):
        for os_name in ("linux", "darwin"):
            with self.subTest(os_name=os_name):
                result, calls, _, _ = build(client_only=True, os_name=os_name)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertFalse(any(call[0] in ("node", "packages", "brew") for call in calls))
                cargo = [call for call in calls if call[0] == "cargo"]
                self.assertEqual(len(cargo), 1)
                self.assertIn("fr-native", cargo[0])
                self.assertNotIn("frd", cargo[0])

    def test_historical_ref_without_browser_recipe_keeps_its_original_build(self):
        for os_name in ("linux", "darwin"):
            with self.subTest(os_name=os_name):
                result, calls, _, _ = build(historical=True, os_name=os_name)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertFalse(any(call[0] == "node" for call in calls))
                cargo = [call for call in calls if call[0] == "cargo"]
                self.assertEqual(len(cargo), 3 if os_name == "darwin" else 2)
                self.assertIn("frd", cargo[0])
                self.assertIn("fr-native", cargo[1])
                if os_name == "darwin":
                    self.assertIn("macos-host", cargo[0])
                    self.assertIn("fr-observation-indicator", cargo[2])

    def test_failed_browser_build_never_falls_back_or_reports_completion(self):
        for os_name in ("linux", "darwin"):
            with self.subTest(os_name=os_name):
                result, calls, _, _ = build(host=True, fail=True, os_name=os_name)
                self.assertEqual(result.returncode, 1)
                self.assertFalse(any(call[0] in ("cargo", "complete") for call in calls))
                self.assertIn("Browser host build failed", result.stderr)


@unittest.skipUnless(shutil.which("zsh"), "the checkout installer uses macOS's zsh")
class MacCheckoutInstallerTests(unittest.TestCase):
    def build(self, *, fail=False, skip_build=False):
        directory = Path(tempfile.mkdtemp(prefix="fr-macos-checkout-browser-"))
        repo = directory / "checkout with spaces"
        repo.mkdir()
        log = directory / "calls"
        script = (ROOT / "scripts" / "macos" / "install-host.sh").read_text(encoding="utf-8")
        settings_start = script.index("target=${CARGO_TARGET_DIR:-$repo/target}")
        settings = script[settings_start:script.index("\nnative_features=", settings_start)]
        build_start = script.index("if (( ! skip_build )); then\n")
        build_block = script[build_start:script.index("\nstage=$(mktemp", build_start)]
        # Run the original build block under its real shell. Signing, service
        # registration and stage cleanup are outside this orchestration test.
        program = r'''
set -euo pipefail
repo="$FR_TEST_REPO"
skip_build="$FR_TEST_SKIP_BUILD"
native_features=macos-media,macos-input,macos-desktop,macos-session-monitor
record() {
  printf '%s\0' "$@" >>"$FR_TEST_LOG"
  printf '\n' >>"$FR_TEST_LOG"
}
node() {
  record node "$PWD" "${FR_WEB_ASSET_DIR:-}" "${CARGO_TARGET_DIR:-}" "$@"
  if [[ $1 != -e ]]; then
    [[ $FR_TEST_FAIL_BROWSER = 0 ]] || return 7
    [[ ! -e $FR_WEB_ASSET_DIR ]] || return 8
  fi
}
cargo() { record cargo "${FR_WEB_ASSET_DIR:-}" "${CARGO_TARGET_DIR:-}" "$@"; }
'''
        result = subprocess.run(
            ["zsh", "-c", program + settings + "\n" + build_block + "\nrecord complete\n"],
            cwd=directory, capture_output=True, text=True, timeout=15,
            env={
                **os.environ,
                "FR_TEST_REPO": str(repo), "FR_TEST_LOG": str(log),
                "FR_TEST_FAIL_BROWSER": str(int(fail)),
                "FR_TEST_SKIP_BUILD": str(int(skip_build)),
                "CARGO_TARGET_DIR": "relative build cache",
                "FR_WEB_ASSET_DIR": "/older-build/browser-package",
            },
        )
        calls = [line.rstrip(b"\0").decode().split("\0") for line in log.read_bytes().splitlines()]
        return result, calls, repo

    def test_documented_checkout_install_keeps_one_fresh_bundle_through_native_builds(self):
        result, calls, repo = self.build()
        self.assertEqual(result.returncode, 0, result.stderr)
        browser = [call for call in calls if call[0] == "node" and call[4] != "-e"]
        self.assertEqual(len(browser), 1)
        self.assertEqual(browser[0][1], str(repo))
        bundle = Path(browser[0][2])
        target = repo / "relative build cache"
        self.assertEqual(bundle.parent.parent, target)
        self.assertEqual(browser[0][3], str(target))
        self.assertEqual(browser[0][4:], [
            "scripts/build-browser-host.cjs", "--install-tools", str(bundle),
        ])
        cargo = [call for call in calls if call[0] == "cargo"]
        self.assertEqual(len(cargo), 2)
        for call in cargo:
            self.assertEqual(call[1:3], [str(bundle), str(target)])
            self.assertIn("fr-native", call)
            self.assertNotIn("frd", call)
            self.assertLess(calls.index(browser[0]), calls.index(call))
        self.assertIn("macos-observation-indicator", cargo[1])
        self.assertEqual(calls[-1], ["complete"])

    def test_checkout_browser_failure_stops_before_any_native_build_or_signing(self):
        result, calls, _ = self.build(fail=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(any(call[0] in ("cargo", "complete") for call in calls))

    def test_explicit_skip_build_never_runs_a_builder_or_installs_tools(self):
        result, calls, _ = self.build(skip_build=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(calls, [["complete"]])


class MacHostAppInstallerTests(unittest.TestCase):
    """Run the real app/DMG recipe with recorded native build and signing tools.

    Real file copies establish which daemon reaches the app. Stubbed tools
    establish ordering and refusal behavior, not native builds or signatures.
    """

    def build(self, *, fail=False, node_ready=True, changed=False, arch_failure=""):
        directory = Path(tempfile.mkdtemp(prefix="fr-mac-host-app-"))
        repo = directory / "checkout with spaces"
        script = repo / "mobile" / "macos-host" / "build.sh"
        script.parent.mkdir(parents=True)
        script.write_text(
            (ROOT / "mobile" / "macos-host" / "build.sh").read_text(encoding="utf-8"),
            encoding="utf-8",
        )
        (script.parent / "Info.plist").write_text(
            (ROOT / "mobile" / "macos-host" / "Info.plist").read_text(encoding="utf-8"),
            encoding="utf-8",
        )
        (repo / "LICENSE").write_text("fixture license\n", encoding="utf-8")
        sdk = directory / "trusted Opus SDK"
        sdk.mkdir()
        (sdk / "libopus.a").write_bytes(b"fixture archive")
        target = directory / "native build cache"
        output = directory / "new app output"
        log = directory / "calls"
        fixture = directory / "builders.sh"
        fixture.write_text(r'''
record() {
  printf '%s\0' "$@" >>"$FR_TEST_LOG"
  printf '\n' >>"$FR_TEST_LOG"
}
git() {
  record git "$@"
  if [[ "$3" == rev-parse ]]; then
    printf '0123456789abcdef0123456789abcdef01234567\n'
  elif [[ "$3" == diff && "$4" == --binary ]]; then
    if [[ " $* " == *" web "* && -f "$FR_TEST_ROOT/browser-changed" ]]; then
      printf 'changed browser source\n'
    else
      printf 'original source\n'
    fi
  fi
}
rustup() { record rustup "$@"; printf 'nightly-2026-08-31-aarch64-apple-darwin (fixture)\n'; }
lipo() {
  record lipo "$@"
  if [[ $# != 3 || ! -f "$1" || "$2" != -verify_arch || "$3" != arm64 ]]; then
    echo 'lipo requires the input file before -verify_arch arm64' >&2
    return 2
  fi
  if [[ "$FR_TEST_ARCH_FAILURE" == opus && "$1" == "$FR_NATIVE_OPUS_LIBRARY_DIR/libopus.a" ||
        "$FR_TEST_ARCH_FAILURE" == helper && "$1" == "$CARGO_TARGET_DIR/release/frd" ]]; then
    echo 'fixture artifact is invalid or lacks arm64' >&2
    return 1
  fi
}
node() {
  record node "$CARGO_TARGET_DIR" "$FR_WEB_ASSET_DIR" "$RUSTUP_TOOLCHAIN" "$@"
  if [[ "$1" == -e ]]; then
    [[ "$FR_TEST_NODE_READY" == 1 ]]
    return
  fi
  [[ "$FR_TEST_FAIL_BROWSER" == 0 ]] || return 7
  [[ $# == 3 && "$2" == --install-tools && "$3" == "$FR_WEB_ASSET_DIR" &&
     ! -e "$FR_WEB_ASSET_DIR" ]] || return 8
  mkdir -p "$FR_WEB_ASSET_DIR" "$CARGO_TARGET_DIR/release"
  printf 'fixture glue\n' > "$FR_WEB_ASSET_DIR/fr_web.js"
  printf 'fixture wasm\n' > "$FR_WEB_ASSET_DIR/fr_web_bg.wasm"
  printf 'browser-bundle=%s\n' "$FR_WEB_ASSET_DIR" > "$CARGO_TARGET_DIR/release/frd"
  if [[ "$FR_TEST_CHANGED" == 1 ]]; then
    touch "$FR_TEST_ROOT/browser-changed"
  fi
}
cargo() {
  record cargo "$CARGO_TARGET_DIR" "$FR_WEB_ASSET_DIR" "$RUSTUP_TOOLCHAIN" "$@"
  local target="$CARGO_TARGET_DIR" name
  while (( $# )); do
    case "$1" in
      --target-dir) target="$2"; shift 2 ;;
      --bin)
        name="$2"; shift 2
        mkdir -p "$target/release"
        printf 'plain native binary %s\n' "$name" > "$target/release/$name"
        ;;
      *) shift ;;
    esac
  done
}
codesign() { record codesign "$@"; }
sips() {
  record sips "$@"
  while [[ "$1" != --out ]]; do shift; done
  printf 'fixture icon\n' > "$2"
}
iconutil() {
  record iconutil "$@"
  while [[ "$1" != -o ]]; do shift; done
  printf 'fixture icon set\n' > "$2"
}
xcrun() {
  record xcrun "$@"
  while [[ "$1" != -o ]]; do shift; done
  printf 'fixture application\n' > "$2"
}
ditto() { record ditto "$@"; cp -R "$1" "$2"; }
hdiutil() {
  record hdiutil "$@"
  local output arg
  for arg in "$@"; do output="$arg"; done
  printf 'fixture disk image\n' > "$output"
}
''', encoding="utf-8")
        result = subprocess.run(
            ["bash", str(script), "--from-source", str(output), "Developer ID fixture"],
            cwd=directory, capture_output=True, text=True, timeout=15,
            env={
                **os.environ, "BASH_ENV": str(fixture),
                "FR_TEST_ROOT": str(directory), "FR_TEST_LOG": str(log),
                "FR_TEST_FAIL_BROWSER": str(int(fail)),
                "FR_TEST_NODE_READY": str(int(node_ready)),
                "FR_TEST_CHANGED": str(int(changed)),
                "FR_TEST_ARCH_FAILURE": arch_failure,
                "FR_NATIVE_OPUS_LIBRARY_DIR": str(sdk),
                "CARGO_TARGET_DIR": str(target),
                "FR_WEB_ASSET_DIR": "/older-build/browser-package",
                "RUSTUP_TOOLCHAIN": "caller-toolchain",
            },
        )
        calls = [line.rstrip(b"\0").decode().split("\0") for line in log.read_bytes().splitlines()]
        return result, calls, repo, output, target

    def test_signed_app_and_disk_image_receive_the_same_tested_browser_daemon(self):
        result, calls, repo, output, target = self.build()
        self.assertEqual(result.returncode, 0, result.stderr)
        browser = [call for call in calls if call[0] == "node" and call[4] != "-e"]
        self.assertEqual(len(browser), 1)
        bundle = output / "browser-bundle"
        self.assertEqual(browser[0][1:4], [
            str(target), str(bundle), "nightly-2026-08-31-aarch64-apple-darwin",
        ])
        self.assertEqual(browser[0][4:], [
            str(repo / "scripts" / "build-browser-host.cjs"), "--install-tools", str(bundle),
        ])
        cargo = [call for call in calls if call[0] == "cargo"]
        self.assertEqual(len(cargo), 2)
        for call in cargo:
            self.assertEqual(call[1:4], browser[0][1:4])
            self.assertIn("fr-native", call)
            self.assertNotIn("frd", call)
            self.assertLess(calls.index(browser[0]), calls.index(call))
        self.assertIn("macos-host-audio,macos-audio", cargo[0][cargo[0].index("--features") + 1])
        self.assertIn("macos-observation-indicator", cargo[1])
        app = output / "FrankenRemote Host.app"
        daemon = app / "Contents" / "Helpers" / "frd"
        expected = f"browser-bundle={bundle}\n"
        self.assertEqual(daemon.read_text(encoding="utf-8"), expected)
        self.assertEqual(
            (output / "installer" / app.name / "Contents" / "Helpers" / "frd").read_text(encoding="utf-8"),
            expected,
        )
        image = output / "FrankenRemote-Host-macOS.dmg"
        self.assertTrue(image.is_file())
        self.assertTrue(any(call[0] == "codesign" and call[-1] == str(daemon) for call in calls))
        self.assertEqual(calls[-1], ["codesign", "--timestamp", "--sign", "Developer ID fixture", str(image)])
        self.assertEqual(len([call for call in calls if call[0] == "lipo"]), 8)
        self.assertEqual(
            (app / "Contents" / "Resources" / "host-revision.txt").read_text().splitlines()[0],
            "0123456789abcdef0123456789abcdef01234567",
        )

    def test_browser_build_failure_prevents_helper_builds_signing_and_disk_image(self):
        result, calls, _, output, _ = self.build(fail=True)
        self.assertEqual(result.returncode, 7, result.stderr)
        self.assertFalse(any(call[0] in ("cargo", "codesign", "xcrun", "hdiutil") for call in calls))
        self.assertFalse((output / "FrankenRemote-Host-macOS.dmg").exists())

    def test_old_node_refuses_before_native_builds_or_packaging(self):
        result, calls, _, output, _ = self.build(node_ready=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Node.js 18", result.stderr)
        self.assertFalse(any(call[0] in ("cargo", "codesign", "xcrun", "hdiutil") for call in calls))
        self.assertFalse((output / "FrankenRemote-Host-macOS.dmg").exists())

    def test_browser_source_changes_cannot_produce_a_signed_app_from_mixed_sources(self):
        result, calls, _, output, _ = self.build(changed=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("source changed during the build", result.stderr)
        self.assertFalse(any(call[0] in ("codesign", "xcrun", "hdiutil") for call in calls))
        self.assertFalse((output / "FrankenRemote-Host-macOS.dmg").exists())
        snapshots = [call for call in calls if call[0] == "git" and "--binary" in call]
        self.assertEqual(len(snapshots), 2)
        for snapshot in snapshots:
            for required in ("web", "scripts/build-browser-host.cjs", "scripts/build-web.cjs"):
                self.assertIn(required, snapshot)

    def test_invalid_opus_or_helper_architecture_stops_before_disk_image_creation(self):
        for artifact in ("opus", "helper"):
            with self.subTest(artifact=artifact):
                result, calls, _, output, _ = self.build(arch_failure=artifact)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("invalid or lacks arm64", result.stderr)
                self.assertFalse(any(call[0] == "hdiutil" for call in calls))
                self.assertFalse((output / "FrankenRemote-Host-macOS.dmg").exists())


if __name__ == "__main__":
    unittest.main()
