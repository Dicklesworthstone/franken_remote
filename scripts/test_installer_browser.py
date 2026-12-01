#!/usr/bin/env python3
"""Exercise the installer's real source-build functions with recorded builders.

No packages are installed and no Rust compilation is claimed by these tests.
The browser recipe's subprocess ordering is tested separately in
test_browser_host_build.cjs; generated-WASM and native builds remain real gates.
"""

from __future__ import annotations

import os
from pathlib import Path
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parent.parent
PROGRAM = r'''
FR_INSTALL_LIB_ONLY=1
source "$FR_TEST_INSTALLER"
OS=linux
PKG=apt
CLIENT_ONLY="$FR_TEST_CLIENT_ONLY"
HOST="$FR_TEST_HOST"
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
run_cargo() { record cargo "${FR_WEB_ASSET_DIR:-}" "$@"; }
install_linux_packages() { record packages "$@"; return 1; }
node() {
  record node "${CARGO_TARGET_DIR:-}" "$@"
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


def build(*, client_only=False, host=False, no_deps=False, historical=False, fail=False):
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
        "FR_TEST_ROOT": str(directory),
        "FR_TEST_LOG": str(log),
        "FR_TEST_CLIENT_ONLY": str(int(client_only)),
        "FR_TEST_HOST": str(int(host)),
        "FR_TEST_NO_DEPS": str(int(no_deps)),
        "FR_TEST_FAIL_BROWSER": str(int(fail)),
        # A caller's old bundle must not select the new Linux host's assets.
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

    def test_client_only_never_invokes_node_or_the_browser_builder(self):
        result, calls, _, _ = build(client_only=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(any(call[0] in ("node", "packages") for call in calls))
        cargo = [call for call in calls if call[0] == "cargo"]
        self.assertEqual(len(cargo), 1)
        self.assertIn("fr-native", cargo[0])
        self.assertNotIn("frd", cargo[0])

    def test_historical_ref_without_browser_recipe_keeps_its_original_build(self):
        result, calls, _, _ = build(historical=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse(any(call[0] == "node" for call in calls))
        cargo = [call for call in calls if call[0] == "cargo"]
        self.assertEqual(len(cargo), 2)
        self.assertIn("frd", cargo[0])
        self.assertIn("fr-native", cargo[1])

    def test_failed_browser_build_never_falls_back_or_reports_completion(self):
        result, calls, _, _ = build(host=True, fail=True)
        self.assertEqual(result.returncode, 1)
        self.assertFalse(any(call[0] in ("cargo", "complete") for call in calls))
        self.assertIn("Browser host build failed", result.stderr)


if __name__ == "__main__":
    unittest.main()
