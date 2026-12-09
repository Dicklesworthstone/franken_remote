"use strict";
const assert = require("node:assert/strict");
const test = require("node:test");
const { available, nextTurn, uiFixture } = require("./browser_fixture.cjs");

// Script decisions at the WASM boundary to exercise browser I/O independently.
// The release package below also exercises the same UI using the compiled owner.
function recordingPolicy() {
    return {
        serialValue: 0, count: 0, next: "waiting", freed: 0,
        losses: [], polls: [], views: [],
        serial() { return this.serialValue; },
        retries() { return this.count; },
        viewing(serial) { this.views.push(serial); return true; },
        unverified() { return true; },
        loss(serial, cause) { this.losses.push([serial, cause]); return true; },
        poll(cleaned) {
            this.polls.push(cleaned);
            const result = this.next;
            if (result === "retry") { this.serialValue++; this.count++; this.next = "active"; }
            return result;
        },
        cancel() { this.cancelled = true; },
        free() { this.freed++; },
    };
}

function setup(policy, options = {}) {
    const f = uiFixture(index => available({ nonce_hex: (index ? "cd" : "ab").repeat(32) }), {
        ...options,
        createAdapter: async () => {
            const core = new f.AdapterStub();
            core.requestAudio = () => { core.offeredAudio = true; };
            return { core, createReconnect: () => policy, maxBootstrapBytes: 4096,
                maxControlRecordBytes: 4096, maxVideoRecordBytes: 65536 };
        },
    });
    return f;
}

async function start(f, fresh = true) {
    const connected = f.click("btn-connect");
    await nextTurn();
    const socket = f.sockets[0];
    socket.open();
    await connected;
    const core = f.cores[0];
    const snapshot = core.snapshot.bind(core);
    core.snapshot = () => JSON.stringify({ ...JSON.parse(snapshot()), state_label: "viewing", view_fresh: fresh });
    f.tick(110);
    return socket;
}

function closeSocket(socket, code) {
    socket.readyState = 3;
    socket.onclose({ code, isTrusted: true });
}

test("fresh observer waits for the old media socket then bootstraps with original size and audio off", async () => {
    const policy = recordingPolicy(), f = setup(policy, { deferSocketClose: true });
    f.element("video-size").value = "720p";
    f.element("enable-host-audio").checked = true;
    const control = await start(f);
    f.cores[0].needsVideo = () => true;
    f.tick(120);
    const video = f.sockets[1];
    assert.ok(video.url.endsWith("/ws/video"));
    closeSocket(control, 1006);
    assert.deepEqual(policy.losses, [[0, "abnormal_close"]]);
    assert.equal(f.element("btn-disconnect").textContent, "Cancel reconnect");
    f.tick(1500);
    assert.equal(policy.polls.at(-1), false);
    assert.equal(f.requests.length, 1);
    f.element("video-size").value = "native"; // DOM mutation cannot change the captured ceiling.
    closeSocket(video, 1000);
    policy.next = "retry";
    f.tick(1600);
    await nextTurn();
    const replacement = f.cores[1];
    assert.equal(f.cores[0].freed, 1);
    assert.equal(f.requests.length, 2);
    assert.notEqual(f.requests[0].options.signal, f.requests[1].options.signal);
    assert.equal(f.requests[0].options.signal.aborted, true);
    const accepted = core => JSON.parse(core.calls.find(call => call[0] === "acceptBootstrap")[2]);
    assert.notEqual(accepted(f.cores[0]).nonce_hex, accepted(replacement).nonce_hex);
    assert.deepEqual(replacement.calls.find(call => call[0] === "requestPicture").slice(2, 4), [1280, 720]);
    assert.equal(f.cores[0].offeredAudio, true);
    assert.equal(replacement.offeredAudio, undefined);
    assert.ok(replacement.calls.some(call => call[0] === "begin" && call[1] === "observer"));
    f.sockets[2].open();
    f.click("btn-disconnect");
    closeSocket(f.sockets[2], 1000);
    assert.equal(policy.freed, 1);
});

test("cancel and page lifecycle discard the whole pending retry even if an old timer fires", async () => {
    for (const stop of ["disconnect", "hidden", "pagehide", "bfcache"]) {
        const policy = recordingPolicy(), f = setup(policy);
        closeSocket(await start(f), 1006);
        const late = [...f.timers.values()];
        if (stop === "disconnect") f.click("btn-disconnect");
        if (stop === "hidden") { f.document.hidden = true; f.documentEvent("visibilitychange"); }
        if (stop === "pagehide") f.event("pagehide");
        if (stop === "bfcache") f.event("pageshow", { persisted: true });
        policy.next = "retry";
        late.forEach(callback => callback());
        f.tick(5000);
        await nextTurn();
        assert.equal(policy.cancelled, true, stop);
        assert.equal(policy.freed, 1, stop);
        assert.equal(f.requests.length, 1, stop);
    }
});

test("offline waiting spends no retry and the original deadline still ends the episode", async () => {
    for (const restoreNetwork of [true, false]) {
        const policy = recordingPolicy(), f = setup(policy);
        const socket = await start(f);
        f.window.navigator = { onLine: false };
        closeSocket(socket, 1006);
        f.tick(4000);
        assert.equal(policy.polls.at(-1), false);
        assert.equal(f.requests.length, 1);
        if (restoreNetwork) {
            f.window.navigator.onLine = true;
            policy.next = "retry";
            f.tick(4100);
            assert.equal(policy.polls.at(-1), true);
            await nextTurn();
            assert.equal(f.requests.length, 2);
            f.click("btn-disconnect");
        } else {
            policy.next = "expired";
            f.tick(60110);
            assert.equal(f.requests.length, 1);
            assert.equal(f.element("connection-state").textContent, "Reconnect timed out");
        }
    }
});

test("unverified views, normal closure and denied consent cannot start a recovery episode", async () => {
    for (const [fresh, cause] of [[false, 1006], [true, 1000], [true, "host_local_approval_denied"]]) {
        const policy = recordingPolicy(), f = setup(policy);
        const socket = await start(f, fresh);
        if (typeof cause === "number") closeSocket(socket, cause);
        else {
            f.cores[0].receiveControl = () => { throw cause; };
            socket.message(Uint8Array.of(1).buffer);
        }
        f.tick(10000);
        assert.deepEqual(policy.losses, []);
        assert.equal(f.requests.length, 1);
        assert.equal(f.element("btn-connect").disabled, false);
    }
});

test("a rejected view sample ends the attempt before its deferred timer can project success", async () => {
    const policy = recordingPolicy(), f = setup(policy);
    const control = await start(f);
    policy.viewing = () => false;
    policy.next = "invalid_clock";
    f.cores[0].receiveControl = () => undefined;
    control.message(Uint8Array.of(1).buffer);
    assert.equal(control.readyState, 3);
    assert.equal(f.element("connection-state").textContent, "Reconnect stopped after a clock change");
    assert.equal(f.element("freshness-badge").textContent, "View: Unverified");
    assert.equal(policy.freed, 1);
});

test("episode expiry cancels an in-flight fresh attempt and its late result", async () => {
    const policy = recordingPolicy(), f = setup(policy);
    closeSocket(await start(f), 1006);
    policy.next = "retry";
    f.tick(500);
    await nextTurn();
    assert.equal(f.requests.length, 2);
    const lateSocket = f.sockets[1];
    policy.next = "expired";
    f.tick(60200);
    assert.equal(f.requests[1].options.signal.aborted, true);
    assert.equal(lateSocket.readyState, 3);
    await nextTurn();
    assert.equal(f.element("connection-state").textContent, "Reconnect timed out");
    assert.equal(f.element("btn-connect").disabled, false);
    assert.equal(policy.freed, 1);
});

// Run with the real release module in scripts/build-web.cjs. The sockets,
// device APIs and observed desktop in this test remain explicit I/O fixtures.
if (process.env.FR_WEB_WASM_PACKAGE) {
    test("compiled Rust authorizes each fresh attempt through the production UI and caps repeated host occupancy", async () => {
        const fs = require("node:fs/promises"), path = require("node:path");
        const { pathToFileURL } = require("node:url");
        const dir = process.env.FR_WEB_WASM_PACKAGE;
        const wasm = await import(pathToFileURL(path.resolve(dir, "fr_web.js")).href);
        await wasm.default({ module_or_path: await fs.readFile(path.join(dir, "fr_web_bg.wasm")) });
        let calls = 0;
        const f = setup(new wasm.BrowserReconnect(), { acceptBootstrap() {
            if (++calls > 1) throw "browser_session_busy";
        } });
        closeSocket(await start(f), 1006);
        for (const [index, due] of [360, 860, 1860, 3860, 5860].entries()) {
            f.tick(due - 1);
            await nextTurn();
            assert.equal(f.requests.length, index + 1);
            f.tick(due);
            await nextTurn();
            assert.equal(f.requests.length, index + 2);
        }
        assert.equal(f.element("btn-connect").disabled, false);
        assert.equal(f.element("connection-state").textContent, "Reconnect attempts exhausted");
        assert.equal(f.sockets.length, 1, "busy never creates a WebSocket or reuses the old session");
        f.tick(60500);
        assert.equal(f.requests.length, 6);
    });
}
