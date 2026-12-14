"use strict";

// Execute the actual host and browser recipes with recorded compiler/generator
// subprocesses. These tests establish ordering, pinning and failure behavior;
// they are not a substitute for compiling or executing the generated WASM.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const test = require("node:test");
const vm = require("node:vm");

const repository = path.resolve(__dirname, "..");
const recipes = new Map(["build-browser-host.cjs", "build-web.cjs"].map((name) => [
    name, fs.readFileSync(path.join(__dirname, name), "utf8"),
]));
const lock = fs.readFileSync(path.join(repository, "Cargo.lock"), "utf8");
const version = lock.match(/\[\[package\]\]\nname = "wasm-bindgen"\nversion = "([^"]+)"/)[1];

function harness(options = {}) {
    const root = fs.mkdtempSync(path.join(os.tmpdir(), "fr-browser-build-"));
    const target = path.join(root, "build cache with spaces");
    const output = path.join(root, "browser package");
    const toolRoot = path.join(target, "browser-tools", `wasm-bindgen-${version}`);
    const generator = path.join(toolRoot, "bin", "wasm-bindgen");
    const calls = [];
    const messages = [];
    let cachedVersion = options.cachedVersion;
    const env = { PATH: "/fixture/tools", CARGO_TARGET_DIR: target, FR_WEB_ASSET_DIR: "/old/package" };
    fs.mkdirSync(path.join(root, "scripts"));
    fs.writeFileSync(path.join(root, "Cargo.lock"), lock);
    if (options.existingOutput) fs.mkdirSync(output);

    function execute(name, args, childEnv) {
        const scriptProcess = {
            argv: [process.execPath, path.join(root, "scripts", name), ...args],
            execPath: process.execPath, platform: options.platform || "linux", env: childEnv, exitCode: 0,
        };
        vm.runInNewContext(recipes.get(name), {
            __dirname: path.join(root, "scripts"), process: scriptProcess,
            console: { log: (value) => messages.push(value), error: (value) => messages.push(value) },
            require: (module) => module === "node:child_process" ? { spawnSync: spawn } : require(module),
        }, { filename: name });
        return { status: scriptProcess.exitCode, stdout: "", stderr: "" };
    }

    function spawn(command, args, settings) {
        calls.push({ command, args: Array.from(args), env: { ...settings.env } });
        const success = { status: 0, stdout: "", stderr: "" };
        if (command === "rustc") {
            return { ...success, stdout: options.compiler || "rustc 1.100.0-nightly (908501772 2026-08-30)\n" };
        }
        if (args[0] === "--version") {
            const cacheOnPath = settings.env.PATH.startsWith(`${path.dirname(generator)}${path.delimiter}`);
            const selected = command === generator || cacheOnPath ? cachedVersion : options.pathVersion;
            return selected ? { ...success, stdout: `wasm-bindgen ${selected}\n` }
                : { status: null, error: new Error("fixture executable absent"), stdout: "", stderr: "" };
        }
        if (command === "cargo" && args[0] === "install") {
            cachedVersion = options.installedVersion || version;
            return { ...success, status: options.installFails ? 1 : 0 };
        }
        if (command === process.execPath && args[0] === path.join(root, "scripts", "build-web.cjs")) {
            return execute("build-web.cjs", args.slice(1), settings.env);
        }
        if (command === "wasm-bindgen") {
            assert.equal(args[0], path.join(target, "wasm32-unknown-unknown", "release", "fr_web.wasm"));
            assert.equal(args[args.indexOf("--out-dir") + 1], output);
            if (options.generatorFails) return { ...success, status: 1 };
            fs.writeFileSync(path.join(output, "fr_web.js"), "// simulated generator output\n");
            fs.writeFileSync(path.join(output, "fr_web_bg.wasm"), Buffer.from([0, 97, 115, 109, 1, 0, 0, 0]));
            return success;
        }
        if (command === process.execPath && args.includes("--test")) {
            assert.equal(settings.env.FR_WEB_WASM_PACKAGE, output);
            assert.ok(args.includes("web/tests/wasm_audio.cjs"));
            assert.ok(args.includes("web/tests/wasm_transport.cjs"));
            return { ...success, status: options.testsFail ? 1 : 0 };
        }
        if (command === "cargo" && args.includes("fr-web")) {
            return { ...success, status: options.wasmBuildFails ? 1 : 0 };
        }
        if (command === "cargo" && args.includes("frd")) {
            return { ...success, status: options.hostBuildFails ? 1 : 0 };
        }
        throw new Error(`Unexpected recipe subprocess: ${command} ${args.join(" ")}`);
    }

    const args = options.installTools ? ["--install-tools", output] : [output];
    const result = execute("build-browser-host.cjs", args, env);
    return { result, calls, messages, target, output, toolRoot, generator };
}

function hostCalls(run) {
    return run.calls.filter((call) => call.command === "cargo" && call.args.includes("frd"));
}

test("the exact existing generator builds and tests the pair before embedding it", () => {
    const run = harness({ pathVersion: version });
    assert.equal(run.result.status, 0, run.messages.join("\n"));
    assert.equal(run.calls.filter((call) => call.args[0] === "install").length, 0);
    const host = hostCalls(run);
    assert.equal(host.length, 1);
    assert.equal(host[0].env.FR_WEB_ASSET_DIR, run.output);
    assert.deepEqual(host[0].args, ["build", "--release", "--locked", "-p", "frd", "--bin", "frd", "--target-dir", run.target]);
    assert.ok(run.calls.findIndex((call) => call.args.includes("--test")) < run.calls.indexOf(host[0]));
    assert.equal(fs.readFileSync(path.join(run.output, "package.json"), "utf8"), '{"type":"module","private":true}\n');
});

test("macOS embeds the same tested WASM pair in a native macos-host build", () => {
    for (const tools of [{ pathVersion: version }, { installTools: true }]) {
        const run = harness({ platform: "darwin", ...tools });
        assert.equal(run.result.status, 0, run.messages.join("\n"));
        const host = hostCalls(run);
        assert.equal(host.length, 1);
        assert.deepEqual(host[0].args, [
            "build", "--release", "--locked", "-p", "frd", "--bin", "frd",
            "--features", "macos-host", "--target-dir", run.target,
        ]);
        assert.equal(host[0].env.FR_WEB_ASSET_DIR, run.output);
        const wasm = run.calls.find((call) => call.command === "cargo" && call.args.includes("fr-web"));
        assert.ok(wasm.args.includes("wasm32-unknown-unknown"));
        assert.ok(!wasm.args.includes("macos-host"));
        assert.ok(run.calls.findIndex((call) => call.args.includes("--test")) < run.calls.indexOf(host[0]));
    }
});

test("unsupported native platforms refuse before provisioning or building", () => {
    for (const platform of ["win32", "freebsd"]) {
        const run = harness({ platform, installTools: true });
        assert.equal(run.result.status, 1);
        assert.equal(run.calls.length, 0);
        assert.equal(fs.existsSync(run.output), false);
    }
});

test("an exact cached generator takes precedence over a mismatched global CLI without installation", () => {
    const run = harness({ pathVersion: "0.0.1", cachedVersion: version });
    assert.equal(run.result.status, 0, run.messages.join("\n"));
    assert.equal(run.calls.filter((call) => call.args[0] === "install").length, 0);
    assert.ok(hostCalls(run)[0].env.PATH.startsWith(path.dirname(run.generator) + path.delimiter));
});

test("missing or mismatched tools never install implicitly", () => {
    for (const pathVersion of [undefined, "0.0.1"]) {
        const run = harness({ pathVersion });
        assert.equal(run.result.status, 1);
        assert.equal(run.calls.filter((call) => call.command === "cargo").length, 0);
        assert.equal(fs.existsSync(run.output), false);
        assert.ok(run.messages.some((message) => message.includes(`wasm-bindgen ${version} is required`)));
    }
});

test("explicit provisioning pins Cargo.lock and installs only the needed binary in the build cache", () => {
    const run = harness({ pathVersion: "0.0.1", installTools: true });
    assert.equal(run.result.status, 0, run.messages.join("\n"));
    const installs = run.calls.filter((call) => call.args[0] === "install");
    assert.equal(installs.length, 1);
    assert.deepEqual(installs[0].args, [
        "install", "--locked", "--version", `=${version}`, "--bin", "wasm-bindgen",
        "--root", run.toolRoot, "wasm-bindgen-cli",
    ]);
    assert.equal(installs[0].env.CARGO_TARGET_DIR, path.join(run.target, "browser-tools-build"));
    assert.equal(hostCalls(run).length, 1);
});

test("a failed install or a generator that still mismatches cannot build the host", () => {
    for (const options of [{ installFails: true }, { installedVersion: "0.0.1" }]) {
        const run = harness({ installTools: true, ...options });
        assert.equal(run.result.status, 1);
        assert.equal(hostCalls(run).length, 0);
        assert.equal(fs.existsSync(run.output), false);
    }
});

test("the browser recipe rejects the wrong compiler before any host build", () => {
    const run = harness({ pathVersion: version, compiler: "rustc other" });
    assert.equal(run.result.status, 1);
    assert.equal(hostCalls(run).length, 0);
    assert.equal(fs.existsSync(run.output), false);
});

test("WASM compilation, generation and generated-package test failures never fall back to an assetless host", () => {
    for (const platform of ["linux", "darwin"]) {
        for (const failure of ["wasmBuildFails", "generatorFails", "testsFail"]) {
            const run = harness({ platform, pathVersion: version, [failure]: true });
            assert.equal(run.result.status, 1, failure);
            assert.equal(hostCalls(run).length, 0, failure);
            // Refusing the platform before the failed stage is not evidence
            // that a supported host preserves its generation/test gate.
            assert.ok(run.calls.some((call) => call.args.includes("fr-web")));
        }
    }
});

test("native host build failure is reported without replacing the qualified pair", () => {
    const run = harness({ pathVersion: version, hostBuildFails: true });
    assert.equal(run.result.status, 1);
    assert.equal(hostCalls(run).length, 1);
    assert.equal(fs.existsSync(path.join(run.output, "fr_web_bg.wasm")), true);
});

test("an existing output is preserved before any installation or build", () => {
    const run = harness({ existingOutput: true, installTools: true });
    assert.equal(run.result.status, 1);
    assert.equal(run.calls.length, 0);
    assert.deepEqual(fs.readdirSync(run.output), []);
});
