"use strict";
const assert = require("node:assert/strict");
const { test } = require("node:test");
const { ioFixture, nextTurn } = require("./browser_fixture.cjs");

// Native-boundary fixture only: canonical audio records are exercised by the
// generated-WASM tests; this observes the production socket/graph ownership.
function fixture(options = {}) {
    let core;
    const f = ioFixture(undefined, {
        deferSocketClose: options.deferSocketClose,
        createAdapter: async () => {
            if (core.freed) core = createCore();
            return { core, maxBootstrapBytes: 4096, maxControlRecordBytes: 65536,
                maxVideoRecordBytes: 65536, maxAudioRecordBytes: 2048 };
        },
    });
    const createCore = () => Object.assign(new f.AdapterStub(), {
        audioState: "waiting", audioRequested: false, audioDisposedCount: 0, attachments: 0,
        requestAudio(_token, enabled) { this.audioRequested = enabled; },
        audioSnapshot() { return JSON.stringify({
            requested: this.audioRequested, selected: this.audioRequested,
            state_label: this.audioState, cleanup_complete: this.audioDisposedCount > 0,
        }); },
        takeAudioAttach() {
            if (this.audioState !== "ready" || this.attachments) return undefined;
            this.attachments++;
            return Uint8Array.of(11, 12);
        },
        takeAudioControl() { return undefined; },
        audioControlQueued() {},
        takeAudioConfiguration() { return undefined; },
        takeAudioPacket() { return undefined; },
        receiveAudio() { if (options.audioInvalid) throw "browser_audio_record_invalid"; this.audioReceived = true; },
        stopAudio() { this.audioState = "stopped"; },
        audioDisposed() { this.audioDisposedCount++; },
        receiveControl() { return undefined; },
    });
    core = createCore();
    const players = [], states = [], terminal = [];
    let setGain;
    f.window.FrankenAudio = { Playback: class {
        constructor(callbacks) { this.callbacks = callbacks; this.closed = false; players.push(this); }
        start(level) { this.started = true; this.gain = level; return true; }
        setGain(level) { this.gain = level; return true; }
        bind(media) { this.media = media; }
        close() {
            this.retired = true;
            if (!options.deferAudioClose) this.finish();
            return this.closed;
        }
        finish() {
            if (this.closed) return;
            this.closed = true;
            this.media?.disposed();
            this.callbacks.onProgress();
        }
    } };
    const client = f.makeClient({
        onAudioState: (s, change) => { states.push(s); setGain = change; },
        onClosed: (code) => terminal.push(code),
        onRefused: (error) => terminal.push(error.code),
    });
    return { ...f, get core() { return core; }, client, players, states, terminal,
        get setGain() { return setGain; },
        async connect(enabled = true, audioGain = 1) {
            const pending = client.connect("observer", { audio: enabled, audioGain });
            if (enabled) assert.equal(players.at(-1).started, true, "context started before first await");
            await nextTurn();
            f.sockets.at(-1).open(); await pending;
        },
        attach() {
            core.audioState = "ready";
            f.sockets[0].message(Uint8Array.of(1).buffer);
            return f.sockets[1];
        },
    };
}

test("audio requires an explicit original connection choice and its role ticket", async () => {
    const f = fixture(); await f.connect(false);
    assert.equal(f.players.length, 0);
    assert.equal(f.core.audioRequested, false);
    assert.equal(f.sockets.length, 1);
    f.client.disconnect();
    const g = fixture(); await g.connect();
    assert.equal(g.core.audioRequested, true);
    assert.equal(g.sockets.length, 1);
    const audio = g.attach();
    assert.ok(audio.url.endsWith("/ws/audio-down"));
    assert.equal(g.core.attachments, 1);
    audio.open();
    assert.deepEqual(audio.sent, [[11, 12]]);
    audio.message(Uint8Array.of(7).buffer);
    assert.equal(g.core.audioReceived, true);
    assert.equal(g.client.closed, false);
});
test("an audio-only socket close or malformed record leaves desktop control transport live", async () => {
    for (const audioInvalid of [false, true]) {
        const f = fixture({ audioInvalid }); await f.connect();
        const audio = f.attach(); audio.open();
        if (audioInvalid) audio.message(Uint8Array.of(9).buffer);
        else audio.peerClose();
        assert.equal(f.client.closed, false);
        assert.equal(f.sockets[0].readyState, 1);
        assert.equal(f.core.audioState, "stopped");
        assert.equal(f.players[0].retired, true);
        assert.deepEqual(f.terminal, []);
    }
});
test("local stop fences late native socket callbacks without attaching another audio owner", async () => {
    const f = fixture(); await f.connect();
    const audio = f.attach(), late = audio.onopen;
    f.client.stopAudio();
    late();
    f.tick(200);
    assert.deepEqual(audio.sent, []);
    assert.equal(f.core.attachments, 1);
    assert.equal(f.sockets.length, 2);
    assert.equal(f.client.closed, false);
});
test("all native sockets and the original audio graph must close before reconnect", async () => {
    const f = fixture({ deferSocketClose: true, deferAudioClose: true });
    await f.connect(); const audio = f.attach(); audio.open();
    f.client.disconnect();
    assert.equal(f.core.freed, 0);
    f.sockets[0].peerClose(); audio.peerClose();
    assert.equal(f.core.freed, 0);
    await assert.rejects(f.client.connect("observer"), (e) => e.code === "browser_audio_cleanup_incomplete");
    assert.equal(f.sockets.length, 2);
    f.players[0].finish();
    assert.equal(f.core.audioDisposedCount, 1);
    assert.equal(f.core.freed, 1);
    assert.equal(f.client.retiredAttempt, null);
});
test("hidden lifecycle immediately retires playback and cannot replay late audio", async () => {
    const f = fixture({ deferAudioClose: true }); await f.connect();
    const audio = f.attach(); audio.open();
    const oldMessage = audio.onmessage;
    f.client.lifecycle("hidden");
    assert.equal(f.players[0].retired, true);
    oldMessage({ data: Uint8Array.of(4).buffer });
    assert.equal(f.core.audioReceived, undefined);
    assert.equal(f.core.freed, 0);
    f.players[0].finish();
    assert.equal(f.core.freed, 1);
});

test("audio progress during adapter creation cannot query an unassigned attempt", async () => {
    const f = fixture();
    const begin = f.core.begin.bind(f.core);
    const snapshot = f.core.audioSnapshot.bind(f.core);
    f.core.audioSnapshot = (token, ...args) => {
        assert.notEqual(token, null, "the original Rust attempt must already exist");
        return snapshot(token, ...args);
    };
    f.core.begin = (...args) => {
        f.players[0].callbacks.onProgress();
        return begin(...args);
    };
    await f.connect();
    assert.equal(f.core.audioRequested, true);
    assert.equal(f.players[0].retired, undefined);
    assert.equal(f.client.connectionAttempt.audioStopped, false);
    f.client.disconnect();
});

test("local gain belongs to the requested playback owner through stop and reconnect", async () => {
    const f = fixture(); await f.connect(false);
    assert.equal(f.setGain, undefined);
    f.client.disconnect();
    await f.connect(true, 0);
    const original = f.setGain;
    assert.equal(f.players[0].gain, 0);
    assert.equal(original(0.4), true);
    assert.equal(f.players[0].gain, 0.4);
    f.client.stopAudio();
    assert.equal(original(1), false);
    f.client.disconnect();
    await f.connect(true, 0.5);
    assert.equal(original(0), false);
    assert.equal(f.players[1].gain, 0.5);
    assert.equal(f.setGain(0.25), true);
    assert.equal(f.players[1].gain, 0.25);
    f.client.disconnect();
});
