"use strict";
const assert = require("node:assert/strict");
const fs = require("node:fs"), path = require("node:path"), vm = require("node:vm");
const { test } = require("node:test");
const { ioFixture, deferred, nextTurn } = require("./browser_fixture.cjs");
const { surfaceFixture } = require("./viewport_fixture.cjs");

function fixture(options) {
    const io = ioFixture(undefined, options);
    const view = surfaceFixture({ window: io.window, createViewport: false });
    const element = (id) => view.document.getElementById(id);
    for (const file of ["hevc_qualification.js", "opus_probe.js"]) {
        vm.runInContext(fs.readFileSync(path.join(__dirname, "..", file), "utf8"), view.environment);
    }
    const probeCanvas = element("probe-canvas");
    probeCanvas.isConnected = true;
    probeCanvas.clientWidth = 320;
    probeCanvas.clientHeight = 240;
    view.loadApp();
    return { ...io, element, canvas: view.canvas,
        // Call the actual listener even when a native button would suppress a click.
        click: (id) => element(id).listeners.get("click")(),
    };
}

test("a cancelled video test retains exclusive ownership until decoder disposal succeeds", async () => {
    const f = fixture(), configured = deferred();
    let resets = 0, releases = 0, canReset = false;
    f.window.FrankenRust.createMediaAdapter = async () => ({ free() { releases++; } });
    f.window.FrankenHevcProbeSample = { parameters() { return {}; } };
    f.window.FrankenHevc = { WebCodecsHevcPlayer: class {
        constructor() { this.ctx = {}; }
        configure() { return configured.promise; }
        reset() { resets++; return canReset; }
    } };
    f.click("btn-probe"); await nextTurn();
    assert.equal(f.element("btn-connect").disabled, true);
    await f.click("btn-connect"); f.click("btn-audio-probe");
    assert.equal(f.requests.length, 0);
    assert.equal(f.element("audio-probe-status").textContent, "");
    f.click("btn-cancel-probe");
    await f.click("btn-connect");
    configured.resolve({ supported: true }); await nextTurn();
    assert.ok(resets > 0);
    assert.equal(f.element("btn-connect").disabled, true);
    assert.equal(releases, 0);
    canReset = true;
    f.click("btn-cancel-probe");
    assert.equal(releases, 1);
    assert.equal(f.element("btn-connect").disabled, false);
    assert.equal(f.element("btn-audio-probe").disabled, false);
});

test("the original tone graph retains the page until its close is confirmed", async () => {
    const f = fixture(), resume = deferred(), closing = deferred();
    let contexts = 0, tries = 0;
    Object.assign(f.window, {
        isSecureContext: true, EncodedAudioChunk: class {}, AudioDecoder: class {},
        AudioContext: class {
            constructor() { contexts++; this.state = "running"; }
            resume() { return resume.promise; }
            async close() {
                if (++tries === 1) await closing.promise;
                else this.state = "closed";
            }
        },
    });
    f.click("btn-audio-probe");
    assert.equal(contexts, 1);
    assert.equal(f.element("btn-connect").disabled, true);
    f.click("btn-probe"); await f.click("btn-connect");
    f.click("btn-audio-probe"); // Cancel, with close still outstanding.
    f.click("btn-probe"); await f.click("btn-connect");
    closing.resolve(); await nextTurn();
    assert.equal(f.element("btn-audio-probe").textContent, "Retry audio cleanup");
    assert.equal(f.element("btn-connect").disabled, true);
    assert.equal(f.requests.length, 0);
    f.click("btn-audio-probe"); await nextTurn();
    resume.resolve(); await nextTurn();
    assert.equal(f.element("btn-connect").disabled, false);
    assert.equal(f.element("btn-probe").disabled, false);
    assert.equal(contexts, 1);
});

test("both local probes wait for actual viewer cleanup across disconnect and retry", async () => {
    const f = fixture({ deferSocketClose: true });
    let probeStarts = 0, allowReset = false;
    f.window.FrankenRust.createMediaAdapter = () => { probeStarts++; return new Promise(() => {}); };
    let audioStarts = 0;
    Object.assign(f.window, { isSecureContext: true, AudioDecoder: class {}, EncodedAudioChunk: class {},
        AudioContext: class { constructor() { audioStarts++; } resume() { return new Promise(() => {}); } } });
    const connection = f.click("btn-connect");
    await nextTurn(); f.sockets[0].open(); await connection;
    function assertProbesBlocked() {
        for (const id of ["btn-probe", "btn-audio-probe"]) {
            assert.equal(f.element(id).disabled, true);
            f.click(id);
        }
        assert.equal(probeStarts, 0);
        assert.equal(audioStarts, 0);
    }
    assertProbesBlocked();
    const width = f.canvas.width;
    Object.defineProperty(f.canvas, "width", { get: () => width,
        set() { if (!allowReset) throw Error("bitmap still retained"); } });
    f.click("btn-disconnect");
    assertProbesBlocked();
    assert.equal(f.element("btn-disconnect").textContent, "Retry viewer cleanup");
    f.click("btn-disconnect"); // A failed retry must not start a probe or reconnect.
    await f.click("btn-connect");
    assertProbesBlocked();
    allowReset = true;
    f.click("btn-disconnect");
    assertProbesBlocked(); // Native WebSocket is still CLOSING.
    f.sockets[0].peerClose();
    assert.equal(f.element("btn-connect").disabled, false);
    assert.equal(f.element("btn-disconnect").disabled, true);
    assert.equal(f.element("btn-probe").disabled, false);
    assert.equal(f.element("btn-audio-probe").disabled, false);
    assert.equal(f.requests.length, 1);
    assert.equal(f.cores[0].freed, 1);
});
