"use strict";

// Actual generated Rust/WASM and production audio boundary. Host records are
// independent fixtures; native audio handles are simulated, not device proof.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const { pathToFileURL } = require("node:url");
const { before, test } = require("node:test");
const display = require("./display_fixture.cjs");
const { nextTurn } = require("./browser_fixture.cjs");
let bindings;
before(async () => {
    const directory = process.env.FR_WEB_WASM_PACKAGE;
    assert.ok(directory, "Build the actual package and set FR_WEB_WASM_PACKAGE");
    bindings = await import(pathToFileURL(path.resolve(directory, "fr_web.js")).href);
    await bindings.default({ module_or_path: fs.readFileSync(path.join(directory, "fr_web_bg.wasm")) });
});

const scalar = (value, size) => {
    const bytes = Buffer.alloc(size);
    if (size === 16) bytes.writeBigUInt64BE(BigInt(value), 8);
    else if (size === 8) bytes.writeBigUInt64BE(BigInt(value));
    else bytes.writeUIntBE(value, 0, size);
    return bytes;
};
const u32 = (value) => scalar(value, 4), u64 = (value) => scalar(value, 8);
function record(kind, binding, payload) {
    const header = Buffer.alloc(24);
    header.write("FRD0");
    header.writeUInt16BE(kind, 6);
    header.writeUInt32BE(payload.length, 12);
    header.writeUInt32BE(binding, 16);
    return Buffer.concat([header, payload]);
}
const kind = (bytes) => Buffer.from(bytes).readUInt16BE(6);
const ids = Buffer.concat([11, 12, 13].map((id) => scalar(id, 16)));
const AUDIO_BINDING = 23, CHARGE = 72544, CAPACITY = CHARGE * 4;
const bootstrap = JSON.stringify({
    nonce_hex: "a5".repeat(32), expires_in_ms: 15000,
    transport_profile: "wss_degraded_tcp_hol_dedicated", profile_id: 3,
    profile_version: 0, role: "observer", desktop_available: true,
});
const plainHello = Buffer.from((`
    46524430 0000 0001 00000000 00000104 00000000 00000000
    00000001 0000 03 0000 00
    00010000 00100000 000aa555 00002000 0000000001000000
    04 0000000000200000 00000007
    00000012 62726f777365722d637572736f722d777373 0001 00
    00000016 62726f777365722d6c6f63616c2d617070726f76616c 0001 00
    00000014 62726f777365722d7265636f766572792d777373 0001 00
    00000011 62726f777365722d766964656f2d777373 0001 01
    00000011 636c6f636b2d636f7272656c6174696f6e 0001 01
    00000011 646973706c61792d73656c656374696f6e 0001 00
    00000014 686576632d6465636f6465722d73746172747570 0001 01
    01
` + "a5".repeat(32)).replace(/\s/g, ""), "hex");
function offer(audio = true) {
    let payload = Buffer.concat([plainHello.subarray(24, -33), Buffer.from([0])]);
    if (audio) {
        const name = Buffer.from("browser-audio-wss");
        const entry = Buffer.concat([u32(name.length), name, Buffer.from([0, 1, 0])]);
        payload = Buffer.concat([payload.subarray(0, 47), entry, payload.subarray(47)]);
        payload.writeUInt32BE(8, 43);
    }
    return record(2, 0, payload);
}
const grantPayload = Buffer.concat([
    u32(7), ids, u32(AUDIO_BINDING), Buffer.from([7, 1]), Buffer.alloc(32, 42),
    u64(500000), u64(CAPACITY), u32(4), u64(8),
]);
const configuration = record(0x60, AUDIO_BINDING, Buffer.concat([
    Buffer.from([0, 2]), scalar(20, 2), scalar(20, 2), scalar(0, 2),
    u32(48000), u32(1275), u32(960), u64(1),
]));
function packet(sequence = 1, capture = 20000) {
    const opus = Buffer.from([0xf8, 0xff, 0xfe]);
    const canonical = record(0x62, AUDIO_BINDING, Buffer.concat([
        Buffer.from([0, 0]), scalar(960, 2), u32(opus.length),
        u64(1), u64(sequence), u64((sequence - 1) * 960), opus,
    ]));
    return record(0x62, AUDIO_BINDING, Buffer.concat([u64(capture), u64(capture + 140000), canonical]));
}
function fails(code, action) { assert.throws(action, (error) => error === code); }
function owner() {
    const adapter = new bindings.BrowserAdapter();
    const attempt = adapter.begin("observer", 1);
    adapter.requestAudio(attempt, true, 1.1);
    return { adapter, attempt };
}
function opened({ hostAudio = true, observationUntil = 3005000 } = {}) {
    const f = owner(), { adapter, attempt } = f;
    adapter.acceptBootstrap(attempt, bootstrap, 2);
    const hello = Buffer.from(adapter.clientHello(attempt, 3));
    const audioOffer = offer();
    assert.deepEqual(hello, record(1, 0, Buffer.concat([
        audioOffer.subarray(24, -1), Buffer.from([1]), Buffer.alloc(32, 0xa5),
    ])));
    adapter.receiveControl(attempt, offer(hostAudio), 4);
    const selected = Buffer.from(adapter.takeControl(attempt, 4.1));
    assert.equal(kind(selected), 3);
    adapter.controlQueued(attempt, 4.2);
    adapter.receiveControl(attempt, record(0x11, 0, Buffer.concat([
        ids, u32(7), Buffer.from([0, 0, 0, 0, 0, 0, 1, 0]),
        selected.subarray(24), u64(observationUntil),
    ])), 5);
    assert.equal(kind(adapter.takeControl(attempt, 5.1)), 0x1c);
    adapter.controlQueued(attempt, 5.2);
    const probe = Buffer.from(adapter.takeControl(attempt, 5.3));
    adapter.controlQueued(attempt, 5.4);
    adapter.receiveControl(attempt, display.clockReply(probe, 5400), 5.5);
    adapter.receiveControl(attempt, display.catalog([display.FIRST]), 5.6);
    assert.deepEqual(Buffer.from(adapter.takeControl(attempt, 5.7)), display.selection());
    adapter.controlQueued(attempt, 5.8);
    adapter.receiveControl(attempt, record(0x1b, 7, Buffer.concat([
        u32(19), ids, scalar(21, 16), Buffer.alloc(32), Buffer.from([3, 1]),
    ])), 6);
    assert.equal(kind(adapter.takeControl(attempt, 6.1)), 0x1c);
    adapter.controlQueued(attempt, 6.2);
    return f;
}
function attached(options) {
    const f = opened(options), { adapter, attempt } = f;
    adapter.receiveControl(attempt, record(0x18, 7, grantPayload), 7);
    assert.deepEqual(Buffer.from(adapter.takeAudioAttach(attempt, 7.1)), record(0x19, AUDIO_BINDING, grantPayload));
    assert.equal(adapter.takeAudioAttach(attempt, 7.2), undefined);
    adapter.receiveAudio(attempt, record(0x1a, AUDIO_BINDING, grantPayload), 8);
    adapter.receiveAudio(attempt, configuration, 9);
    return f;
}
function configured(options) {
    const f = attached(options), { adapter, attempt } = f;
    assert.deepEqual(JSON.parse(adapter.takeAudioConfiguration(attempt, 10)), {
        generation: "1", channels: 2, sampleRate: 48000, frameDurationMs: 20, jitterTargetMs: 20,
    });
    adapter.audioConfigured(attempt, "1", true, 10.1);
    const acknowledgement = adapter.takeAudioControl(attempt, 10.2);
    assert.equal(kind(acknowledgement), 0x61);
    adapter.audioControlQueued(attempt, 10.3);
    return f;
}
function snapshot(f, now = 22) { return JSON.parse(f.adapter.audioSnapshot(f.attempt, now)); }
function dispose(f, now = 250) {
    const current = JSON.parse(f.adapter.snapshot()).attempt;
    if (current !== null) f.adapter.disconnect(current);
    f.adapter.audioDisposed(f.attempt, now);
    f.adapter.free();
}
function received(f, sequence = 1, now = 21, capture = 20000) {
    f.adapter.receiveAudio(f.attempt, packet(sequence, capture), now);
    return JSON.parse(f.adapter.takeAudioPacket(f.attempt, now + 0.1));
}

test("actual WASM exposes ABI9 audio operations and tolerates polling before host negotiation", () => {
    assert.equal(bindings.browserAbiVersion(), 10);
    assert.equal(bindings.maxAudioRecordBytes(), 2048);
    const f = owner();
    try {
        assert.equal(f.adapter.takeAudioAttach(f.attempt, 1.2), undefined);
        assert.equal(f.adapter.takeAudioConfiguration(f.attempt, 1.3), undefined);
        assert.equal(f.adapter.takeAudioControl(f.attempt, 1.4), undefined);
        assert.equal(f.adapter.takeAudioPacket(f.attempt, 1.5), undefined);
        assert.equal(snapshot(f, 1.6).refusal_code, null);
    } finally { dispose(f); }
});
test("actual WASM absent host audio closes only optional playback", () => {
    const f = opened({ hostAudio: false });
    try {
        assert.equal(snapshot(f).refusal_code, "browser_audio_not_offered");
        assert.equal(JSON.parse(f.adapter.snapshot()).attempt, f.attempt);
        assert.equal(f.adapter.takeAudioAttach(f.attempt, 22), undefined);
    } finally { dispose(f); }
});
test("actual WASM requires transport acceptance of configured output before packets", () => {
    const f = attached();
    try {
        f.adapter.takeAudioConfiguration(f.attempt, 10);
        f.adapter.audioConfigured(f.attempt, "1", true, 10.1);
        assert.equal(kind(f.adapter.takeAudioControl(f.attempt, 10.2)), 0x61);
        fails("browser_audio_state_invalid", () => f.adapter.receiveAudio(f.attempt, packet(), 21));
        assert.equal(JSON.parse(f.adapter.snapshot()).attempt, f.attempt);
    } finally { dispose(f); }
});
test("actual WASM authorizes immediate decode and complete scheduled output; credit waits for release", () => {
    const f = configured();
    try {
        const p = received(f);
        assert.equal(p.generation, "1");
        assert.equal(p.timestampUs, p.callback);
        assert.equal(p.timestampSamples, "0");
        assert.equal(p.frames, 960);
        assert.deepEqual(p.payload, [0xf8, 0xff, 0xfe]);
        assert.equal(f.adapter.audioCanPlay(f.attempt, p.callback, 22, 0), true);
        assert.equal(f.adapter.audioCanPlay(f.attempt, p.callback, 22, 25), true);
        assert.equal(f.adapter.audioCanPlay(f.attempt, p.callback, 22, 101), false);
        assert.equal(f.adapter.takeAudioControl(f.attempt, 22), undefined);
        assert.equal(snapshot(f).inflight_packets, 1);
        assert.equal(snapshot(f).inflight_bytes, CHARGE);
        assert.equal(f.adapter.audioCanPlay(f.attempt, p.callback, 200, 20), false);
        f.adapter.audioReleased(f.attempt, p.callback, 200.1);
        const credit = Buffer.from(f.adapter.takeAudioControl(f.attempt, 200.2));
        assert.equal(kind(credit), 0x81);
        assert.equal(credit.readUInt32BE(72), AUDIO_BINDING);
        assert.equal(credit[76], 2, "ReceiverPressure's AudioDown role");
        assert.equal(credit.readBigUInt64BE(86), BigInt(CHARGE));
        assert.equal(credit.readBigUInt64BE(94), 1n);
        f.adapter.audioControlQueued(f.attempt, 200.3);
        assert.equal(snapshot(f, 201).inflight_packets, 0);
    } finally { dispose(f); }
});
test("actual WASM preserves the original owner when a foreign callback supplies a future time", () => {
    const f = configured();
    try {
        const p = received(f);
        assert.equal(f.adapter.audioCanPlay(f.attempt, p.callback + 1, 999999, 20), false);
        assert.equal(f.adapter.audioCanPlay(f.attempt, p.callback, 22, 20), true);
        assert.equal(JSON.parse(f.adapter.snapshot()).attempt, f.attempt);
    } finally { dispose(f); }
});
test("actual WASM refuses a fifth retained packet without retiring desktop observation", () => {
    const f = configured();
    try {
        for (let index = 1; index <= 4; index++) received(f, index, 20 + index, 19000 + index * 1000);
        fails("browser_audio_capacity", () => f.adapter.receiveAudio(f.attempt, packet(5, 24000), 26));
        assert.equal(snapshot(f, 27).inflight_packets, 4);
        assert.equal(JSON.parse(f.adapter.snapshot()).attempt, f.attempt);
        f.adapter.disconnect(f.attempt);
        fails("browser_audio_cleanup_incomplete", () => f.adapter.begin("observer", 28));
        f.adapter.audioDisposed(f.attempt, 29);
        const replacement = f.adapter.begin("observer", 30);
        assert.notEqual(replacement, f.attempt);
        fails("browser_audio_owner_retired", () => f.adapter.audioDisposed(f.attempt, 31));
        f.adapter.disconnect(replacement);
        f.adapter.free();
    } catch (error) { dispose(f); throw error; }
});
test("actual WASM returns expired receive credit without exposing native decode work", () => {
    const f = configured();
    try {
        f.adapter.receiveAudio(f.attempt, packet(), 200);
        assert.equal(f.adapter.takeAudioPacket(f.attempt, 201), undefined);
        const pressure = Buffer.from(f.adapter.takeAudioControl(f.attempt, 202));
        assert.equal(pressure.readBigUInt64BE(86), BigInt(CHARGE));
        assert.equal(pressure.readBigUInt64BE(94), 1n);
        f.adapter.audioControlQueued(f.attempt, 203);
        assert.equal(snapshot(f, 204).inflight_packets, 0);
    } finally { dispose(f); }
});
test("actual WASM audio packet cannot schedule beyond the original observation", () => {
    const f = configured({ observationUntil: 70000 });
    try {
        const p = received(f);
        assert.equal(f.adapter.audioCanPlay(f.attempt, p.callback, 22, 20), true);
        assert.equal(f.adapter.audioCanPlay(f.attempt, p.callback, 22, 60), false);
    } finally { dispose(f); }
});

test("production playback with actual WASM keeps credit until native source completion", async () => {
    const f = attached(), { adapter, attempt } = f;
    let now = 10, ended = 0;
    const decoders = [], sources = [], errors = [];
    const window = {
        isSecureContext: true, performance: { now: () => now },
        setTimeout, clearTimeout,
        AudioDecoder: class {
            static isConfigSupported() { return Promise.resolve({ supported: true }); }
            constructor(callbacks) { this.callbacks = callbacks; this.state = "unconfigured"; this.decodeQueueSize = 0; this.chunks = []; decoders.push(this); }
            configure() { this.state = "configured"; }
            decode(chunk) { this.chunks.push(chunk); }
            close() { this.state = "closed"; }
        },
        EncodedAudioChunk: class { constructor(fields) { Object.assign(this, fields); } },
        AudioContext: class {
            constructor() { this.state = "running"; this.currentTime = 1; }
            resume() { return Promise.resolve(); }
            createGain() { return { gain: { value: 1 }, connect() {} }; }
            createBuffer(_channels, frames) { return { getChannelData: () => new Float32Array(frames) }; }
            createBufferSource() {
                const source = { connect() {}, disconnect() {}, stop() {},
                    start(at) { this.at = at; } };
                sources.push(source); return source;
            }
            close() { this.state = "closed"; return Promise.resolve(); }
        },
    };
    vm.runInNewContext(fs.readFileSync(path.join(__dirname, "../audio_playback.js"), "utf8"), { window, Uint8Array });
    const player = new window.FrankenAudio.Playback({ onError: (reason) => errors.push(reason) });
    player.start();
    player.bind({
        configured: (generation, accepted) => adapter.audioConfigured(attempt, generation, accepted, now),
        canPlay: (callback, horizon) => adapter.audioCanPlay(attempt, callback, now, horizon),
        released: (callback) => { ended++; adapter.audioReleased(attempt, callback, now); },
        disposed: () => adapter.audioDisposed(attempt, now),
    });
    try {
        await nextTurn();
        player.configure(JSON.parse(adapter.takeAudioConfiguration(attempt, now)));
        await nextTurn();
        assert.equal(kind(adapter.takeAudioControl(attempt, now)), 0x61);
        adapter.audioControlQueued(attempt, now);
        now = 21;
        const p = received(f, 1, now);
        now = 21.2;
        assert.equal(player.submit(p), true);
        assert.equal(decoders[0].chunks.length, 1);
        let closes = 0;
        decoders[0].callbacks.output({
            timestamp: p.timestampUs, sampleRate: 48000, numberOfChannels: 2, numberOfFrames: 960,
            copyTo(data) { data.fill(0.25); }, close() { closes++; },
        });
        assert.equal(closes, 1);
        assert.equal(sources.length, 1);
        assert.ok(sources[0].at >= 1);
        assert.equal(snapshot(f).inflight_packets, 1);
        assert.equal(ended, 0);
        now = 50;
        sources[0].onended();
        assert.equal(ended, 1);
        assert.equal(snapshot(f, now).inflight_packets, 0);
        assert.deepEqual(errors, []);
    } finally {
        adapter.disconnect(attempt);
        player.close(); await nextTurn();
        assert.equal(player.closed, true);
        adapter.free();
    }
});
