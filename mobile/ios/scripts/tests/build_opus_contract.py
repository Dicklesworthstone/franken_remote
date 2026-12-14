#!/usr/bin/env python3
"""Exercise the shipping Opus build script's command and cache contracts.

SDK/compiler/lipo fixtures deliberately produce no native code. These tests
catch invocation errors before a slow Apple build; they do not qualify an SDK,
Opus archive, decoder, or device. Fixture source authentication is separate from
the production pinned-source check. Temporary evidence is retained for review.
"""

import hashlib
import io
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile
import unittest


SCRIPT = Path(os.environ.get("FR_OPUS_BUILD_SCRIPT_TEST_SUBJECT", Path(__file__).parents[1] / "build-opus.sh")).resolve()
TARGETS = ("aarch64-apple-ios", "aarch64-apple-ios-sim", "x86_64-apple-ios")

TOOLS = r'''#!/usr/bin/env python3
import hashlib, json, os
from pathlib import Path
import sys
tool = Path(sys.argv[0]).name
args = sys.argv[1:]
with open(os.environ["CONTRACT_JOURNAL"], "a") as out:
    out.write(json.dumps([tool, args]) + "\n")
if tool == "clang":
    assert args == ["--version"]
    print("fixture compiler: command contract only")
elif tool == "xcrun":
    if args[0] == "lipo":
        # Apple's CLI is lipo <input_file> -verify_arch <arch> ... .
        # Everything after -verify_arch is an architecture, never a pathname.
        assert len(args) == 4 and args[2] == "-verify_arch", args
        library, arch = Path(args[1]), args[3]
        assert library.is_file() and arch in ("arm64", "x86_64"), args
        assert library.read_text().split("=", 1)[1].split("-", 1)[0] == arch
        if os.environ.get("CONTRACT_REJECT_ARCH") == "1":
            sys.exit(1)
    else:
        assert args[:1] == ["--sdk"] and args[1] in ("iphoneos", "iphonesimulator")
        action = args[2:]
        if action == ["--show-sdk-path"]:
            print(os.environ["CONTRACT_SDK"])
        elif action == ["--show-sdk-version"]:
            print("fixture-17.0")
        elif action == ["--find", "clang"]:
            print(Path(sys.argv[0]).with_name("clang"))
        else:
            assert action[0:2] == ["clang", "-target"]
            assert action[3:5] == ["-isysroot", os.environ["CONTRACT_SDK"]], action
            assert action[5:] == ["--version"]
elif tool == "shasum":
    if args == ["-a", "256", "-c", "-"]:
        digest, source = sys.stdin.read().strip().split(None, 1)
        assert digest == os.environ["CONTRACT_PIN"]
        assert source == os.environ["FR_IOS_OPUS_SOURCE"]
        assert hashlib.sha256(Path(source).read_bytes()).hexdigest() == os.environ["CONTRACT_SOURCE_SHA"]
    else:
        os.execv(os.environ["CONTRACT_SHASUM"], [os.environ["CONTRACT_SHASUM"], *args])
elif tool == "make":
    assert args == ["-j", "1"]
    Path(".libs").mkdir()
    Path(".libs/libopus.a").write_text("contract-target=" + os.environ["FR_OPUS_TARGET"])
else:
    raise AssertionError("unexpected tool/network request: " + tool)
'''


class BuildOpusContract(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.root = Path(tempfile.mkdtemp(prefix="fr-ios-opus-contract-"))
        cls.bin = cls.root / "tools"
        cls.bin.mkdir()
        for name in ("xcrun", "clang", "shasum", "make", "curl"):
            path = cls.bin / name
            path.write_text(TOOLS)
            path.chmod(0o755)
        source = SCRIPT.read_text()
        version = re.search(r"^version=(.+)$", source, re.M)[1]
        pin = re.search(r"^source_sha=(.+)$", source, re.M)[1]
        archive = cls.root / "fixture-source.tar.gz"
        configure = b'#!/bin/sh\nset -eu\n[ "$CC" = ./fr-opus-cc ]\n./fr-opus-cc --version\n'
        with tarfile.open(archive, "w:gz") as tar:
            for name, data, mode in (("configure", configure, 0o755), ("COPYING", b"command-contract fixture\n", 0o644)):
                entry = tarfile.TarInfo(f"opus-{version}/{name}")
                entry.size, entry.mode = len(data), mode
                tar.addfile(entry, io.BytesIO(data))
        cls.journal = cls.root / "commands.jsonl"
        cls.env = dict(os.environ, PATH=str(cls.bin) + os.pathsep + os.environ["PATH"],
                       FR_IOS_OPUS_SOURCE=str(archive), FR_CARGO_JOBS="1",
                       CONTRACT_SOURCE_SHA=hashlib.sha256(archive.read_bytes()).hexdigest(),
                       CONTRACT_PIN=pin, CONTRACT_SHASUM=shutil.which("shasum"),
                       CONTRACT_JOURNAL=str(cls.journal), CONTRACT_SDK=str(cls.root / "SDK with spaces"))
        print(f"Command-contract evidence retained at {cls.root}", flush=True)

    def run_build(self, target, cache, reject=False):
        return subprocess.run(["sh", str(SCRIPT), target, str(cache)], text=True,
                              capture_output=True, env=dict(self.env, CONTRACT_REJECT_ARCH="1" if reject else "0"))

    def make_count(self):
        return sum(json.loads(line)[0] == "make" for line in self.journal.read_text().splitlines())

    def test_fresh_cached_and_corrupt_archives_for_every_target(self):
        for target in TARGETS:
            with self.subTest(target=target):
                cache = self.root / ("cache with spaces " + target)
                fresh = self.run_build(target, cache)
                self.assertEqual(fresh.returncode, 0, fresh.stderr)
                original = Path(fresh.stdout.strip())
                self.assertTrue((original / "libopus.a").is_file())
                builds = self.make_count()
                cached = self.run_build(target, cache)
                self.assertEqual(cached.returncode, 0, cached.stderr)
                self.assertEqual(cached.stdout, fresh.stdout)
                self.assertEqual(self.make_count(), builds)
                # A changed cached archive cannot bypass the actual hash check.
                (original / "libopus.a").write_text("changed archive")
                rebuilt = self.run_build(target, cache)
                self.assertEqual(rebuilt.returncode, 0, rebuilt.stderr)
                self.assertNotEqual(rebuilt.stdout, fresh.stdout)
                self.assertEqual(self.make_count(), builds + 1)

    def test_failed_architecture_verification_publishes_no_receipt(self):
        cache = self.root / "rejected fresh archive"
        failed = self.run_build(TARGETS[0], cache, reject=True)
        self.assertNotEqual(failed.returncode, 0)
        self.assertEqual(failed.stdout, "")
        self.assertEqual(list(cache.glob("*.receipt")), [])

    def test_cached_architecture_refusal_is_not_reported_as_success(self):
        cache = self.root / "rejected cached archive"
        fresh = self.run_build(TARGETS[0], cache)
        self.assertEqual(fresh.returncode, 0, fresh.stderr)
        builds = self.make_count()
        failed = self.run_build(TARGETS[0], cache, reject=True)
        self.assertNotEqual(failed.returncode, 0)
        self.assertEqual(failed.stdout, "")
        self.assertEqual(self.make_count(), builds)


if __name__ == "__main__":
    unittest.main()
