#!/usr/bin/env node
"use strict";

// One release/source-install path for Linux and macOS browser hosting. The existing
// browser recipe must build and test the exact WASM/glue pair before frd embeds
// it. Build tools stay in the build cache; no global CLI is replaced.
const fs = require("node:fs");
const path = require("node:path");
const { spawnSync } = require("node:child_process");

const root = path.resolve(__dirname, "..");

function run(command, args, env = process.env) {
    const result = spawnSync(command, args, { cwd: root, env, stdio: "inherit" });
    if (result.error || result.status !== 0) {
        throw new Error(`${command} failed; the browser host was not built`);
    }
}

function matchesGenerator(command, version) {
    const result = spawnSync(command, ["--version"], {
        cwd: root, env: process.env, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"],
    });
    return !result.error && result.status === 0
        && result.stdout.trim() === `wasm-bindgen ${version}`;
}

function generatorEnvironment(target, installTools) {
    const lock = fs.readFileSync(path.join(root, "Cargo.lock"), "utf8");
    const versions = [...lock.matchAll(/\[\[package\]\]\r?\nname = "wasm-bindgen"\r?\nversion = "(\d+\.\d+\.\d+)"/g)];
    if (versions.length !== 1) throw new Error("Cargo.lock must pin exactly one wasm-bindgen version");
    const version = versions[0][1];
    if (matchesGenerator("wasm-bindgen", version)) return process.env;

    const toolRoot = path.join(target, "browser-tools", `wasm-bindgen-${version}`);
    const bin = path.join(toolRoot, "bin");
    const generator = path.join(bin, "wasm-bindgen");
    if (!matchesGenerator(generator, version)) {
        if (!installTools) {
            throw new Error(`wasm-bindgen ${version} is required; install that exact CLI or pass --install-tools to build it in the cache`);
        }
        run("cargo", [
            "install", "--locked", "--version", `=${version}`, "--bin", "wasm-bindgen",
            "--root", toolRoot, "wasm-bindgen-cli",
        ], { ...process.env, CARGO_TARGET_DIR: path.join(target, "browser-tools-build") });
        if (!matchesGenerator(generator, version)) {
            throw new Error("The cached wasm-bindgen CLI does not match Cargo.lock");
        }
    }
    return { ...process.env, PATH: `${bin}${path.delimiter}${process.env.PATH || ""}` };
}

function main() {
    const args = process.argv.slice(2);
    if (args.length === 1 && args[0] === "--help") {
        console.log("Usage: node scripts/build-browser-host.cjs [--install-tools] NEW_OUTPUT_DIRECTORY");
        console.log("Builds and tests the browser package, then embeds it in the native Linux or macOS frd release binary.");
        console.log("--install-tools permits installing the exact wasm-bindgen CLI into CARGO_TARGET_DIR only.");
        return;
    }
    const installTools = args[0] === "--install-tools";
    if (installTools) args.shift();
    if (args.length !== 1 || args[0].startsWith("--")) {
        throw new Error("Expected [--install-tools] and one new browser-package output directory");
    }
    if (process.platform !== "linux" && process.platform !== "darwin") {
        throw new Error("Browser hosting requires a native Linux or macOS build");
    }
    const hostFeatures = process.platform === "darwin" ? ["--features", "macos-host"] : [];
    const output = path.resolve(args[0]);
    if (fs.existsSync(output)) {
        throw new Error("Choose a new output directory; existing browser packages are never overwritten");
    }
    const target = path.resolve(root, process.env.CARGO_TARGET_DIR || "target");
    const env = generatorEnvironment(target, installTools);
    run(process.execPath, [path.join(root, "scripts", "build-web.cjs"), output], env);
    // The browser build recipe includes generated-WASM tests. A failed build,
    // generator or test cannot publish a new host, even if partial assets exist.
    run("cargo", [
        "build", "--release", "--locked", "-p", "frd", "--bin", "frd",
        ...hostFeatures, "--target-dir", target,
    ], { ...env, FR_WEB_ASSET_DIR: output });
    console.log(`Browser-enabled host: ${path.join(target, "release", "frd")}`);
}

try { main(); }
catch (error) {
    console.error(error.message);
    process.exitCode = 1;
}
