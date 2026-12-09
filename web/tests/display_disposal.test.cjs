"use strict";
// Production transport and renderer with explicit browser I/O and bitmap
// fixtures. These tests do not qualify real canvas, GPU or tailnet behavior.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const test = require("node:test");
const { available, deferred, nextTurn, ioFixture } = require("./browser_fixture.cjs");
const playerSource = fs.readFileSync(path.join(__dirname, "..", "hevc_probe.js"), "utf8");

function bitmap() {
    let width = 4, height = 3, pixels = new Uint8Array(width * height * 4), visibility = "";
    const result = {
        writes: [], failReset: false, failHide: false, onReset: null,
        get width() { return width; },
        set width(value) {
            result.writes.push(value);
            if (result.failReset) throw new Error("private bitmap reset failure");
            width = value;
            pixels = new Uint8Array(width * height * 4);
            if (result.onReset) result.onReset();
        },
        get height() { return height; },
        set height(value) { height = value; pixels = new Uint8Array(width * height * 4); },
        style: {
            get visibility() { return visibility; },
            set visibility(value) {
                if (result.failHide) throw new Error("private native style failure");
                visibility = value;
            },
        },
        paint(value) { pixels.fill(value); },
        values: () => Array.from(pixels),
        blank: () => pixels.every((value) => value === 0),
        getContext: () => ({ drawImage(frame) { pixels.fill(frame.value); } }),
    };
    return result;
}

function fixture(options = {}, response = available()) {
    const f = ioFixture(response, options);
    const canvas = bitmap();
    const client = new f.window.FrankenWss.FrankenWssClient({}, { canvas });
    return { ...f, canvas, client };
}
async function start(f) {
    const index = f.sockets.length;
    const pending = f.client.connect("observer");
    await nextTurn();
    f.sockets[index].open();
    await pending;
}

// The production renderer's actual output/RAF/cleanup path. Only the native
// decoder handles and the media admission boundary are simulated here; real
// Rust authority behavior is exercised separately by the generated-WASM suite.
function queuedRenderer(options = {}) {
    const f = fixture();
    const raf = [], checks = [], presentations = [], releases = [], errors = [];
    let now = 100;
    f.window.requestAnimationFrame = (callback) => { raf.push(callback); return raf.length; };
    f.window.cancelAnimationFrame = () => {};
    vm.runInNewContext(playerSource, { ...f.context, document: { hidden: false } });
    const media = {
        output(_, callback) { return JSON.stringify({ callback: String(callback), canPresent: true }); },
        canPresent(decoder, callback, at) {
            checks.push([decoder, callback, at]);
            return options.canPresent ? options.canPresent(decoder, callback, at) : true;
        },
        presented(decoder, callback, at) { presentations.push([decoder, callback, at]); },
        frameClosed(decoder, callback) { releases.push([decoder, callback]); return "{}"; },
        decoderClosed() { return "[]"; },
        retire() {}, reclaim() {},
    };
    if (options.localProbe) delete media.canPresent;
    const player = new f.window.FrankenHevc.WebCodecsHevcPlayer(f.canvas,
        { onDecoderReclaimed: (reason) => errors.push(reason) }, media, { nowMs: () => now });
    const owner = {
        id: 17n, generation: "0", retired: false, nativeClosed: false, reconciled: false,
        probing: false, closeFailed: false, closing: false, nativeBusy: 0,
        frames: new Set(), raf: false, rafHandle: null, width: 4, height: 3,
        decoder: { state: "configured", close() { this.state = "closed"; } },
    };
    player.current = owner;
    player.owners.add(owner);
    player.configured = true;
    const frame = { timestamp: 29, value: 197, closed: 0, close() { this.closed++; } };
    player._output(owner, frame);
    return { ...f, player, owner, frame, media, raf, checks, presentations, releases, errors,
        advance(at) { now = at; } };
}

test("an admitted output whose original authority expires before RAF never paints", () => {
    const f = queuedRenderer({ canPresent: (_, __, at) => at < 200 });
    f.canvas.paint(53);
    f.advance(200);
    f.raf[0]();
    assert.deepEqual(f.checks, [[17n, 29n, 200]]);
    assert.equal(f.canvas.values().every((value) => value === 53), true);
    assert.equal(f.presentations.length, 0);
    assert.equal(f.frame.closed, 1);
    assert.deepEqual(f.releases, [[17n, 29n]]);
    assert.equal(f.owner.frames.size, 0);
});

test("a current output checks authority before pixels change and reports presentation afterward", () => {
    let f;
    f = queuedRenderer({ canPresent: () => {
        assert.equal(f.canvas.values().every((value) => value === 61), true);
        assert.equal(f.presentations.length, 0);
        f.advance(151);
        return true;
    } });
    f.canvas.paint(61);
    f.advance(150);
    f.raf[0]();
    assert.deepEqual(f.checks, [[17n, 29n, 150]]);
    assert.equal(f.canvas.values().every((value) => value === 197), true);
    assert.deepEqual(f.presentations, [[17n, 29n, 151]]);
    assert.equal(f.frame.closed, 1);
    assert.equal(f.releases.length, 1);
});

test("a failed authority check cannot draw or abandon the original native frame", () => {
    for (const reason of ["browser_observation_expired", "browser_recovery_expired"]) {
        const f = queuedRenderer({ canPresent: () => { throw reason; } });
        f.canvas.paint(43);
        f.raf[0]();
        assert.equal(f.canvas.values().every((value) => value === 43), true);
        assert.equal(f.presentations.length, 0);
        assert.equal(f.frame.closed, 1);
        assert.equal(f.releases.length, 1);
        assert.equal(f.owner.retired, true);
        assert.deepEqual(f.errors, [reason]);
    }
});

test("reentrant retirement during a positive admission cannot paint its queued original frame", () => {
    let f;
    f = queuedRenderer({ canPresent: () => { f.player.reset(); return true; } });
    f.canvas.paint(79);
    f.raf[0]();
    assert.equal(f.canvas.values().every((value) => value === 79), true);
    assert.equal(f.presentations.length, 0);
    assert.equal(f.frame.closed, 1);
    assert.equal(f.releases.length, 1);
});

test("visibility lost during a positive admission still suppresses drawing", () => {
    let f;
    f = queuedRenderer({ canPresent: () => { f.player.setVisible(false); return true; } });
    f.canvas.paint(83);
    f.raf[0]();
    assert.equal(f.canvas.values().every((value) => value === 83), true);
    assert.equal(f.presentations.length, 0);
    assert.equal(f.frame.closed, 1);
    assert.equal(f.releases.length, 1);
});

test("only a positive boolean presentation admission permits drawing", () => {
    for (const value of [undefined, null, 1, "true", {}, Promise.resolve(true)]) {
        const f = queuedRenderer({ canPresent: () => value });
        f.raf[0]();
        assert.equal(f.canvas.blank(), true);
        assert.equal(f.presentations.length, 0);
        assert.equal(f.frame.closed, 1);
        assert.equal(f.releases.length, 1);
    }
});

test("the local public-sample probe remains independent of remote observation authority", () => {
    const f = queuedRenderer({ localProbe: true });
    f.raf[0]();
    assert.equal(f.canvas.values().every((value) => value === 197), true);
    assert.equal(f.checks.length, 0);
    assert.equal(f.presentations.length, 1);
    assert.equal(f.frame.closed, 1);
});

test("terminal authority clears the original bitmap before native disposal while preserving geometry", async () => {
    const f = fixture({ deferSocketClose: true });
    await start(f);
    const attempt = f.client.connectionAttempt;
    const core = f.cores[0], socket = f.sockets[0];
    let visible = true, closed = false;
    attempt.player = {
        setVisible(value) { visible = value; },
        reset() { assert.equal(f.canvas.blank(), true); return closed; },
    };
    core.desktopSnapshot = () => JSON.stringify({
        retainedDecoders: closed ? 0 : 1, inflightFrames: 0, quarantined: false,
    });
    f.canvas.paint(211);
    f.canvas.onReset = () => {
        assert.equal(f.client.closed, true);
        assert.equal(core.phase, "closed", "Rust authority is fenced before bitmap disposal");
        assert.equal(visible, false, "old queued presentation is stopped before clearing");
        assert.equal(socket.closeCalls.length, 0);
        assert.equal(core.freed, 0);
    };
    const close = socket.close.bind(socket);
    socket.close = (...args) => { assert.equal(f.canvas.blank(), true); close(...args); };
    f.client.disconnect();
    assert.equal(f.canvas.blank(), true);
    assert.equal(f.canvas.width, 4);
    assert.equal(f.canvas.height, 3);
    assert.equal(f.canvas.writes.length, 1);
    assert.equal(core.freed, 0, "clearing pixels does not acknowledge a native decoder");
    assert.equal(f.client.retiredAttempt, attempt);
    closed = true;
    f.client._cleanupAttempt(attempt);
    assert.equal(core.freed, 1, "decoder disposal can finish while the original socket remains");
    assert.equal(f.client.retiredAttempt, attempt);
    socket.peerClose();
    assert.equal(f.client.retiredAttempt, null);
});

test("host refusal, socket loss, expiry and terminal lifecycle all dispose the delivered desktop", async () => {
    for (const reason of ["host_revoke", "peer_close", "transport_error", "deadline", "pagehide", "bfcache_restore", "hidden"]) {
        const f = fixture();
        await start(f);
        f.canvas.paint(173);
        const core = f.cores[0], socket = f.sockets[0];
        if (reason === "host_revoke") {
            core.receiveControl = () => "host_observation_revoked";
            socket.message(new ArrayBuffer(1));
        } else if (reason === "peer_close") socket.peerClose();
        else if (reason === "transport_error") socket.onerror();
        else if (reason === "deadline") {
            core.tick = () => { throw "browser_observation_expired"; };
            f.tick(301);
        } else {
            f.client.lifecycle(reason);
        }
        assert.equal(f.client.closed, true, reason);
        assert.equal(f.canvas.blank(), true, reason);
        assert.equal(core.freed, 1, reason);
        if (reason === "transport_error") {
            // An error immediately clears the desktop. Native ownership of the
            // failed socket lasts until the separate close receipt arrives.
            assert.equal(f.client.cleanupPending, true);
            assert.ok(f.client.retiredAttempt.sockets.has(socket));
            socket.peerClose();
        }
        assert.equal(f.client.retiredAttempt, null, reason);
    }
});

test("a refused bootstrap clears its original canvas even without a player", async () => {
    const f = fixture({}, available({ desktop_available: false }));
    f.canvas.paint(81);
    await assert.rejects(f.client.connect(), { code: "browser_session_unavailable" });
    assert.equal(f.canvas.blank(), true);
    assert.equal(f.cores[0].freed, 1);
    assert.equal(f.sockets.length, 0);
    assert.equal(f.client.retiredAttempt, null);
});

test("pagehide clears pixels before an unabortable package load resolves", async () => {
    const pending = deferred();
    const f = fixture({ createAdapter: () => pending.promise });
    f.canvas.paint(41);
    const connecting = f.client.connect();
    const cancelled = assert.rejects(connecting, { code: "browser_connection_cancelled" });
    await nextTurn();
    f.client.lifecycle("pagehide");
    assert.equal(f.canvas.blank(), true);
    await cancelled;
    let freed = 0;
    pending.resolve({ core: { free() { freed++; } }, maxBootstrapBytes: 4096, maxControlRecordBytes: 4096 });
    await nextTurn();
    assert.equal(freed, 1);
    assert.equal(f.requests.length, 0);
    assert.equal(f.canvas.writes.length, 1);
});

test("an unverified view alone does not erase pixels or manufacture terminal authority", async () => {
    const f = fixture();
    await start(f);
    f.canvas.paint(97);
    f.client._state(f.client.connectionAttempt);
    f.tick(201);
    assert.equal(f.client.closed, false);
    assert.equal(f.canvas.blank(), false);
    assert.equal(f.canvas.writes.length, 0);
    f.client.disconnect();
    assert.equal(f.canvas.blank(), true);
});

test("failed bitmap disposal hides the desktop and independently retains its original cleanup slot", async () => {
    const f = fixture();
    await start(f);
    const attempt = f.client.connectionAttempt, lateClose = f.sockets[0].onclose;
    f.canvas.paint(251);
    f.canvas.failReset = true;
    f.client.disconnect();
    assert.equal(f.canvas.blank(), false, "a failed native operation is never reported as disposal");
    assert.equal(f.canvas.style.visibility, "hidden");
    assert.equal(attempt.canvasCleared, false);
    assert.equal(f.cores[0].freed, 1);
    assert.equal(attempt.sockets.size, 0);
    assert.equal(f.client.retiredAttempt, attempt);
    for (let i = 0; i < 3; i++) {
        await assert.rejects(f.client.connect(), { code: "browser_canvas_cleanup_incomplete" });
    }
    assert.equal(f.requests.length, 1);
    assert.equal(f.cores.length, 1);
    assert.equal(f.sockets.length, 1);
    f.canvas.failReset = false;
    f.client.disconnect();
    assert.equal(f.canvas.blank(), true);
    assert.equal(f.canvas.style.visibility, "");
    assert.equal(f.client.retiredAttempt, null);
    await start(f);
    f.canvas.paint(67);
    const writes = f.canvas.writes.length;
    lateClose();
    f.client._cleanupAttempt(attempt);
    f.client._clearCanvas(attempt);
    assert.equal(f.canvas.values().every((value) => value === 67), true);
    assert.equal(f.canvas.writes.length, writes, "old receipts never clear the successor bitmap");
    f.client.disconnect();
});

test("a throwing hide fallback cannot skip native cleanup or forget the uncleared original bitmap", async () => {
    const f = fixture();
    await start(f);
    const attempt = f.client.connectionAttempt;
    f.canvas.paint(19);
    f.canvas.failReset = true;
    f.canvas.failHide = true;
    f.client.disconnect();
    assert.equal(f.client.retiredAttempt, attempt);
    assert.equal(attempt.canvasCleared, false);
    assert.equal(f.cores[0].freed, 1);
    assert.equal(f.sockets[0].readyState, 3);
    f.canvas.failHide = false;
    f.client.disconnect();
    assert.equal(f.canvas.style.visibility, "hidden", "unconfirmed hide is retried with the same owner");
    f.canvas.failReset = false;
    f.client.disconnect();
    assert.equal(f.canvas.blank(), true);
    assert.equal(f.canvas.style.visibility, "");
    assert.equal(f.client.retiredAttempt, null);
});

test("reentrant canvas clearing cannot admit a replacement before original retirement completes", async () => {
    const f = fixture();
    await start(f);
    f.canvas.paint(33);
    let blocked;
    f.canvas.onReset = () => {
        f.canvas.onReset = null;
        blocked = assert.rejects(f.client.connect(), { code: "browser_transport_cleanup_incomplete" });
        f.client.disconnect();
    };
    f.client.disconnect();
    await blocked;
    assert.equal(f.canvas.blank(), true);
    assert.equal(f.sockets.length, 1);
    assert.equal(f.cores.length, 1);
    assert.equal(f.client.retiredAttempt, null);
    await start(f);
    f.canvas.paint(77);
    assert.equal(f.canvas.values().every((value) => value === 77), true);
    f.client.disconnect();
});

test("late original renderer frames and animation callbacks cannot repaint or erase a successor", async () => {
    const f = fixture();
    const raf = [];
    f.window.requestAnimationFrame = (callback) => { raf.push(callback); return raf.length; };
    f.window.cancelAnimationFrame = () => {};
    vm.runInNewContext(playerSource, { ...f.context, document: { hidden: false } });
    const media = {
        output(_, callback) { return JSON.stringify({ callback: String(callback), canPresent: true }); },
        presented() {},
        frameClosed() { return "{}"; },
        decoderClosed() { return "[]"; },
        retire() {}, reclaim() {},
    };
    const player = new f.window.FrankenHevc.WebCodecsHevcPlayer(f.canvas, {}, media);
    const owner = {
        id: 1n, generation: "0", retired: false, nativeClosed: false, reconciled: false,
        probing: false, closeFailed: false, closing: false, nativeBusy: 0,
        frames: new Set(), raf: false, rafHandle: null, width: 4, height: 3,
        decoder: { state: "configured", close() { this.state = "closed"; } },
    };
    const frame = (timestamp, value) => ({
        timestamp, value, closed: 0, close() { this.closed++; },
    });
    await start(f);
    player.current = owner;
    player.owners.add(owner);
    player.configured = true;
    f.client.connectionAttempt.player = player;
    const first = frame(1, 155);
    player._output(owner, first);
    raf[0]();
    assert.equal(f.canvas.values().every((value) => value === 155), true);
    assert.equal(first.closed, 1);
    const pending = frame(2, 203);
    player._output(owner, pending);
    const lateAnimation = raf[1];
    const attempt = f.client.connectionAttempt;
    f.client.disconnect();
    assert.equal(f.canvas.blank(), true);
    assert.equal(pending.closed, 1);
    lateAnimation();
    assert.equal(f.canvas.blank(), true);
    await start(f);
    f.canvas.paint(65);
    const late = frame(3, 245);
    player._output(owner, late);
    lateAnimation();
    f.client._cleanupAttempt(attempt);
    assert.equal(late.closed, 1);
    assert.equal(f.canvas.values().every((value) => value === 65), true);
    f.client.disconnect();
});

test("retirement clears the original canvas identity rather than a later client property", async () => {
    const f = fixture();
    await start(f);
    const original = f.canvas, successor = bitmap();
    original.paint(28);
    successor.paint(29);
    f.client.canvas = successor;
    f.client.disconnect();
    assert.equal(original.blank(), true);
    assert.equal(successor.values().every((value) => value === 29), true);
    await start(f);
    f.client.disconnect();
    assert.equal(successor.blank(), true);
});

test("late native decoder configuration cannot resize or repaint a terminally cleared desktop", async () => {
    const f = fixture();
    const probe = deferred();
    let constructed = 0;
    f.window.EncodedVideoChunk = class {};
    f.window.VideoDecoder = class {
        static isConfigSupported() { return probe.promise; }
        constructor() { constructed++; }
    };
    vm.runInNewContext(playerSource, { ...f.context, document: { hidden: false } });
    // The adapter is an ownership stub here; this test exercises the actual
    // production configure promise and native handle retirement boundary.
    const media = {
        maxConfigurationBytes: () => 128,
        prepareConfiguration(metadata, hvcc) {
            return JSON.stringify({ ...JSON.parse(metadata), decoder: "1", hvcc: Array.from(hvcc) });
        },
        retire() {}, reclaim() {}, decoderClosed: () => "[]",
    };
    const player = new f.window.FrankenHevc.WebCodecsHevcPlayer(f.canvas, {}, media);
    await start(f);
    const attempt = f.client.connectionAttempt;
    attempt.player = player;
    attempt.configuring = true;
    const configuring = player.configure({
        generation: 0, codec: "hvc1.1.6.L60.90", hvcc: new Uint8Array(23),
        codedWidth: 320, codedHeight: 240, cropWidth: 320, cropHeight: 240,
        fps: 30, primaries: 1, transfer: 1, matrix: 1, fullRange: false, decodedPictures: 4,
    });
    f.canvas.paint(187);
    f.client.disconnect();
    assert.equal(f.canvas.blank(), true);
    assert.equal(f.canvas.writes.length, 1);
    assert.equal(f.cores[0].freed, 0);
    probe.resolve({ supported: true });
    const result = await configuring;
    assert.equal(result.cancelled, true);
    assert.equal(constructed, 0);
    assert.equal(f.canvas.blank(), true);
    assert.equal(f.canvas.width, 4);
    assert.equal(f.canvas.height, 3);
    assert.equal(f.canvas.writes.length, 1, "obsolete configure cannot change the cleared backing dimensions");
    attempt.configuring = false;
    f.client._cleanupAttempt(attempt);
    assert.equal(f.cores[0].freed, 1);
    assert.equal(f.client.retiredAttempt, null);
});

test("visibility restoration failure retains the same cleared canvas until a confirmed retry", async () => {
    const f = fixture();
    await start(f);
    const attempt = f.client.connectionAttempt;
    f.canvas.paint(17);
    f.canvas.failReset = true;
    f.client.disconnect();
    assert.equal(f.canvas.style.visibility, "hidden");
    f.canvas.failReset = false;
    f.canvas.failHide = true;
    f.client.disconnect();
    assert.equal(f.canvas.blank(), true);
    assert.equal(f.client.retiredAttempt, attempt);
    assert.equal(attempt.canvasCleared, false);
    assert.equal(f.cores[0].freed, 1);
    f.canvas.failHide = false;
    f.client.disconnect();
    assert.equal(f.canvas.style.visibility, "");
    assert.equal(f.client.retiredAttempt, null);
});
