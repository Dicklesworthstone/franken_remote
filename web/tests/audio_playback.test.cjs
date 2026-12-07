"use strict";
const assert = require("node:assert/strict");
const fs = require("node:fs"), path = require("node:path"), vm = require("node:vm");
const { test } = require("node:test");
const { deferred, nextTurn } = require("./browser_fixture.cjs");
const script = fs.readFileSync(path.join(__dirname, "..", "audio_playback.js"), "utf8");

function fixture(options = {}) {
    const errors = [], contexts = [], decoders = [], sources = [], released = [], checks = [], configured = [];
    let now = 100, timer, disposed = 0, closeCalls = 0;
    const window = {
        isSecureContext: true, performance: { now: () => now },
        setTimeout(callback) { timer = callback; return 1; }, clearTimeout() { timer = null; },
        EncodedAudioChunk: class { constructor(fields) { Object.assign(this, fields); } },
        AudioDecoder: class {
            static isConfigSupported() { return options.support || Promise.resolve({ supported: true }); }
            constructor(callbacks) { this.callbacks = callbacks; this.state = "unconfigured"; this.decodeQueueSize = 0; this.chunks = []; decoders.push(this); }
            configure(config) { this.config = config; this.state = "configured"; }
            decode(chunk) { this.chunks.push(chunk); }
            close() { options.decoderClose?.(); this.state = "closed"; }
        },
        AudioContext: class {
            constructor() { this.state = "running"; this.currentTime = 1; this.destination = {}; contexts.push(this); }
            resume() { this.resumed = true; return options.resume || Promise.resolve(); }
            createGain() {
                assert.equal(this.gainNode, undefined, "one gain stage per output context");
                const gain = { value: 1 };
                this.gainNode = { gain, connect(destination) { this.destination = destination; } };
                return this.gainNode;
            }
            createBuffer(channels, frames, rate) {
                assert.ok(channels === 1 || channels === 2);
                assert.ok(frames === 480 || frames === 960);
                assert.equal(rate, 48000);
                const planes = Array.from({ length: channels }, () => new Float32Array(frames));
                return { getChannelData: (channel) => planes[channel] };
            }
            createBufferSource() {
                const source = {
                    started: false, stopped: false, disconnected: false,
                    connect(destination) { this.destination = destination; options.connect?.(() => { now = 500; }); },
                    start(at) { options.sourceStart?.(); this.started = true; this.at = at; },
                    stop() { options.sourceStop?.(); this.stopped = true; },
                    disconnect() { options.sourceDisconnect?.(); this.disconnected = true; },
                };
                sources.push(source);
                return source;
            }
            async close() {
                closeCalls++;
                if (options.close) await options.close(closeCalls);
                this.state = "closed";
            }
        },
    };
    vm.runInNewContext(script, { window, Uint8Array });
    const player = new window.FrankenAudio.Playback({ onError: (code) => errors.push(code) });
    const media = {
        configured(generation, accepted) { configured.push({ generation, accepted }); options.configured?.(generation, accepted); },
        canPlay(callback, horizon) {
            checks.push({ callback, horizon, now });
            return options.canPlay ? options.canPlay(callback, horizon, now) : true;
        },
        released(callback) { released.push(callback); }, disposed() { disposed++; },
    };
    const parameters = { generation: "1", channels: 2, sampleRate: 48000, frameDurationMs: 20, jitterTargetMs: 20 };
    const packet = (id = 1) => ({ callback: id, generation: "1", timestampUs: id, timestampSamples: String((id - 1) * 960), durationUs: 20000, channels: 2, frames: 960, sampleRate: 48000, payload: [0xf8, 0xff, 0xfe] });
    function output(id = 1, fields = {}) {
        const frame = {
            timestamp: id, numberOfFrames: 960, numberOfChannels: 2, sampleRate: 48000,
            copyTo(data) { data.fill(0.25); }, close() { this.closes = (this.closes || 0) + 1; }, ...fields,
        };
        decoders[0].callbacks.output(frame);
        return frame;
    }
    return {
        window, player, media, contexts, decoders, sources, checks, errors, released, configured, parameters, packet, output,
        time(value) { now = value; }, timeout() { timer?.(); }, get disposed() { return disposed; },
        async ready() { player.start(); player.bind(media); await nextTurn(); player.configure(parameters); await nextTurn(); },
    };
}

test("gesture resumes output; credit waits for native graph completion", async () => {
    const f = fixture();
    f.player.start();
    assert.equal(f.contexts[0].resumed, true);
    assert.equal(f.decoders.length, 0);
    f.player.bind(f.media);
    await nextTurn();
    f.player.configure(f.parameters);
    await nextTurn();
    assert.deepEqual(f.configured, [{ generation: "1", accepted: true }]);
    assert.equal(f.player.submit(f.packet()), true);
    assert.equal(f.output().closes, 1);
    assert.equal(f.sources[0].started, true);
    assert.ok(f.checks.at(-1).horizon >= 20 && f.checks.at(-1).horizon <= 100);
    assert.deepEqual(f.released, []);
    f.sources[0].onended();
    assert.deepEqual(f.released, [1]);
    assert.equal(f.sources[0].disconnected, true);
    assert.equal(f.sources[0].buffer, null);
});
test("native preparation cannot outlive the original packet authority", async () => {
    const f = fixture({ connect: (advance) => advance(), canPlay: (_id, _horizon, now) => now < 200 });
    await f.ready();
    f.player.submit(f.packet()); f.output();
    assert.equal(f.sources[0].started, false);
    assert.equal(f.checks.at(-1).now, 500);
    assert.deepEqual(f.released, [1]);
});
test("authorization covers the entire scheduled playback horizon", async () => {
    const f = fixture({ canPlay: (_id, horizon) => horizon === 0 });
    await f.ready(); f.player.submit(f.packet()); f.output();
    assert.equal(f.sources[0].started, false);
    assert.deepEqual(f.released, [1]);
});
test("expired packet is released without a native decode", async () => {
    const f = fixture({ canPlay: () => false });
    await f.ready();
    assert.equal(f.player.submit(f.packet()), true);
    assert.equal(f.decoders[0].chunks.length, 0);
    assert.deepEqual(f.released, [1]);
});
test("a packet from another configuration never enters the native decoder", async () => {
    const f = fixture(); await f.ready();
    assert.equal(f.player.submit({ ...f.packet(), generation: "2" }), false);
    assert.equal(f.decoders[0].chunks.length, 0);
    await nextTurn(); assert.equal(f.disposed, 1);
});
test("finite float overshoot remains valid PCM", async () => {
    const f = fixture(); await f.ready(); f.player.submit(f.packet());
    f.output(1, { copyTo: (data) => data.fill(1.125) });
    assert.equal(f.sources[0].started, true);
    assert.deepEqual(f.errors, []);
    f.sources[0].onended(); assert.deepEqual(f.released, [1]);
});
test("a failed native start still closes its original graph", async () => {
    const f = fixture({ sourceStart: () => { throw Error("start rejected"); } });
    await f.ready(); f.player.submit(f.packet()); f.output(); await nextTurn();
    assert.equal(f.sources[0].started, false);
    assert.equal(f.sources[0].stopped, false);
    assert.equal(f.contexts[0].state, "closed");
    assert.equal(f.disposed, 1);
    assert.deepEqual(f.errors, ["browser_audio_output_failed"]);
});
test("node cleanup errors cannot suppress the authoritative graph close", async () => {
    const f = fixture({
        sourceStop: () => { throw Error("stop rejected"); },
        sourceDisconnect: () => { throw Error("disconnect rejected"); },
    });
    await f.ready(); f.player.submit(f.packet()); f.output();
    f.player.close(); await nextTurn();
    assert.equal(f.contexts[0].state, "closed");
    assert.equal(f.disposed, 1);
});
for (const [label, fields] of Object.entries({
    rate: { sampleRate: 44100 }, channels: { numberOfChannels: 8 }, samples: { numberOfFrames: 5760 },
    timestamp: { timestamp: 99 }, nonfinite: { copyTo: (data) => data.fill(Infinity) },
})) {
    test("unexpected native output cannot reach playback: " + label, async () => {
        const f = fixture();
        await f.ready(); f.player.submit(f.packet());
        assert.equal(f.output(1, fields).closes, 1);
        await nextTurn();
        assert.equal(f.sources.length, 0);
        assert.deepEqual(f.errors, ["browser_audio_output_invalid"]);
        assert.equal(f.disposed, 1);
    });
}
test("four pending packets bound native retention without early credit", async () => {
    const f = fixture(); await f.ready();
    for (let id = 1; id <= 4; id++) assert.equal(f.player.submit(f.packet(id)), true);
    assert.equal(f.player.submit(f.packet(5)), false);
    assert.equal(f.decoders[0].chunks.length, 4);
    assert.deepEqual(f.released, []);
    await nextTurn(); assert.equal(f.disposed, 1);
});
test("cancel fences callbacks and waits for the original graph to close", async () => {
    const closed = deferred(), f = fixture({ close: () => closed.promise });
    await f.ready(); f.player.submit(f.packet()); f.output();
    const ended = f.sources[0].onended;
    assert.equal(f.player.close(), false); ended();
    assert.equal(f.output(2).closes, 1);
    assert.equal(f.disposed, 0); assert.equal(f.sources[0].stopped, true);
    assert.deepEqual(f.released, []);
    closed.resolve(); await nextTurn();
    assert.equal(f.player.closed, true); assert.equal(f.disposed, 1);
    assert.equal(f.sources.length, 1);
});
test("retired support check cannot create a decoder later", async () => {
    const support = deferred(), f = fixture({ support: support.promise });
    f.player.start(); f.player.bind(f.media); await nextTurn();
    f.player.configure(f.parameters); await nextTurn();
    f.player.close(); await nextTurn(); assert.equal(f.player.closed, false);
    support.resolve({ supported: true }); await nextTurn();
    assert.equal(f.decoders.length, 0); assert.equal(f.disposed, 1);
});
test("failed graph disposal stays charged until an explicit retry succeeds", async () => {
    const f = fixture({ close: (attempt) => { if (attempt === 1) throw Error("native failure"); } });
    await f.ready(); f.player.close(); await nextTurn();
    assert.equal(f.player.closed, false); assert.equal(f.disposed, 0);
    f.player.close(); await nextTurn(); assert.equal(f.disposed, 0);
    f.player.close(true); await nextTurn();
    assert.equal(f.player.closed, true); assert.equal(f.disposed, 1);
});
test("unsupported and permission-stalled browsers never allocate a decoder", async () => {
    const f = fixture(); f.window.AudioDecoder = undefined;
    assert.equal(f.player.start(), false); assert.equal(f.contexts.length, 0);
    const resume = deferred(), g = fixture({ resume: resume.promise });
    g.player.start(); g.player.bind(g.media); g.timeout(); resume.resolve(); await nextTurn();
    assert.equal(g.decoders.length, 0); assert.equal(g.player.closed, true);
});

test("unsupported Opus keeps its specific refusal when the Rust owner rejects configuration", async () => {
    const f = fixture({
        support: Promise.resolve({ supported: false }),
        configured: (_generation, accepted) => { if (!accepted) throw "browser_audio_decoder_unavailable"; },
    });
    await f.ready(); await nextTurn();
    assert.equal(f.decoders.length, 0);
    assert.deepEqual(f.errors, ["browser_audio_decoder_unsupported"]);
    assert.equal(f.player.closed, true);
    assert.equal(f.disposed, 1);
});

test("an interrupted output graph fences scheduled PCM and cannot resume its old work", async () => {
    const closed = deferred(), f = fixture({ close: () => closed.promise });
    await f.ready(); f.player.submit(f.packet()); f.output();
    const context = f.contexts[0], changed = context.onstatechange;
    changed?.(); // A running startup notification is harmless.
    assert.equal(f.player.retired, false);
    context.state = "interrupted"; changed?.();
    assert.equal(f.player.retired, true);
    assert.equal(f.sources[0].stopped, true);
    assert.deepEqual(f.released, []);
    assert.equal(f.disposed, 0);
    context.state = "running"; changed?.();
    assert.equal(f.player.submit(f.packet(2)), false);
    closed.resolve(); await nextTurn();
    assert.equal(f.player.closed, true);
    assert.equal(context.onstatechange, null);
    assert.equal(f.disposed, 1);
    assert.deepEqual(f.errors, ["browser_audio_output_suspended"]);
});

test("decoder close failure still stops scheduled sound and closes its graph", async () => {
    let reject = true;
    const f = fixture({ decoderClose() { if (reject) throw Error("decoder retained"); } });
    await f.ready();
    f.player.submit(f.packet()); f.output();
    f.player.close(); await nextTurn();
    assert.equal(f.sources[0].stopped, true);
    assert.equal(f.contexts[0].state, "closed");
    assert.equal(f.disposed, 0);
    assert.deepEqual(f.released, []);
    reject = false;
    f.player.close(true); await nextTurn();
    assert.equal(f.decoders[0].state, "closed");
    assert.equal(f.disposed, 1);
});

test("retained AudioData cannot keep earlier PCM playing during cleanup", async () => {
    let reject = true;
    const f = fixture(); await f.ready();
    f.player.submit(f.packet()); f.output();
    f.player.submit(f.packet(2));
    const frame = f.output(2, { close() {
        if (reject) throw Error("frame retained");
        this.closed = true;
    } });
    await nextTurn();
    assert.equal(f.sources[0].stopped, true);
    assert.equal(f.contexts[0].state, "closed");
    assert.equal(f.disposed, 0);
    reject = false;
    f.player.close(true); await nextTurn();
    assert.equal(frame.closed, true);
    assert.equal(f.disposed, 1);
});

test("reentrant retirement during final authorization prevents source start", async () => {
    const f = fixture({ canPlay(_id, horizon) {
        if (horizon > 0) f.player.close();
        return true;
    } });
    await f.ready();
    f.player.submit(f.packet()); f.output();
    assert.equal(f.sources[0].started, false);
    await nextTurn(); assert.equal(f.disposed, 1);
});

test("the output device preserves source gaps and the negotiated startup lead", async () => {
    const f = fixture(); await f.ready();
    const base = (1n << 63n) + 3n;
    f.player.submit({ ...f.packet(), timestampSamples: String(base) }); f.output();
    assert.equal(f.sources[0].at, 1.02);
    f.contexts[0].currentTime += 0.009; // decode callbacks need not track source time
    f.player.submit({ ...f.packet(2), timestampSamples: String(base + 1920n) }); f.output(2);
    assert.ok(Math.abs(f.sources[1].at - 1.06) < 0.000001);
    assert.deepEqual(f.released, []);
});

test("out-of-order decoder output cannot play older sound after newer sound", async () => {
    const f = fixture(); await f.ready();
    f.player.submit(f.packet()); f.player.submit(f.packet(2));
    f.output(2); f.output();
    assert.equal(f.sources.filter((s) => s.started).length, 1);
    assert.deepEqual(f.released, [1]);
});

test("a missed device slot is dropped without sliding later sound or replaying a backlog", async () => {
    const f = fixture(); await f.ready();
    f.player.submit(f.packet()); f.output();
    f.sources[0].onended();
    f.contexts[0].currentTime = 1.05;
    f.player.submit(f.packet(2)); f.output(2); // its slot began at 1.04
    f.player.submit(f.packet(3)); f.output(3);
    assert.deepEqual(f.released, [1, 2]);
    const starts = f.sources.filter((s) => s.started).map((s) => s.at);
    assert.equal(starts.length, 2);
    assert.ok(Math.abs(starts[1] - 1.06) < 0.000001);
});

test("large gaps cannot queue distant sound and a drained graph can start fresh", async () => {
    const f = fixture(); await f.ready();
    f.player.submit(f.packet()); f.output();
    f.player.submit(f.packet(300)); f.output(300);
    assert.deepEqual(f.released, [300]);
    f.sources[0].onended();
    f.contexts[0].currentTime = 7;
    f.player.submit(f.packet(301)); f.output(301);
    const starts = f.sources.filter((s) => s.started).map((s) => s.at);
    assert.deepEqual(starts, [1.02, 7.02]);
});

test("an impossible startup lead is refused before acknowledging the decoder", async () => {
    const f = fixture();
    f.player.start(); f.player.bind(f.media); await nextTurn();
    f.player.configure({ ...f.parameters, jitterTargetMs: 100 });
    await nextTurn();
    assert.equal(f.decoders.length, 0);
    assert.deepEqual(f.errors, ["browser_audio_configuration_invalid"]);
});

test("four contiguous 20 ms packets fit the full 100 ms output horizon", async () => {
    const f = fixture(); await f.ready();
    for (let id = 1; id <= 4; id++) {
        f.player.submit(f.packet(id)); f.output(id);
    }
    assert.equal(f.sources.filter((source) => source.started).length, 4);
    assert.ok(f.checks.at(-1).horizon <= 100);
});

test("local gain covers scheduled and future audio without changing packet credit", async () => {
    const f = fixture();
    f.player.start(0);
    const context = f.contexts[0], gainNode = context.gainNode;
    assert.equal(gainNode.destination, context.destination);
    assert.equal(gainNode.gain.value, 0, "a remembered mute applies before playback starts");
    f.player.bind(f.media);
    await nextTurn(); f.player.configure(f.parameters); await nextTurn();
    f.player.submit(f.packet()); f.output();
    assert.equal(f.sources[0].destination, gainNode);
    assert.equal(f.player.setGain(0.3), true);
    assert.equal(gainNode.gain.value, 0.3);
    for (const invalid of [-1, 1.01, Infinity, NaN, "0"]) {
        assert.equal(f.player.setGain(invalid), false);
        assert.equal(gainNode.gain.value, 0.3);
    }
    f.player.submit(f.packet(2)); f.output(2);
    assert.equal(f.sources[1].destination, gainNode);
    assert.equal(f.player.setGain(0), true);
    assert.deepEqual(f.released, []);
    for (const source of f.sources) source.onended();
    assert.deepEqual(f.released, [1, 2]);
    f.player.close();
    assert.equal(f.player.setGain(1), false);
    await nextTurn(); assert.equal(f.disposed, 1);
});
