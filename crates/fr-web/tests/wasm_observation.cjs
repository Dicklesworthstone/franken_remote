"use strict";

// These regressions execute the actual generated Rust owner. Wire challenges
// are independent fixtures and native handles are simulated: this suite proves
// authority/custody behavior, not browser or hardware HEVC qualification.
const assert = require("node:assert/strict");
const { test } = require("node:test");

module.exports = function registerObservationTests(fixture) {
    const {
        newAdapter, withAdapter, fails, noAuthority, openedDesktop, configuredDesktop,
        receivePicture, takePicture, pressure, kind, FRAME_CHARGE,
        observationChallenge, renewObservation, displayFixture,
    } = fixture;
    const media = (adapter) => JSON.parse(adapter.desktopSnapshot());

    function pendingOutput(adapter, options) {
        const state = configuredDesktop(adapter, options);
        receivePicture(adapter, state.attempt);
        state.callback = takePicture(adapter, state.attempt, 20.2);
        return state;
    }
    function decoded(adapter, options) {
        const state = pendingOutput(adapter, options);
        const receipt = JSON.parse(adapter.desktopOutput(state.decoder, state.callback, 21));
        assert.equal(receipt.canPresent, true);
        assert.equal(receipt.firstDecoded, true);
        assert.equal(kind(adapter.takeVideoFeedback(state.attempt, 21)), 0x33);
        return state;
    }
    function expired(adapter, attempt) {
        const snapshot = noAuthority(adapter);
        assert.equal(snapshot.attempt, null);
        assert.equal(snapshot.state_label, "refused");
        assert.equal(snapshot.refusal_code, "browser_observation_expired");
        fails("browser_connection_cancelled", () => adapter.tick(attempt, 501));
    }
    function dispose(adapter, state, now = 502) {
        const receipt = JSON.parse(adapter.desktopFrameClosed(state.decoder, state.callback, now));
        assert.equal(receipt.releasedBytes, Number(FRAME_CHARGE));
        adapter.desktopDecoderClosed(state.decoder);
        assert.equal(media(adapter).retainedDecoders, 0);
        assert.equal(media(adapter).inflightFrames, 0);
    }

    test("actual WASM checks the original observation before a queued native output can be drawn", () => withAdapter((adapter) => {
        const state = decoded(adapter, { observationUntil: 500000 });
        assert.equal(adapter.desktopCanPresent(state.decoder, state.callback, 22), true);
        fails("browser_observation_expired",
            () => adapter.desktopCanPresent(state.decoder, state.callback, 500));
        expired(adapter, state.attempt);
        assert.equal(media(adapter).retainedDecoders, 1);
        assert.equal(media(adapter).inflightFrames, 1);
        dispose(adapter, state);
    }));

    test("actual WASM expires late native output immediately while returning its exact disposal receipt", () => withAdapter((adapter) => {
        const state = pendingOutput(adapter, { observationUntil: 500000 });
        const receipt = JSON.parse(adapter.desktopOutput(state.decoder, state.callback, 500));
        assert.equal(receipt.decoder, state.decoder.toString());
        assert.equal(receipt.callback, Number(state.callback));
        assert.equal(receipt.canPresent, false);
        assert.equal(receipt.firstDecoded, false);
        expired(adapter, state.attempt);
        assert.equal(media(adapter).inflightFrames, 1, "expiry cannot dispose an escaped VideoFrame");
        dispose(adapter, state);
    }));

    test("actual WASM rejects an expired configure acknowledgement before any configured feedback", () => withAdapter((adapter) => {
        const { attempt } = openedDesktop(adapter, true, { observationUntil: 500000 });
        const prepared = JSON.parse(adapter.prepareDesktopConfiguration());
        const decoder = BigInt(prepared.decoder);
        fails("browser_observation_expired", () => adapter.desktopConfigured(decoder, 500));
        expired(adapter, attempt);
        assert.equal(media(adapter).retainedDecoders, 1, "native configuration still needs positive disposal");
        adapter.desktopDecoderClosed(decoder);
        assert.equal(media(adapter).retainedDecoders, 0);
    }));

    test("actual WASM does not turn a queued renewal response into a new observation lifetime", () => withAdapter((adapter) => {
        const state = decoded(adapter, { observationUntil: 500000 });
        renewObservation(adapter, state.attempt, 400, 101, 3400000);
        fails("browser_observation_expired",
            () => adapter.desktopCanPresent(state.decoder, state.callback, 500));
        expired(adapter, state.attempt);
        dispose(adapter, state);
    }));

    test("actual WASM confirms only the preceding host renewal and clock traffic cannot extend it", () => withAdapter((adapter) => {
        const state = decoded(adapter);
        adapter.desktopPresented(state.decoder, state.callback, 22, true);
        adapter.desktopFrameClosed(state.decoder, state.callback, 23);
        pressure(adapter, state.attempt, 23);
        renewObservation(adapter, state.attempt, 1000, 101, 4000000);
        renewObservation(adapter, state.attempt, 2000, 102, 5000000);
        adapter.tick(state.attempt, 3500);
        const probe = Buffer.from(adapter.takeControl(state.attempt, 3500));
        assert.equal(kind(probe), 0x84);
        adapter.controlQueued(state.attempt, 3500);
        adapter.receiveControl(state.attempt, displayFixture.clockReply(probe, 3500000), 3500.1);
        fails("browser_observation_expired", () => adapter.tick(state.attempt, 4000));
        const snapshot = noAuthority(adapter);
        assert.equal(snapshot.refusal_code, "browser_observation_expired");
        assert.equal(snapshot.attempt, null);
        adapter.desktopDecoderClosed(state.decoder);
    }));

    test("actual WASM preserves the first conservative fence when confirmation names the same host deadline", () => withAdapter((adapter) => {
        const { attempt } = openedDesktop(adapter);
        // At 1100ms the original clock probe is due; answer it before the
        // successor confirms the equal deadline using this better sample.
        renewObservation(adapter, attempt, 1100, 101, 3005000);
        renewObservation(adapter, attempt, 2000, 102, 5000000);
        // The first exchange's full RTT/drift put the original local fence
        // before 3002ms. Newer samples cannot move that same grant later.
        fails("browser_observation_expired", () => adapter.tick(attempt, 3002));
        assert.equal(noAuthority(adapter).attempt, null);
    }));

    test("actual WASM rejects renewal replay, nonincreasing offers, and a successor without its original response", () => {
        for (const mode of ["nonce", "deadline", "unqueued"]) {
            withAdapter((adapter) => {
                const { attempt } = openedDesktop(adapter);
                if (mode === "unqueued") {
                    adapter.receiveControl(attempt, observationChallenge(101, 4000000), 1000);
                } else {
                    renewObservation(adapter, attempt, 1000, 101, 4000000);
                }
                const nonce = mode === "nonce" ? 101 : 102;
                const until = mode === "deadline" ? 4000000 : 5000000;
                fails("browser_control_record_invalid",
                    () => adapter.receiveControl(attempt, observationChallenge(nonce, until), 2000));
                assert.equal(noAuthority(adapter).attempt, null);
            });
        }
    });

    test("actual WASM correlates host observation expiry before allowing the first decoder", () => withAdapter((adapter) => {
        const { attempt, clockReply } = openedDesktop(adapter, false, { observationUntil: 500000 });
        assert.equal(adapter.configurationReady(), false);
        const delayed = Buffer.from(clockReply);
        delayed.writeBigUInt64BE(600000n, delayed.length - 8);
        fails("browser_observation_expired", () => adapter.receiveControl(attempt, delayed, 10.1));
        assert.equal(noAuthority(adapter).attempt, null);
        assert.equal(media(adapter).retainedDecoders, 0);
        assert.equal(adapter.configurationReady(), false);
    }));

    test("actual WASM cannot renew expired observation or use recovery as a replacement grant", () => withAdapter((adapter) => {
        const state = decoded(adapter, { observationUntil: 500000 });
        adapter.desktopReclaim(state.decoder, 30);
        assert.equal(media(adapter).stage, "needs_recovery");
        fails("browser_observation_expired", () => adapter.desktopReclaim(state.decoder, 500));
        expired(adapter, state.attempt);
        fails("browser_connection_cancelled", () => adapter.receiveControl(
            state.attempt, observationChallenge(101, 9000000), 501));
        dispose(adapter, state);
    }));

    test("actual WASM rejects foreign pre-draw identities before their clock can fence a live owner", () => withAdapter((adapter) => {
        const state = decoded(adapter);
        fails("browser_media_record_invalid",
            () => adapter.desktopCanPresent(state.decoder + 1n, state.callback, 999999));
        fails("browser_media_record_invalid",
            () => adapter.desktopCanPresent(state.decoder, state.callback + 1n, 999999));
        assert.equal(adapter.desktopCanPresent(state.decoder, state.callback, 22), true);
        assert.equal(JSON.parse(adapter.snapshot()).attempt, state.attempt);
        adapter.disconnect(state.attempt);
        dispose(adapter, state, 23);
    }));

    test("actual WASM preserves late newest-frame presentation without granting freshness", () => withAdapter((adapter) => {
        const state = decoded(adapter);
        assert.equal(adapter.desktopCanPresent(state.decoder, state.callback, 100), true);
        adapter.desktopPresented(state.decoder, state.callback, 100, true);
        assert.equal(noAuthority(adapter).attempt, state.attempt);
        adapter.disconnect(state.attempt);
        dispose(adapter, state, 101);
    }));

    test("actual WASM hidden WSS observation is terminal and late native callbacks retain cleanup custody", () => withAdapter((adapter) => {
        const state = pendingOutput(adapter);
        adapter.lifecycle(state.attempt, "hidden", 21);
        const snapshot = noAuthority(adapter);
        assert.equal(snapshot.state_label, "closed");
        assert.equal(snapshot.attempt, null);
        fails("browser_connection_cancelled", () => adapter.lifecycle(state.attempt, "visible", 22));
        const receipt = JSON.parse(adapter.desktopOutput(state.decoder, state.callback, 23));
        assert.equal(receipt.canPresent, false);
        assert.equal(receipt.firstDecoded, false);
        assert.equal(media(adapter).inflightFrames, 1);
        dispose(adapter, state, 24);
        const replacement = adapter.begin("observer", 25);
        assert.notEqual(replacement, state.attempt);
        adapter.disconnect(replacement);
    }));

    test("production player with actual WASM never draws an output whose observation expired before animation", async () => {
        const fs = require("node:fs");
        const path = require("node:path");
        const vm = require("node:vm");
        const { nextTurn } = require("../../../web/tests/browser_fixture.cjs");
        const adapter = newAdapter();
        const { attempt } = openedDesktop(adapter, true, { observationUntil: 500000 });
        const decoders = [], animations = [], failures = [];
        let now = 11, draws = 0, closes = 0, presentations = 0;
        const window = {
            performance: { now: () => now },
            VideoDecoder: class {
                static isConfigSupported() { return Promise.resolve({ supported: true }); }
                constructor(callbacks) {
                    this.callbacks = callbacks; this.state = "unconfigured";
                    this.decodeQueueSize = 0; this.chunks = []; decoders.push(this);
                }
                configure() { this.state = "configured"; }
                decode(chunk) { this.chunks.push(chunk); }
                close() { this.state = "closed"; }
            },
            EncodedVideoChunk: class { constructor(value) { Object.assign(this, value); } },
            requestAnimationFrame(callback) { animations.push(callback); return animations.length; },
            cancelAnimationFrame() {},
        };
        vm.runInNewContext(fs.readFileSync(path.join(__dirname, "../../../web/hevc_probe.js"), "utf8"), {
            window, document: { hidden: false }, ArrayBuffer, Uint8Array,
        });
        const mediaOwner = {
            maxConfigurationBytes: () => 65536,
            prepareConfiguration: () => adapter.prepareDesktopConfiguration(),
            decoderConfigured: (decoder) => adapter.desktopConfigured(decoder, now),
            output: (decoder, callback) => adapter.desktopOutput(decoder, callback, now),
            canPresent: (decoder, callback, time) => adapter.desktopCanPresent(decoder, callback, time),
            presented: (decoder, callback, time, visible) => {
                presentations++; return adapter.desktopPresented(decoder, callback, time, visible);
            },
            frameClosed: (decoder, callback) => adapter.desktopFrameClosed(decoder, callback, now),
            decoderClosed: (decoder) => adapter.desktopDecoderClosed(decoder),
            reclaim: (decoder) => adapter.desktopReclaim(decoder, now),
            retire: () => adapter.desktopRetire(),
            quarantine: () => adapter.desktopQuarantine(),
            snapshot: () => adapter.desktopSnapshot(),
        };
        const player = new window.FrankenHevc.WebCodecsHevcPlayer({
            getContext: () => ({ drawImage() { draws++; } }),
        }, { onDecoderReclaimed: (reason) => failures.push(reason) }, mediaOwner, { nowMs: () => now });
        try {
            const parameters = JSON.parse(adapter.configurationParameters());
            parameters.hvcc = Uint8Array.from(parameters.hvcc);
            assert.equal((await player.configure(parameters)).supported, true);
            assert.equal(kind(adapter.takeVideoFeedback(attempt, now)), 0x31);
            receivePicture(adapter, attempt);
            now = 20.2;
            assert.equal(player.submitPreparedChunk(adapter.takeVideoChunk(attempt, now)).admitted, true);
            now = 21;
            const native = decoders[0];
            native.callbacks.output({ timestamp: native.chunks[0].timestamp, close() { closes++; } });
            assert.equal(animations.length, 1);
            now = 500;
            animations.shift()();
            await nextTurn();
            assert.equal(draws, 0);
            assert.equal(presentations, 0);
            assert.equal(closes, 1);
            assert.equal(failures.at(-1), "browser_observation_expired");
            assert.equal(noAuthority(adapter).attempt, null);
            assert.equal(player.reset(), true);
            assert.equal(media(adapter).retainedDecoders, 0);
            assert.equal(media(adapter).inflightFrames, 0);
        } finally {
            if (JSON.parse(adapter.snapshot()).attempt === attempt) adapter.disconnect(attempt);
            player.reset();
            adapter.free();
        }
    });
};
