"use strict";

// Registered by wasm_adapter.test.cjs after its independently encoded desktop
// fixtures and actual generated Rust/WASM bindings are initialized. Native
// handles below are simulated; this does not qualify a browser HEVC decoder.
const assert = require("node:assert/strict");
const { test } = require("node:test");

module.exports = function registerRecoveryTests(fixture) {
    const {
        newAdapter, withAdapter, fails, noAuthority, openedDesktop, configuredDesktop,
        receivePicture, takePicture, pressure, record, kind, progress,
        scalar, u32, u64, mediaTuple, FRAME_CHARGE, HVCC, PICTURE, cursorFixture, renewObservation,
    } = fixture;

    function tuple(generation = 0, changes = {}) {
        const bytes = Buffer.from(mediaTuple);
        bytes.writeBigUInt64BE(BigInt(generation), 80);
        for (const [name, offset] of [["geometry", 64], ["configuration", 72], ["viewport", 88]]) {
            if (changes[name] !== undefined) bytes.writeBigUInt64BE(BigInt(changes[name]), offset);
        }
        return bytes;
    }
    function configuration(generation = 1, changes = {}) {
        const codec = Buffer.from("hev1.1.6.L60.90");
        return record(0x30, 19, Buffer.concat([
            tuple(generation, changes),
            ...[changes.codedWidth ?? 320, 240, 320, 240].map(u32), scalar(30, 2),
            Buffer.from([1, 1, 1, 0, 4]), u32(codec.length), codec, u32(HVCC.length), HVCC,
        ]));
    }
    function request(generation = 0, frame = 1, reason = 3) {
        return record(0x36, 19, Buffer.concat([
            tuple(generation), Buffer.from([1, reason, 1]), u64(frame),
        ]));
    }
    function media(adapter) { return JSON.parse(adapter.desktopSnapshot()); }
    function viewing(adapter, options) {
        const state = configuredDesktop(adapter, options);
        receivePicture(adapter, state.attempt, 1, 20);
        state.callback = takePicture(adapter, state.attempt, 20.2);
        const output = JSON.parse(adapter.desktopOutput(state.decoder, state.callback, 21));
        assert.equal(output.firstDecoded, true);
        assert.equal(kind(adapter.takeVideoFeedback(state.attempt, 21)), 0x33);
        adapter.desktopPresented(state.decoder, state.callback, 22, true);
        assert.equal(JSON.parse(adapter.snapshot()).view_fresh, true);
        return state;
    }
    function releaseInitial(adapter, state) {
        adapter.desktopFrameClosed(state.decoder, state.callback, 23);
        assert.deepEqual(pressure(adapter, state.attempt, 23), {
            bytes: FRAME_CHARGE, frames: 1n, queuedBytes: 0n, queuedFrames: 0,
        });
    }
    function startRecovery(adapter, state, now = 30, generation = 0, frame = 1) {
        adapter.desktopReclaim(state.decoder, now);
        assert.deepEqual(Buffer.from(adapter.takeVideoFeedback(state.attempt, now)),
            request(generation, frame));
        noAuthority(adapter);
    }
    function configureSuccessor(adapter, attempt, generation, now) {
        assert.equal(adapter.configurationReady(), true);
        const prepared = JSON.parse(adapter.prepareDesktopConfiguration());
        assert.equal(prepared.generation, "0", "recovery preserves the codec configuration");
        const decoder = BigInt(prepared.decoder);
        adapter.desktopConfigured(decoder, now);
        assert.deepEqual(Buffer.from(adapter.takeVideoFeedback(attempt, now)),
            record(0x31, 19, tuple(generation)));
        return decoder;
    }
    function decodeSuccessor(adapter, attempt, decoder, generation, frame, now) {
        receivePicture(adapter, attempt, frame, now);
        const callback = takePicture(adapter, attempt, now + 0.2);
        const output = JSON.parse(adapter.desktopOutput(decoder, callback, now + 1));
        assert.equal(output.firstDecoded, true);
        assert.equal(output.canPresent, true);
        assert.deepEqual(Buffer.from(adapter.takeVideoFeedback(attempt, now + 1)),
            record(0x33, 19, Buffer.concat([tuple(generation), u64(frame), u64((now + 1) * 1000)])));
        assert.equal(JSON.parse(adapter.snapshot()).view_fresh, false,
            "successful decode alone does not prove presentation");
        adapter.desktopPresented(decoder, callback, now + 2, true);
        assert.equal(JSON.parse(adapter.snapshot()).view_fresh, true);
        adapter.desktopFrameClosed(decoder, callback, now + 3);
        return pressure(adapter, attempt, now + 3);
    }
    function close(adapter, state) {
        adapter.disconnect(state.attempt);
        adapter.desktopDecoderClosed(state.decoder);
        assert.equal(media(adapter).retainedDecoders, 0);
        assert.equal(media(adapter).inflightFrames, 0);
    }

    test("actual WASM recovery retains escaped output until positive close and preserves original credit", () => withAdapter((adapter) => {
        const state = viewing(adapter);
        startRecovery(adapter, state);
        assert.equal(adapter.needsVideo(), false, "the original attachment remains consumed");
        adapter.receiveVideo(state.attempt, configuration(), 31);
        assert.equal(adapter.configurationReady(), false);
        assert.equal(adapter.takeVideoChunk(state.attempt, 31), undefined,
            "the successor receiver cannot use the retired original decoder binding");
        fails("browser_connection_state_invalid", () => adapter.prepareDesktopConfiguration());
        assert.deepEqual(JSON.parse(adapter.desktopDecoderClosed(state.decoder)), []);
        assert.equal(media(adapter).retainedDecoders, 1);
        assert.equal(media(adapter).inflightFrames, 1);
        assert.equal(adapter.configurationReady(), false,
            "native decoder close does not release an escaped VideoFrame");
        const original = state.decoder;
        const released = JSON.parse(adapter.desktopFrameClosed(original, state.callback, 32));
        assert.equal(released.decoder, original.toString());
        assert.equal(BigInt(released.releasedBytes), FRAME_CHARGE);
        assert.equal(media(adapter).retainedDecoders, 0);
        assert.deepEqual(pressure(adapter, state.attempt, 32), {
            bytes: FRAME_CHARGE, frames: 1n, queuedBytes: 0n, queuedFrames: 0,
        });
        state.decoder = configureSuccessor(adapter, state.attempt, 1, 33);
        assert.notEqual(state.decoder, original);
        assert.deepEqual(decodeSuccessor(adapter, state.attempt, state.decoder, 1, 2, 40), {
            bytes: 2n * FRAME_CHARGE, frames: 2n, queuedBytes: 0n, queuedFrames: 0,
        });
        assert.equal(JSON.parse(adapter.snapshot()).attempt, state.attempt,
            "no new observation, socket, ticket or receiver-credit epoch was created");
        assert.equal(JSON.parse(adapter.snapshot()).is_controlling, false);
        close(adapter, state);
    }));

    test("actual WASM late original output after the recovery barrier cannot present or borrow successor custody", () => withAdapter((adapter) => {
        const state = viewing(adapter);
        releaseInitial(adapter, state);
        receivePicture(adapter, state.attempt, 2, 25, false);
        const late = takePicture(adapter, state.attempt, 25.2);
        startRecovery(adapter, state, 26);
        adapter.receiveVideo(state.attempt, configuration(), 27);
        const output = JSON.parse(adapter.desktopOutput(state.decoder, late, 28));
        assert.equal(output.canPresent, false);
        assert.equal(output.firstDecoded, false);
        assert.equal(output.decoder, state.decoder.toString());
        assert.equal(media(adapter).inflightFrames, 1);
        assert.deepEqual(JSON.parse(adapter.desktopDecoderClosed(state.decoder)), []);
        assert.equal(adapter.configurationReady(), false);
        adapter.desktopFrameClosed(state.decoder, late, 29);
        assert.equal(adapter.configurationReady(), true);
        assert.deepEqual(pressure(adapter, state.attempt, 29), {
            bytes: 2n * FRAME_CHARGE, frames: 2n, queuedBytes: 0n, queuedFrames: 0,
        });
        adapter.disconnect(state.attempt);
        assert.equal(media(adapter).retainedDecoders, 0);
        assert.equal(media(adapter).inflightFrames, 0);
    }));

    test("actual WASM duplicate reclaim never renews the original six-second recovery deadline", () => withAdapter((adapter) => {
        const state = viewing(adapter);
        releaseInitial(adapter, state);
        startRecovery(adapter, state, 30);
        adapter.desktopDecoderClosed(state.decoder);
        for (const now of [1000, 2000, 3000, 4000, 5000, 6000]) renewObservation(adapter, state.attempt, now);
        adapter.desktopReclaim(state.decoder, 6029);
        assert.equal(adapter.takeVideoFeedback(state.attempt, 6029), undefined,
            "duplicate native reports cannot enqueue another request");
        fails("browser_recovery_expired", () => adapter.desktopReclaim(state.decoder, 6030));
        const terminal = JSON.parse(adapter.snapshot());
        assert.equal(terminal.attempt, null);
        assert.equal(terminal.state_label, "refused");
        assert.equal(terminal.refusal_code, "browser_recovery_expired");
        fails("browser_connection_cancelled", () => adapter.tick(state.attempt, 6030.5));
        noAuthority(adapter);
        assert.equal(media(adapter).stage, "closed");
        assert.equal(media(adapter).retainedDecoders, 0);
    }));

    test("actual WASM obsolete reclaim cannot expire or fence an already configured successor", () => withAdapter((adapter) => {
        const state = viewing(adapter);
        releaseInitial(adapter, state);
        startRecovery(adapter, state);
        const original = state.decoder;
        adapter.desktopDecoderClosed(original);
        adapter.receiveVideo(state.attempt, configuration(), 31);
        state.decoder = configureSuccessor(adapter, state.attempt, 1, 32);
        fails("browser_media_record_invalid", () => adapter.desktopReclaim(original, 1000000));
        assert.equal(media(adapter).stage, "configured");
        assert.deepEqual(decodeSuccessor(adapter, state.attempt, state.decoder, 1, 2, 40), {
            bytes: 2n * FRAME_CHARGE, frames: 2n, queuedBytes: 0n, queuedFrames: 0,
        });
        close(adapter, state);
    }));

    test("actual WASM output at recovery expiry still returns its exact native cleanup receipt", () => withAdapter((adapter) => {
        const state = viewing(adapter);
        releaseInitial(adapter, state);
        startRecovery(adapter, state, 30);
        adapter.desktopDecoderClosed(state.decoder);
        // Native/drain delay consumes the original budget. Keep independent
        // clock evidence current before admitting the late successor config.
        for (const now of [1000, 2000, 3000, 4000, 5000]) renewObservation(adapter, state.attempt, now);
        const probe = Buffer.from(adapter.takeControl(state.attempt, 6000));
        assert.equal(kind(probe), 0x84);
        adapter.controlQueued(state.attempt, 6000);
        adapter.receiveControl(state.attempt, record(0x85, 7,
            Buffer.concat([probe.subarray(24), u64(6000000)])), 6000.1);
        adapter.receiveVideo(state.attempt, configuration(), 6020);
        state.decoder = configureSuccessor(adapter, state.attempt, 1, 6021);
        receivePicture(adapter, state.attempt, 2, 6029);
        const callback = takePicture(adapter, state.attempt, 6029.2);
        const output = JSON.parse(adapter.desktopOutput(state.decoder, callback, 6030));
        assert.equal(output.canPresent, false);
        assert.equal(output.firstDecoded, false);
        const terminal = JSON.parse(adapter.snapshot());
        assert.equal(terminal.attempt, null);
        assert.equal(terminal.state_label, "refused");
        assert.equal(terminal.refusal_code, "browser_recovery_expired");
        fails("browser_connection_cancelled", () => adapter.tick(state.attempt, 6030.5));
        assert.equal(media(adapter).stage, "closed");
        assert.equal(media(adapter).inflightFrames, 1,
            "the failed output remains owned until its positive close");
        adapter.desktopDecoderClosed(state.decoder);
        assert.equal(media(adapter).inflightFrames, 1);
        const released = JSON.parse(adapter.desktopFrameClosed(state.decoder, callback, 6031));
        assert.equal(released.decoder, state.decoder.toString());
        assert.equal(BigInt(released.releasedBytes), FRAME_CHARGE);
        assert.equal(media(adapter).retainedDecoders, 0);
        assert.equal(media(adapter).inflightFrames, 0);
        noAuthority(adapter);
    }));

    test("actual WASM refuses wrong recovery generations and silent codec or geometry changes", () => {
        const invalid = [
            configuration(0), configuration(2), configuration(1, { configuration: 1 }),
            configuration(1, { geometry: 1 }), configuration(1, { codedWidth: 322 }),
        ];
        for (const bytes of invalid) withAdapter((adapter) => {
            const state = viewing(adapter);
            releaseInitial(adapter, state);
            startRecovery(adapter, state);
            adapter.desktopDecoderClosed(state.decoder);
            fails("browser_media_record_invalid", () => adapter.receiveVideo(state.attempt, bytes, 31));
            noAuthority(adapter);
            assert.equal(media(adapter).retainedDecoders, 0);
        });
        withAdapter((adapter) => {
            const state = viewing(adapter);
            releaseInitial(adapter, state);
            startRecovery(adapter, state);
            adapter.desktopDecoderClosed(state.decoder);
            adapter.receiveVideo(state.attempt, configuration(), 31);
            fails("browser_media_record_invalid", () =>
                adapter.receiveVideo(state.attempt, configuration(), 32));
            noAuthority(adapter);
        });
    });

    test("actual WASM reference expiry initiates recovery and releases only discarded receive allocations", () => withAdapter((adapter) => {
        const state = viewing(adapter);
        releaseInitial(adapter, state);
        adapter.receiveVideo(state.attempt, progress(2, 30000, 30000, 1, 1), 30);
        adapter.tick(state.attempt, 279.9);
        assert.equal(adapter.takeVideoFeedback(state.attempt, 279.9), undefined);
        adapter.tick(state.attempt, 280);
        assert.deepEqual(Buffer.from(adapter.takeVideoFeedback(state.attempt, 280)),
            request(0, 1, 1));
        assert.deepEqual(pressure(adapter, state.attempt, 280), {
            bytes: 2n * FRAME_CHARGE, frames: 2n, queuedBytes: 0n, queuedFrames: 0,
        });
        assert.equal(media(adapter).retainedDecoders, 1,
            "discarding the missing reference cannot fabricate native decoder disposal");
        noAuthority(adapter);
        adapter.desktopDecoderClosed(state.decoder);
        adapter.disconnect(state.attempt);
        assert.equal(media(adapter).retainedDecoders, 0);
    }));

    test("actual WASM bounds trailing old media before the ordered recovery barrier", () => withAdapter((adapter) => {
        const state = viewing(adapter);
        releaseInitial(adapter, state);
        startRecovery(adapter, state);
        const total = 600000;
        const announced = Buffer.concat([
            u64(2), u32(total), u32(65536 - 73), u64(30000), Buffer.from([0]),
        ]);
        adapter.receiveVideo(state.attempt, record(0x37, 19, Buffer.concat([
            announced, u64(30000), Buffer.from([1, 1]),
        ])), 31);
        assert.deepEqual(pressure(adapter, state.attempt, 31), {
            bytes: FRAME_CHARGE + BigInt(3 * total + 4096),
            frames: 2n, queuedBytes: 0n, queuedFrames: 0,
        });
        const oldChunk = record(0x32, 19, Buffer.concat([
            u64(2), u32(total), u32(0), u64(30000), u32(60000), Buffer.alloc(60000, 7),
        ]));
        let refused = null, acceptedBytes = 0;
        for (let index = 0; index < 72; index++) {
            try {
                adapter.receiveVideo(state.attempt, oldChunk, 31);
                acceptedBytes += oldChunk.length;
            } catch (error) { refused = error; break; }
        }
        assert.equal(refused, "browser_media_capacity", "old traffic cannot keep the recovery sink growing");
        assert.ok(acceptedBytes <= 2 * 2097152);
        assert.equal(media(adapter).stage, "closed");
        assert.equal(media(adapter).inflightFrames, 0);
        adapter.desktopDecoderClosed(state.decoder);
        assert.equal(media(adapter).retainedDecoders, 0);
        noAuthority(adapter);
    }));

    test("actual WASM permits three established recoveries and refuses a fourth without a fresh budget", () => withAdapter((adapter) => {
        const state = viewing(adapter);
        releaseInitial(adapter, state);
        for (let generation = 0; generation < 3; generation++) {
            const now = 30 + generation * 20;
            startRecovery(adapter, state, now, generation, generation + 1);
            adapter.desktopDecoderClosed(state.decoder);
            adapter.receiveVideo(state.attempt, configuration(generation + 1), now + 1);
            state.decoder = configureSuccessor(adapter, state.attempt, generation + 1, now + 2);
            const credit = decodeSuccessor(adapter, state.attempt, state.decoder,
                generation + 1, generation + 2, now + 10);
            assert.equal(credit.frames, BigInt(generation + 2));
            assert.equal(credit.bytes, BigInt(generation + 2) * FRAME_CHARGE);
        }
        fails("browser_recovery_limit", () => adapter.desktopReclaim(state.decoder, 100));
        const terminal = JSON.parse(adapter.snapshot());
        assert.equal(terminal.attempt, null);
        assert.equal(terminal.state_label, "refused");
        assert.equal(terminal.refusal_code, "browser_recovery_limit");
        fails("browser_connection_cancelled", () => adapter.tick(state.attempt, 100.5));
        noAuthority(adapter);
        assert.equal(media(adapter).stage, "closed");
        adapter.desktopDecoderClosed(state.decoder);
        assert.equal(media(adapter).retainedDecoders, 0);
    }));

    test("actual WASM preserves terminal decoder failure when optional recovery was not selected", () => withAdapter((adapter) => {
        const state = viewing(adapter, { recovery: false });
        releaseInitial(adapter, state);
        fails("browser_media_record_invalid", () => adapter.desktopReclaim(state.decoder, 30));
        const terminal = JSON.parse(adapter.snapshot());
        assert.equal(terminal.attempt, null);
        assert.equal(terminal.state_label, "refused");
        assert.equal(terminal.refusal_code, "browser_media_record_invalid");
        fails("browser_connection_cancelled", () => adapter.tick(state.attempt, 30.5));
        noAuthority(adapter);
        assert.equal(media(adapter).stage, "closed");
        adapter.desktopDecoderClosed(state.decoder);
        assert.equal(media(adapter).retainedDecoders, 0);
    }));

    test("actual WASM ACKs a delayed original cursor flight across two video recovery barriers without displaying it", () => withAdapter((adapter) => {
        const state = viewing(adapter);
        releaseInitial(adapter, state);
        for (let generation = 0; generation < 2; generation++) {
            const now = 30 + generation * 20;
            startRecovery(adapter, state, now, generation, generation + 1);
            adapter.desktopDecoderClosed(state.decoder);
            adapter.receiveVideo(state.attempt, configuration(generation + 1), now + 1);
            state.decoder = configureSuccessor(adapter, state.attempt, generation + 1, now + 2);
            decodeSuccessor(adapter, state.attempt, state.decoder, generation + 1, generation + 2, now + 10);
        }
        adapter.receiveControl(state.attempt, cursorFixture.position(), 64);
        assert.equal(adapter.cursorSnapshot(state.attempt, 64), "null");
        assert.deepEqual(Buffer.from(adapter.takeControl(state.attempt, 64)), cursorFixture.ack(1));
        adapter.controlQueued(state.attempt, 64);
        adapter.receiveControl(state.attempt, cursorFixture.position({
            sequence: 2, sampled: 65000, binding: { recovery: 2 },
        }), 66);
        assert.notEqual(adapter.cursorSnapshot(state.attempt, 66), "null");
        assert.deepEqual(Buffer.from(adapter.takeControl(state.attempt, 66)),
            cursorFixture.ack(2, { recovery: 2 }));
        adapter.controlQueued(state.attempt, 66);
        close(adapter, state);
    }));

    test("production player native close failures block actual WASM successor admission until all original handles close", async () => {
        const fs = require("node:fs");
        const path = require("node:path");
        const vm = require("node:vm");
        const adapter = newAdapter();
        const decoders = [], outputs = [];
        let player, attempt, now = 11;
        const window = {
            performance: { now: () => now },
            VideoDecoder: class {
                static isConfigSupported() { return Promise.resolve({ supported: true }); }
                constructor(callbacks) {
                    this.callbacks = callbacks; this.state = "unconfigured";
                    this.closeThrows = false; this.decodeQueueSize = 0; this.chunks = []; decoders.push(this);
                }
                configure() { this.state = "configured"; }
                decode(chunk) { this.chunks.push(chunk); }
                close() {
                    if (this.closeThrows) throw new Error("simulated native close failure");
                    this.state = "closed";
                }
            },
            EncodedVideoChunk: class { constructor(value) { Object.assign(this, value); } },
            requestAnimationFrame: () => 1,
            cancelAnimationFrame() {},
        };
        try {
            ({ attempt } = openedDesktop(adapter));
            const source = fs.readFileSync(path.join(__dirname, "../../../web/hevc_probe.js"), "utf8");
            vm.runInNewContext(source, { window, document: { hidden: false }, ArrayBuffer, Uint8Array });
            const mediaOwner = {
                maxConfigurationBytes: () => 65536,
                prepareConfiguration: () => adapter.prepareDesktopConfiguration(),
                decoderConfigured: (decoder) => adapter.desktopConfigured(decoder, now),
                output: (decoder, callback) => adapter.desktopOutput(decoder, callback, now),
                presented: (decoder, callback, time, visible) => adapter.desktopPresented(decoder, callback, time, visible),
                frameClosed: (decoder, callback) => adapter.desktopFrameClosed(decoder, callback, now),
                decoderClosed: (decoder) => adapter.desktopDecoderClosed(decoder),
                reclaim: (decoder) => adapter.desktopReclaim(decoder, now),
                retire: () => adapter.desktopRetire(),
                quarantine: () => adapter.desktopQuarantine(),
                snapshot: () => adapter.desktopSnapshot(),
            };
            player = new window.FrankenHevc.WebCodecsHevcPlayer({
                getContext: () => ({ drawImage() {} }),
            }, {}, mediaOwner, { nowMs: () => now });
            const parameters = JSON.parse(adapter.configurationParameters());
            parameters.hvcc = Uint8Array.from(parameters.hvcc);
            assert.equal((await player.configure(parameters)).supported, true);
            assert.equal(kind(adapter.takeVideoFeedback(attempt, now)), 0x31);
            const original = decoders[0];
            receivePicture(adapter, attempt);
            now = 20.2;
            assert.equal(player.submitPreparedChunk(adapter.takeVideoChunk(attempt, now)).admitted, true);
            const frame = {
                timestamp: original.chunks[0].timestamp, closeThrows: true,
                close() { if (this.closeThrows) throw new Error("simulated VideoFrame close failure"); },
            };
            outputs.push(frame);
            now = 21;
            original.callbacks.output(frame);
            assert.equal(kind(adapter.takeVideoFeedback(attempt, now)), 0x33);
            original.closeThrows = true;
            now = 30;
            original.callbacks.error(new Error("simulated decoder reclamation"));
            assert.deepEqual(Buffer.from(adapter.takeVideoFeedback(attempt, now)), request());
            now = 31;
            adapter.receiveVideo(attempt, configuration(), now);
            assert.equal(player.reset(), false);
            assert.equal(adapter.configurationReady(), false);
            fails("browser_connection_state_invalid", () => adapter.prepareDesktopConfiguration());
            assert.equal(decoders.length, 1);
            original.closeThrows = false;
            assert.equal(player.reset(), false, "escaped output survives its original decoder close");
            assert.equal(media(adapter).inflightFrames, 1);
            assert.equal(media(adapter).retainedDecoders, 1);
            frame.closeThrows = false;
            assert.equal(player.reset(), true);
            assert.equal(media(adapter).retainedDecoders, 0);
            assert.equal(adapter.configurationReady(), true);
            now = 32;
            assert.equal((await player.configure(parameters)).supported, true);
            assert.equal(decoders.length, 2);
            assert.deepEqual(Buffer.from(adapter.takeVideoFeedback(attempt, now)),
                record(0x31, 19, tuple(1)));
        } finally {
            for (const decoder of decoders) decoder.closeThrows = false;
            for (const output of outputs) output.closeThrows = false;
            if (attempt !== undefined) adapter.disconnect(attempt);
            if (player) assert.equal(player.reset(), true);
            adapter.free();
        }
    });

    test("production WSS retains the original actual WASM session after synchronous native decode submission failure", async () => {
        const fs = require("node:fs");
        const path = require("node:path");
        const vm = require("node:vm");
        const { ioFixture, nextTurn } = require("../../../web/tests/browser_fixture.cjs");
        const adapter = newAdapter();
        const { attempt } = openedDesktop(adapter);
        const f = ioFixture();
        const decoders = [], refused = [], raf = [];
        let now = 11, freed = 0;
        Object.assign(f.window, {
            VideoDecoder: class {
                static isConfigSupported() { return Promise.resolve({ supported: true }); }
                constructor(callbacks) {
                    this.callbacks = callbacks; this.state = "unconfigured";
                    this.chunks = []; this.decodeQueueSize = 0; this.decodeThrows = false; decoders.push(this);
                }
                configure() { this.state = "configured"; }
                decode(chunk) {
                    if (this.decodeThrows) throw new Error("simulated private native failure");
                    this.chunks.push(chunk);
                }
                close() { this.state = "closed"; }
            },
            EncodedVideoChunk: class { constructor(value) { Object.assign(this, value); } },
            requestAnimationFrame(callback) { raf.push(callback); return raf.length; },
            cancelAnimationFrame() {},
        });
        vm.runInNewContext(fs.readFileSync(path.join(__dirname, "../../../web/hevc_probe.js"), "utf8"), {
            window: f.window, document: { hidden: false }, ArrayBuffer, Uint8Array,
        });
        const core = new Proxy(adapter, {
            get(target, name) {
                if (name === "free") return () => { freed++; assert.equal(freed, 1); target.free(); };
                const value = Reflect.get(target, name, target);
                return typeof value === "function" ? value.bind(target) : value;
            },
        });
        const client = new f.window.FrankenWss.FrankenWssClient({ onRefused: (error) => refused.push(error) }, {
            canvas: { width: 0, height: 0, style: { visibility: "" }, getContext: () => ({ drawImage() {} }) },
            nowMs: () => now,
        });
        // The independent fixture above already completed the real canonical
        // handshake and attachment. Bind production I/O to that original owner.
        const connection = {
            abort: new AbortController(), binding: { core, maxVideoRecordBytes: 65536, maxControlRecordBytes: 65536 },
            token: attempt, reader: null, timer: null, loadingTimer: null, rejectOpen: null,
            failure: null, startedMs: 1, player: null, configuring: false, pumping: false,
            cleaning: false, videoStarted: true, cursor: null, cursorUnavailable: true,
            sockets: new Set(), canvas: client.canvas, canvasCleared: false, canvasHidden: false,
        };
        client.connectionAttempt = connection;
        client.closed = false;
        client.controlSocket = new f.window.WebSocket("wss://host.fixture.ts.net:8443/ws/control");
        client.videoSocket = new f.window.WebSocket("wss://host.fixture.ts.net:8443/ws/video");
        connection.sockets.add(client.controlSocket); connection.sockets.add(client.videoSocket);
        client.controlSocket.open(); client.videoSocket.open();
        const video = client.videoSocket;
        try {
            client._pump(connection);
            await nextTurn();
            assert.equal(decoders.length, 1);
            const original = decoders[0];
            assert.equal(kind(video.sent.at(-1)), 0x31);
            receivePicture(adapter, attempt);
            now = 20.2;
            client._pump(connection);
            now = 21;
            original.callbacks.output({ timestamp: original.chunks[0].timestamp, close() {} });
            assert.equal(kind(video.sent.at(-1)), 0x33);
            original.decodeThrows = true;
            receivePicture(adapter, attempt, 2, 25, false);
            now = 25.2;
            client._pump(connection);
            assert.equal(client.closed, false, "a successful Rust recovery must not become transport teardown");
            assert.equal(client.connectionAttempt, connection);
            assert.equal(client.videoSocket, video);
            assert.equal(freed, 0);
            assert.deepEqual(refused, []);
            assert.equal(media(adapter).stage, "awaiting_recovery");
            now = 26;
            client._pump(connection);
            assert.deepEqual(Buffer.from(video.sent.at(-1)), request());
            now = 28;
            adapter.receiveVideo(attempt, configuration(), now);
            client._pump(connection);
            await nextTurn();
            assert.equal(decoders.length, 2);
            assert.deepEqual(Buffer.from(video.sent.at(-1)), record(0x31, 19, tuple(1)));
            receivePicture(adapter, attempt, 3, 30);
            now = 30.2;
            client._pump(connection);
            now = 31;
            const successor = decoders[1];
            successor.callbacks.output({ timestamp: successor.chunks[0].timestamp, close() {} });
            assert.equal(kind(video.sent.at(-1)), 0x33);
            assert.equal(JSON.parse(adapter.snapshot()).attempt, attempt);
            assert.equal(client.closed, false);
            assert.deepEqual(refused, []);
        } finally {
            client.disconnect();
            await nextTurn();
            assert.equal(freed, 1);
        }
    });
};
