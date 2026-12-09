"use strict";

// Executes the real compiled Rust exports through wasm-bindgen's --target web
// glue. Browser/tailnet/decoder I/O is not supplied or qualified by this test.
// Run after building the package, with FR_WEB_WASM_PACKAGE set to its directory.
const assert = require("node:assert/strict");
const fs = require("node:fs/promises");
const path = require("node:path");
const { pathToFileURL } = require("node:url");
const { before, test } = require("node:test");

let bindings;
let rawExports;

before(async () => {
    const directory = process.env.FR_WEB_WASM_PACKAGE;
    assert.ok(directory, "FR_WEB_WASM_PACKAGE must name an actual generated web package");
    bindings = await import(pathToFileURL(path.resolve(directory, "fr_web.js")).href);
    const bytes = await fs.readFile(path.join(directory, "fr_web_bg.wasm"));
    assert.equal(WebAssembly.validate(bytes), true);
    rawExports = await bindings.default({ module_or_path: bytes });
});

function withAdapter(run) {
    const adapter = new bindings.BrowserAdapter();
    try { return run(adapter); }
    finally { adapter.free(); }
}

function bootstrap(role = "observer", overrides = {}) {
    return JSON.stringify({
        nonce_hex: "a5".repeat(32),
        expires_in_ms: 15_000,
        transport_profile: "wss_degraded_tcp_hol_dedicated",
        profile_id: 3,
        profile_version: 0,
        role,
        desktop_available: true, // Synthetic positive capability, not the current host.
        ...overrides,
    });
}

function awaitingHost(adapter, now = 10) {
    const attempt = adapter.begin("observer", now);
    adapter.acceptBootstrap(attempt, bootstrap(), now + 1);
    adapter.clientHello(attempt, now + 2);
    return attempt;
}

function fails(code, run) {
    assert.throws(run, (error) => {
        assert.equal(typeof error, "string");
        assert.equal(error, code);
        assert.ok(error.length < 64);
        return true;
    });
}

function noAuthority(adapter) {
    const snapshot = JSON.parse(adapter.snapshot());
    assert.equal(snapshot.view_fresh, false);
    assert.equal(snapshot.can_request_control, false);
    assert.equal(snapshot.is_controlling, false);
    return snapshot;
}

// Independently written from PROTOCOL_BROWSER_BOOTSTRAP.md / the shared limits,
// not an invocation of the encoder under test. The only role-dependent byte is
// the fixed offer-role field at offset 33. These are test fixtures, not JS wire
// implementation for the application.
const OBSERVER_HELLO = Buffer.from((`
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

// PROTOCOL_REFUSAL.md's 28-byte, zero-bound record, required capability reason 4.
const REQUIRED_CAPABILITY = Buffer.from(
    "46524430000000040000000000000004000000000000000000040000", "hex");

// Independent admitted-host fixtures. These exercise the actual Rust wire,
// receiver, HEVC guard, clock and native-custody owners; the explicit callbacks
// below simulate native decoder/compositor completion, not browser support.
const { HVCC, PICTURE } = require("../../../web/tests/media_fixture.cjs");
const displayFixture = require("../../../web/tests/display_fixture.cjs");
const cursorFixture = require("../../../web/tests/cursor_fixture.cjs");
const scalar = (value, size) => {
    const bytes = Buffer.alloc(size);
    if (size === 16) bytes.writeBigUInt64BE(BigInt(value), 8);
    else if (size === 8) bytes.writeBigUInt64BE(BigInt(value));
    else bytes.writeUIntBE(value, 0, size);
    return bytes;
};
const u32 = (value) => scalar(value, 4);
const u64 = (value) => scalar(value, 8);
const identities = Buffer.concat([11, 12, 13].map((value) => scalar(value, 16)));
const mediaTuple = Buffer.concat([identities, scalar(21, 16), Buffer.alloc(32)]);
const mediaDescriptor = Buffer.concat([u32(19), mediaTuple, Buffer.from([3, 1])]);
const grant = Buffer.concat([
    mediaDescriptor, Buffer.alloc(32, 42), u64(500000), u64(2097152), u32(4), u64(8),
]);
function record(kind, binding, payload) {
    const header = Buffer.alloc(24);
    header.write("FRD0");
    header.writeUInt16BE(kind, 6);
    header.writeUInt32BE(payload.length, 12);
    header.writeUInt32BE(binding, 16);
    return Buffer.concat([header, payload]);
}
function kind(bytes) { return Buffer.from(bytes).readUInt16BE(6); }
function approvalCapabilities(required = true) {
    const payload = Buffer.concat([OBSERVER_HELLO.subarray(24, -33), Buffer.from([0])]);
    const name = Buffer.from("browser-local-approval");
    const offset = payload.indexOf(name);
    assert.equal(offset, 76, "the independent offer golden names the approval capability");
    payload[offset + name.length + 2] = required ? 1 : 0;
    return record(2, 0, payload);
}
function approvalNotice(request = 13, deadline = 1, role = 0) {
    return record(0x10, 0, Buffer.concat([scalar(request, 16), u64(deadline), Buffer.from([role])]));
}
function selectApproval(adapter, start = 100, required = true) {
    const attempt = awaitingHost(adapter, start);
    adapter.receiveControl(attempt, approvalCapabilities(required), start + 3);
    const selected = Buffer.from(adapter.takeControl(attempt, start + 4));
    assert.equal(kind(selected), 3);
    adapter.controlQueued(attempt, start + 5);
    return { attempt, selected };
}
function approvalOpened(selected, request = 13, observationUntil = 3100000) {
    return record(0x11, 0, Buffer.concat([
        scalar(11, 16), scalar(12, 16), scalar(request, 16), u32(7),
        Buffer.from([0, 0, 0, 0, 0, 0, 1, 0]), selected.subarray(24), u64(observationUntil),
    ]));
}
function openedDesktop(adapter, synchronize = true, displayOptions = {}) {
    const { legacy = false, cursor = true, recovery = true, displays = [displayFixture.FIRST], index = 0,
        observationUntil = 3005000, picture = null, start = 0, maxDimension = null } = displayOptions;
    const at = (value) => start + value;
    const attempt = adapter.begin("observer", at(1));
    if (picture) adapter.requestPicture(attempt, picture.width, picture.height, at(1));
    adapter.acceptBootstrap(attempt, bootstrap(), at(2));
    adapter.clientHello(attempt, at(3));
    let capabilities = displayFixture.capabilities(OBSERVER_HELLO, { legacy, cursor, recovery });
    if (picture) capabilities = withPictureCapabilities(capabilities);
    if (maxDimension !== null) {
        capabilities = Buffer.from(capabilities);
        assert.equal(capabilities.readUInt32BE(46), 8192);
        capabilities.writeUInt32BE(maxDimension, 46);
    }
    adapter.receiveControl(attempt, capabilities, at(4));
    const selected = adapter.takeControl(attempt, at(4.1));
    assert.equal(kind(selected), 3);
    adapter.controlQueued(attempt, at(4.2));
    adapter.receiveControl(attempt, record(0x11, 0, Buffer.concat([
        identities, u32(7), Buffer.from([0, 0, 0, 0, 0, 0, 1, 0]),
        Buffer.from(selected).subarray(24), u64(observationUntil),
    ])), at(5));
    assert.equal(kind(adapter.takeControl(attempt, at(5.1))), 0x1c);
    adapter.controlQueued(attempt, at(5.2));
    const probe = Buffer.from(adapter.takeControl(attempt, at(5.3)));
    assert.equal(kind(probe), 0x84);
    adapter.controlQueued(attempt, at(5.4));
    const clockReply = record(0x85, 7, Buffer.concat([probe.subarray(24), u64(start * 1000 + 5400)]));
    if (synchronize) adapter.receiveControl(attempt, clockReply, at(5.5));
    if (!legacy) {
        adapter.receiveControl(attempt, displayFixture.catalog(displays), at(5.6));
        if (displays.length > 1) adapter.selectDisplay(attempt, index, at(5.65));
        assert.deepEqual(Buffer.from(adapter.takeControl(attempt, at(5.7))), displayFixture.selection(displays[index]));
        adapter.controlQueued(attempt, at(5.8));
    }
    adapter.receiveControl(attempt, record(0x1b, 7, mediaDescriptor), at(6));
    assert.equal(kind(adapter.takeControl(attempt, at(6.1))), 0x1c);
    adapter.controlQueued(attempt, at(6.2));
    adapter.receiveControl(attempt, record(0x18, 7, grant), at(7));
    assert.equal(adapter.needsVideo(), true);
    assert.equal(kind(adapter.videoAttach(attempt, at(8))), 0x19);
    adapter.receiveVideo(attempt, record(0x1a, 19, grant), at(9));
    const codec = Buffer.from("hev1.1.6.L60.90");
    adapter.receiveVideo(attempt, record(0x30, 19, Buffer.concat([
        mediaTuple, ...[320, 240, 320, 240].map(u32), scalar(30, 2),
        Buffer.from([1, 1, 1, 0, 4]), u32(codec.length), codec, u32(HVCC.length), HVCC,
    ])), at(10));
    return { attempt, clockReply };
}
function configuredDesktop(adapter, displayOptions) {
    const { attempt } = openedDesktop(adapter, true, displayOptions);
    assert.equal(adapter.configurationReady(), true);
    const prepared = JSON.parse(adapter.prepareDesktopConfiguration());
    assert.equal(prepared.codec, "hvc1.1.6.L60.90");
    const decoder = BigInt(prepared.decoder);
    const configuredAt = (displayOptions?.start ?? 0) + 11;
    adapter.desktopConfigured(decoder, configuredAt);
    assert.equal(kind(adapter.takeVideoFeedback(attempt, configuredAt)), 0x31);
    return { attempt, decoder };
}
function descriptor(frame, capture = 20000, reference = null) {
    return Buffer.concat([
        u64(frame), u32(PICTURE.length), u32(65536 - 73), u64(capture),
        Buffer.from([reference === null ? 0 : 1]), ...(reference === null ? [] : [u64(reference)]),
    ]);
}
function progress(frame, capture = 20000, observed = capture, source = 1, reference = null) {
    return record(0x37, 19, Buffer.concat([
        descriptor(frame, capture, reference), u64(observed), Buffer.from([source, 1]),
    ]));
}
function receivePicture(adapter, attempt, frame = 1, now = 20, recovery = true) {
    const capture = now * 1000;
    adapter.receiveVideo(attempt, progress(frame, capture), now);
    const payload = recovery ? [
        u64(frame), u32(PICTURE.length), u32(0), u64(capture), u32(PICTURE.length), PICTURE,
    ] : [
        u64(frame), u32(PICTURE.length), u32(0), u32(0), u32(1), u32(65536 - 73),
        u64(capture), Buffer.from([0]), u32(PICTURE.length), PICTURE,
    ];
    adapter.receiveVideo(attempt, record(recovery ? 0x32 : 0x34, 19, Buffer.concat(payload)), now + 0.1);
}
function takePicture(adapter, attempt, now) {
    const chunk = adapter.takeVideoChunk(attempt, now);
    assert.ok(chunk);
    const callback = BigInt(chunk.timestamp());
    assert.deepEqual(Buffer.from(chunk.takeBytes()), PICTURE.subarray(PICTURE.length - 20));
    chunk.free();
    return callback;
}
function pressure(adapter, attempt, now) {
    const bytes = Buffer.from(adapter.takeControl(attempt, now));
    assert.equal(kind(bytes), 0x81);
    adapter.controlQueued(attempt, now);
    assert.equal(bytes.readUInt32BE(16), 7);
    assert.equal(bytes.readUInt32BE(72), 19);
    assert.equal(bytes.readBigUInt64BE(78), 8n);
    return {
        bytes: bytes.readBigUInt64BE(86), frames: bytes.readBigUInt64BE(94),
        queuedBytes: bytes.readBigUInt64BE(103), queuedFrames: bytes.readUInt32BE(111),
    };
}
const FRAME_CHARGE = BigInt(3 * PICTURE.length + 4096);

function observationChallenge(nonce, until) {
    return record(0x15, 7, Buffer.concat([scalar(13, 16), Buffer.from([0, 0]), scalar(nonce, 16), u64(until)]));
}

// The real host issues at most one challenge, consumes its matching response,
// and only then issues the next. Clock replies and native media are independent
// facts, so prolonged fixtures must explicitly renew observation as well.
function renewObservation(adapter, attempt, now, nonce = Math.trunc(now) + 1, until = (now + 3000) * 1000) {
    adapter.receiveControl(attempt, observationChallenge(nonce, until), now);
    let response = false;
    for (let i = 0; i < 8; i++) {
        const next = adapter.takeControl(attempt, now);
        if (!next) break;
        const bytes = Buffer.from(next);
        adapter.controlQueued(attempt, now);
        if (kind(bytes) === 0x16) response = true;
        else if (kind(bytes) === 0x84) {
            adapter.receiveControl(attempt, displayFixture.clockReply(bytes, now * 1000), now);
        } else assert.fail("unexpected independent control record in observation fixture");
    }
    assert.equal(response, true);
}


function withViewingCursor(run, options) {
    return withAdapter((adapter) => {
        const { attempt, decoder } = configuredDesktop(adapter, options);
        receivePicture(adapter, attempt);
        const callback = takePicture(adapter, attempt, 20.2);
        adapter.desktopOutput(decoder, callback, 21);
        adapter.desktopPresented(decoder, callback, 22, true);
        try { return run(adapter, attempt, decoder); }
        finally {
            if (JSON.parse(adapter.snapshot()).attempt === attempt) adapter.disconnect(attempt);
            adapter.desktopFrameClosed(decoder, callback, 10001);
            adapter.desktopDecoderClosed(decoder);
        }
    });
}
function cursorAck(adapter, attempt, sequence, now) {
    const bytes = adapter.takeControl(attempt, now);
    assert.deepEqual(Buffer.from(bytes), cursorFixture.ack(sequence));
    adapter.controlQueued(attempt, now);
}

test("actual WASM accepts bounded cursor shapes above 4KiB, uses capture-relative pixels and only returns consumption ACKs", () => withViewingCursor((adapter, attempt) => {
    const before = JSON.parse(adapter.desktopSnapshot());
    const shape = cursorFixture.shape();
    assert.ok(shape.length > 4096 && shape.length < 65536);
    adapter.receiveControl(attempt, shape, 23);
    assert.equal(adapter.cursorSnapshot(attempt, 23), "null", "a shape alone is not a position");
    adapter.receiveControl(attempt, cursorFixture.position(), 24);
    const cursor = JSON.parse(adapter.cursorSnapshot(attempt, 24));
    assert.deepEqual(cursor, {
        revision: 2, shapeId: 1, width: 32, height: 32, hotspotX: 2, hotspotY: 3, scale1000: 1000,
        x: 10, y: 20, displayWidth: 320, displayHeight: 240, fallback: false,
    });
    assert.deepEqual(Buffer.from(adapter.cursorPixels(attempt, cursor.revision, 24)), Buffer.alloc(4096, 128));
    assert.equal(adapter.cursorPixels(attempt, cursor.revision + 1, 24).length, 0);
    cursorAck(adapter, attempt, 1, 24);
    assert.equal(adapter.takeControl(attempt, 24), undefined, "no media pressure or presentation receipt was manufactured");
    assert.deepEqual(JSON.parse(adapter.desktopSnapshot()), before, "cursor custody never releases a VideoFrame reservation");
    assert.equal(JSON.parse(adapter.snapshot()).can_request_control, false);
    assert.equal(JSON.parse(adapter.snapshot()).is_controlling, false);
}, { displays: [{ ...displayFixture.FIRST, x: -320, y: 120 }] }));

test("actual WASM resolves missing shapes to a bounded fallback and suppresses host-composited, hidden, locked and outside cursors", () => withViewingCursor((adapter, attempt) => {
    adapter.receiveControl(attempt, cursorFixture.position({ shapeId: 5 }), 23);
    let snapshot = JSON.parse(adapter.cursorSnapshot(attempt, 23));
    assert.equal(snapshot.fallback, true);
    assert.equal(snapshot.shapeId, 0);
    assert.equal(adapter.cursorPixels(attempt, snapshot.revision, 23).length, 7 * 7 * 4);
    cursorAck(adapter, attempt, 1, 23);
    adapter.receiveControl(attempt, cursorFixture.shape({ shapeId: 5 }), 24);
    snapshot = JSON.parse(adapter.cursorSnapshot(attempt, 24));
    assert.equal(snapshot.fallback, false, "late reliable shape resolves the original live position");
    assert.equal(snapshot.shapeId, 5);
    adapter.receiveControl(attempt, cursorFixture.shape({ shapeId: 5, flags: 3 }), 25);
    assert.equal(adapter.cursorSnapshot(attempt, 25), "null", "host-composited pixels have one rendering owner");
    adapter.receiveControl(attempt, cursorFixture.shape({ shapeId: 5 }), 26);
    for (const [index, change] of [{ flags: 0 }, { flags: 3 }, { x: -1 }, { y: 240 }].entries()) {
        const sequence = index + 2, now = 27 + index;
        adapter.receiveControl(attempt, cursorFixture.position({ shapeId: 5, sequence, ...change }), now);
        assert.equal(adapter.cursorSnapshot(attempt, now), "null");
        cursorAck(adapter, attempt, sequence, now);
    }
}));

test("actual WASM discards cursor observations on focus loss and returning focus or newer video cannot revive the same sample", () => withViewingCursor((adapter, attempt, decoder) => {
    adapter.receiveControl(attempt, cursorFixture.position(), 23);
    cursorAck(adapter, attempt, 1, 23);
    assert.notEqual(adapter.cursorSnapshot(attempt, 23), "null");
    adapter.lifecycle(attempt, "focus_lost", 24);
    assert.equal(adapter.cursorSnapshot(attempt, 24), "null");
    adapter.lifecycle(attempt, "focus_gained", 25);
    assert.equal(adapter.cursorSnapshot(attempt, 25), "null");
    receivePicture(adapter, attempt, 2, 30, false);
    const callback = takePicture(adapter, attempt, 30.2);
    adapter.desktopOutput(decoder, callback, 31);
    adapter.desktopPresented(decoder, callback, 32, true);
    try {
        assert.equal(JSON.parse(adapter.snapshot()).view_fresh, true);
        adapter.receiveControl(attempt, cursorFixture.position({ sequence: 2 }), 33);
        cursorAck(adapter, attempt, 2, 33);
        assert.equal(adapter.cursorSnapshot(attempt, 33), "null", "a greater sequence cannot revive the retired host sample");
        assert.equal(adapter.cursorPixels(attempt, 1, 33).length, 0);
        adapter.receiveControl(attempt, cursorFixture.position({ sequence: 3, sampled: 33000 }), 34);
        cursorAck(adapter, attempt, 3, 34);
        assert.notEqual(adapter.cursorSnapshot(attempt, 34), "null", "a new observation on a fresh original view is eligible");
        assert.equal(JSON.parse(adapter.snapshot()).is_controlling, false);
    } finally {
        adapter.desktopFrameClosed(decoder, callback, 35);
    }
}));

test("actual WASM never refreshes cursor age from receipt, repeated motion, or clock updates", () => withViewingCursor((adapter, attempt) => {
    adapter.receiveControl(attempt, cursorFixture.position(), 23);
    cursorAck(adapter, attempt, 1, 23);
    // Keep the original displayed source freshly observed without new pixels.
    for (let now = 200; now <= 1000; now += 200) {
        adapter.receiveVideo(attempt, progress(1, 20000, now * 1000, 2), now);
        assert.notEqual(adapter.cursorSnapshot(attempt, now), "null");
    }
    // The same original host sample with a higher sequence has no new age.
    adapter.receiveVideo(attempt, progress(1, 20000, 1200000, 2), 1200);
    adapter.receiveControl(attempt, cursorFixture.position({ sequence: 2 }), 1200.1);
    // Clock probes keep priority ahead of the single separate cursor ACK.
    const probe = Buffer.from(adapter.takeControl(attempt, 1200.1));
    assert.equal(kind(probe), 0x84);
    adapter.controlQueued(attempt, 1200.1);
    adapter.receiveControl(attempt, displayFixture.clockReply(probe, 1200100), 1200.2);
    cursorAck(adapter, attempt, 2, 1200.2);
    adapter.receiveVideo(attempt, progress(1, 20000, 1400000, 2), 1400);
    adapter.receiveVideo(attempt, progress(1, 20000, 1525000, 2), 1525);
    assert.equal(JSON.parse(adapter.snapshot()).view_fresh, true);
    assert.equal(adapter.cursorSnapshot(attempt, 1525), "null", "original sample+1.5s has expired despite fresh video and clock");
    adapter.receiveControl(attempt, cursorFixture.position({ sequence: 3 }), 1526);
    cursorAck(adapter, attempt, 3, 1526);
    assert.equal(adapter.cursorSnapshot(attempt, 1526), "null", "even a later sequence cannot make the old sample fresh");
    adapter.receiveControl(attempt, cursorFixture.position({ sequence: 4, sampled: 1526000 }), 1527);
    cursorAck(adapter, attempt, 4, 1527);
    assert.notEqual(adapter.cursorSnapshot(attempt, 1527), "null", "a newly sampled observation may draw on the original fresh view");
}));

test("actual WASM consumes but never draws future-dated cursor samples", () => withViewingCursor((adapter, attempt) => {
    adapter.receiveControl(attempt, cursorFixture.position({ sampled: 2000000 }), 23);
    cursorAck(adapter, attempt, 1, 23);
    assert.equal(adapter.cursorSnapshot(attempt, 23), "null");
    adapter.receiveVideo(attempt, progress(1, 20000, 2100000, 2), 2100);
    assert.equal(adapter.cursorSnapshot(attempt, 2100), "null", "a discarded future sample cannot become visible later");
}));

test("actual WASM refuses foreign media views, replayed sequences, malformed positions and unselected cursor capability", () => {
    const bad = [
        cursorFixture.position({ binding: { media: 20 } }),
        cursorFixture.position({ binding: { boot: 90 } }),
        cursorFixture.position({ binding: { display: 22 } }),
        cursorFixture.position({ binding: { viewport: 1 } }),
        cursorFixture.position({ geometry: 1 }),
    ];
    for (const bytes of bad) withViewingCursor((adapter, attempt) => {
        fails("browser_media_record_invalid", () => adapter.receiveControl(attempt, bytes, 23));
        noAuthority(adapter);
    });
    withViewingCursor((adapter, attempt) => {
        const trailing = Buffer.concat([cursorFixture.position(), Buffer.from([0])]);
        fails("browser_control_record_invalid", () => adapter.receiveControl(attempt, trailing, 23));
        noAuthority(adapter);
    });
    withViewingCursor((adapter, attempt) => {
        adapter.receiveControl(attempt, cursorFixture.position(), 23);
        cursorAck(adapter, attempt, 1, 23);
        fails("browser_media_record_invalid", () => adapter.receiveControl(attempt, cursorFixture.position(), 24));
        noAuthority(adapter);
    });
    for (const options of [{ cursor: false }, { legacy: true }]) withViewingCursor((adapter, attempt) => {
        fails("browser_control_record_unsupported", () => adapter.receiveControl(attempt, cursorFixture.position(), 23));
        noAuthority(adapter);
    }, options);
});

test("late cursor callbacks cannot advance time or touch a replacement Rust attempt", () => withAdapter((adapter) => {
    const old = awaitingHost(adapter);
    adapter.disconnect(old);
    const active = adapter.begin("observer", 100);
    fails("browser_connection_cancelled", () => adapter.cursorSnapshot(old, Number.NaN));
    fails("browser_connection_cancelled", () => adapter.cursorPixels(old, 1, Number.MAX_SAFE_INTEGER));
    adapter.acceptBootstrap(active, bootstrap(), 101);
    assert.deepEqual(Buffer.from(adapter.clientHello(active, 102)), OBSERVER_HELLO);
    assert.equal(JSON.parse(adapter.snapshot()).attempt, active);
    adapter.disconnect(active);
}));

function openedForSelection(adapter, { start = 100, approval = false, legacy = false, queued = true } = {}) {
    const attempt = awaitingHost(adapter, start);
    adapter.receiveControl(attempt, displayFixture.capabilities(OBSERVER_HELLO, { approval, legacy }), start + 3);
    const selected = Buffer.from(adapter.takeControl(attempt, start + 4));
    adapter.controlQueued(attempt, start + 5);
    if (approval) adapter.receiveControl(attempt, approvalNotice(), start + 6);
    adapter.receiveControl(attempt, approvalOpened(selected), start + 7);
    assert.equal(kind(adapter.takeControl(attempt, start + 8)), 0x1c);
    if (queued) {
        adapter.controlQueued(attempt, start + 9);
        assert.equal(kind(adapter.takeControl(attempt, start + 10)), 0x84);
        adapter.controlQueued(attempt, start + 11);
    }
    return attempt;
}

// Add the optional canonical capability independently of the encoder under test.
function withPictureCapabilities(capabilities) {
    const payload = Buffer.from(capabilities).subarray(24);
    const name = Buffer.from("scaled-picture");
    const extended = Buffer.concat([
        payload.subarray(0, -1), u32(name.length), name, scalar(1, 2), Buffer.from([0, 0]),
    ]);
    extended.writeUInt32BE(payload.readUInt32BE(43) + 1, 43);
    return record(2, 0, extended);
}

test("actual WASM admits a scaled HEVC picture while retaining the full large-display geometry", () => withAdapter((adapter) => {
    // 4096*3072 stays inside the browser's unchanged 16,777,216-pixel catalog
    // ceiling. Its canonical 320*240 output uses the real checked hvcC fixture.
    const display = { handle: 21, geometry: 0, x: -4096, y: 0, width: 4096, height: 3072 };
    const picture = { width: 320, height: 240 };
    const { attempt } = openedDesktop(adapter, true, { displays: [display], picture });
    assert.equal(adapter.configurationReady(), true);
    const snapshot = noAuthority(adapter);
    assert.deepEqual(snapshot.requested_picture, picture);
    assert.deepEqual(snapshot.picture, {
        display_width: 4096, display_height: 3072, width: 320, height: 240,
    });
    assert.equal(JSON.parse(adapter.desktopSnapshot()).retainedDecoders, 0);
    const configuration = JSON.parse(adapter.configurationParameters());
    const prepared = JSON.parse(adapter.prepareDesktopConfiguration());
    for (const value of [configuration, prepared]) {
        assert.equal(value.displayWidth, 4096);
        assert.equal(value.displayHeight, 3072);
        assert.equal(value.cropWidth, 320);
        assert.equal(value.cropHeight, 240);
    }
    const decoder = BigInt(prepared.decoder);
    adapter.desktopConfigured(decoder, 11);
    assert.equal(kind(adapter.takeVideoFeedback(attempt, 11)), 0x31);
    receivePicture(adapter, attempt);
    const callback = takePicture(adapter, attempt, 20.2);
    const output = JSON.parse(adapter.desktopOutput(decoder, callback, 21));
    assert.equal(output.canPresent, true);
    adapter.desktopPresented(decoder, callback, 22, true);
    assert.equal(JSON.parse(adapter.snapshot()).state_label, "viewing");
    adapter.desktopFrameClosed(decoder, callback, 23);
    assert.equal(pressure(adapter, attempt, 23).frames, 1n);
    adapter.disconnect(attempt);
    adapter.desktopDecoderClosed(decoder);
    assert.equal(JSON.parse(adapter.desktopSnapshot()).retainedDecoders, 0);
    assert.equal(JSON.parse(adapter.snapshot()).picture, null);
}));

test("actual WASM refuses a valid HEVC picture with dimensions different from the original negotiated fit", () => withAdapter((adapter) => {
    const display = { handle: 21, geometry: 0, x: 0, y: 0, width: 4096, height: 3072 };
    fails("browser_picture_invalid", () => openedDesktop(adapter, true, {
        displays: [display], picture: { width: 640, height: 480 },
    }));
    const snapshot = noAuthority(adapter);
    assert.equal(snapshot.state_label, "refused");
    assert.equal(snapshot.picture, null);
    assert.equal(JSON.parse(adapter.desktopSnapshot()).retainedDecoders, 0);
    assert.equal(JSON.parse(adapter.desktopSnapshot()).inflightFrames, 0);
}));

test("actual WASM selects a nondefault display and admits its real HEVC picture through native custody", () => withAdapter((adapter) => {
    const { attempt, decoder } = configuredDesktop(adapter, {
        displays: [displayFixture.SECOND, displayFixture.FIRST], index: 1,
    });
    receivePicture(adapter, attempt);
    const callback = takePicture(adapter, attempt, 20.2);
    const output = JSON.parse(adapter.desktopOutput(decoder, callback, 21));
    assert.equal(output.canPresent, true);
    assert.equal(output.firstDecoded, true);
    adapter.desktopPresented(decoder, callback, 22, true);
    assert.equal(JSON.parse(adapter.snapshot()).state_label, "viewing");
    assert.equal(JSON.parse(adapter.snapshot()).can_request_control, false);
    assert.equal(JSON.parse(adapter.snapshot()).display_catalog, null);
    const released = JSON.parse(adapter.desktopFrameClosed(decoder, callback, 23));
    assert.equal(BigInt(released.releasedBytes), FRAME_CHARGE);
    assert.equal(pressure(adapter, attempt, 23).frames, 1n);
    adapter.disconnect(attempt);
    adapter.desktopDecoderClosed(decoder);
    assert.equal(JSON.parse(adapter.desktopSnapshot()).retainedDecoders, 0);
}));

test("actual WASM projects bounded display rows and emits only the original full-display choice", () => withAdapter((adapter) => {
    const attempt = openedForSelection(adapter);
    adapter.receiveControl(attempt, displayFixture.catalog(), 112);
    const snapshot = noAuthority(adapter);
    assert.equal(snapshot.state_label, "awaiting_display");
    assert.deepEqual(snapshot.display_catalog, { revision: "31", displays: [
        { index: 0, width: 320, height: 240, x: 0, y: 0 },
        { index: 1, width: 640, height: 480, x: -640, y: 0 },
    ] });
    assert.equal(adapter.needsVideo(), false);
    assert.equal(adapter.takeControl(attempt, 113), undefined);
    adapter.selectDisplay(attempt, 1, 114);
    assert.deepEqual(Buffer.from(adapter.takeControl(attempt, 115)), displayFixture.selection(displayFixture.SECOND));
    adapter.controlQueued(attempt, 116);
    assert.equal(noAuthority(adapter).state_label, "awaiting_media");
    assert.equal(JSON.parse(adapter.snapshot()).display_catalog, null);
}));

test("actual WASM auto-selects one display and refuses an empty approved catalog", () => {
    withAdapter((adapter) => {
        const attempt = openedForSelection(adapter);
        adapter.receiveControl(attempt, displayFixture.catalog([displayFixture.FIRST]), 112);
        assert.equal(noAuthority(adapter).state_label, "awaiting_media");
        assert.deepEqual(Buffer.from(adapter.takeControl(attempt, 113)), displayFixture.selection());
        adapter.controlQueued(attempt, 114);
    });
    withAdapter((adapter) => {
        const attempt = openedForSelection(adapter);
        fails("browser_no_displays", () => adapter.receiveControl(attempt, displayFixture.catalog([]), 112));
        assert.equal(noAuthority(adapter).attempt, null);
    });
});

test("actual WASM rejects premature, unnegotiated, foreign and replacement display catalogs", () => {
    withAdapter((adapter) => {
        const { attempt } = selectApproval(adapter);
        adapter.receiveControl(attempt, approvalNotice(), 106);
        fails("browser_control_record_invalid", () => adapter.receiveControl(attempt, displayFixture.catalog(), 107));
        assert.equal(noAuthority(adapter).attempt, null);
    });
    for (const options of [{ queued: false }, { legacy: true }]) withAdapter((adapter) => {
        const attempt = openedForSelection(adapter, options);
        fails("browser_display_selection_invalid", () => adapter.receiveControl(attempt, displayFixture.catalog(), 112));
        noAuthority(adapter);
    });
    withAdapter((adapter) => {
        const attempt = openedForSelection(adapter);
        fails("browser_display_selection_invalid", () => adapter.receiveControl(attempt,
            displayFixture.catalog(undefined, { session: 14 }), 112));
    });
    for (const revision of [31, 32]) withAdapter((adapter) => {
        const attempt = openedForSelection(adapter);
        adapter.receiveControl(attempt, displayFixture.catalog(), 112);
        fails("browser_display_selection_invalid", () => adapter.receiveControl(attempt,
            displayFixture.catalog(undefined, { revision }), 113));
        assert.equal(noAuthority(adapter).display_catalog, null);
    });
});

test("actual WASM rejects invalid or replayed row choices and fences stale callbacks", () => {
    for (const index of [NaN, Infinity, -1, -0, 0.5, 2, 8, Number.MAX_VALUE]) withAdapter((adapter) => {
        const attempt = openedForSelection(adapter);
        adapter.receiveControl(attempt, displayFixture.catalog(), 112);
        fails("browser_display_selection_invalid", () => adapter.selectDisplay(attempt, index, 113));
        assert.equal(noAuthority(adapter).attempt, null);
    });
    withAdapter((adapter) => {
        const attempt = openedForSelection(adapter);
        adapter.receiveControl(attempt, displayFixture.catalog(), 112);
        adapter.selectDisplay(attempt, 0, 113);
        fails("browser_display_selection_invalid", () => adapter.selectDisplay(attempt, 1, 114));
    });
    withAdapter((adapter) => {
        const attempt = openedForSelection(adapter);
        adapter.receiveControl(attempt, displayFixture.catalog(), 112);
        adapter.lifecycle(attempt, "pagehide", 113);
        const replacement = adapter.begin("observer", 114);
        const before = adapter.snapshot();
        fails("browser_connection_cancelled", () => adapter.selectDisplay(attempt, NaN, 115));
        fails("browser_connection_cancelled", () => adapter.selectDisplay(attempt, 1, 115));
        assert.equal(adapter.snapshot(), before);
        assert.equal(JSON.parse(before).attempt, replacement);
    });
});

test("actual WASM binds media to the queued chosen display and its native visible dimensions", () => {
    for (const state of ["unchosen", "unsubmitted", "unqueued", "wrong_display", "wrong_geometry"]) withAdapter((adapter) => {
        const attempt = openedForSelection(adapter);
        adapter.receiveControl(attempt, displayFixture.catalog(), 112);
        if (state !== "unchosen") adapter.selectDisplay(attempt, 0, 113);
        if (!["unchosen", "unsubmitted"].includes(state)) adapter.takeControl(attempt, 114);
        if (["wrong_display", "wrong_geometry"].includes(state)) adapter.controlQueued(attempt, 115);
        const descriptor = Buffer.from(mediaDescriptor);
        if (state === "wrong_display") descriptor.writeBigUInt64BE(22n, 4 + 48 + 8);
        if (state === "wrong_geometry") descriptor.writeBigUInt64BE(1n, 4 + 64);
        fails("browser_display_selection_invalid", () => adapter.receiveControl(attempt, record(0x1b, 7, descriptor), 116));
        assert.equal(adapter.needsVideo(), false);
    });
    withAdapter((adapter) => {
        fails("browser_display_selection_invalid", () => openedDesktop(adapter, true, {
            displays: [{ ...displayFixture.FIRST, width: 640 }],
        }));
        assert.equal(JSON.parse(adapter.desktopSnapshot()).retainedDecoders, 0);
    });
});

test("actual WASM keeps display choice inside original ordinary and local-consent startup deadlines", () => {
    for (const approval of [false, true]) withAdapter((adapter) => {
        const attempt = openedForSelection(adapter, { approval });
        adapter.receiveControl(attempt, displayFixture.catalog(), 112);
        const until = approval ? 30100 : 10100;
        // Selection does not suspend the independent clock-health contract.
        // Drive canonical replies while the user considers this original list.
        for (let now = 212; now < until - 1; now += 1000) {
            renewObservation(adapter, attempt, now);
            adapter.tick(attempt, now);
            const next = adapter.takeControl(attempt, now);
            if (next) {
                const probe = Buffer.from(next);
                assert.equal(kind(probe), 0x84);
                adapter.controlQueued(attempt, now);
                adapter.receiveControl(attempt, displayFixture.clockReply(probe, now * 1000), now + 0.1);
            }
        }
        adapter.tick(attempt, until - 1);
        fails("browser_display_selection_expired", () => adapter.selectDisplay(attempt, 0, until));
        assert.equal(noAuthority(adapter).display_catalog, null);
    });
    withAdapter((adapter) => {
        const { attempt } = openedDesktop(adapter, true, { legacy: true });
        assert.equal(adapter.configurationReady(), true, "an explicit legacy host retains its default-display path");
        assert.equal(noAuthority(adapter).display_catalog, null);
        adapter.disconnect(attempt);
    });
});

test("the desktop waits for actual clock evidence before native configuration", () => withAdapter((adapter) => {
    const { attempt, clockReply } = openedDesktop(adapter, false);
    assert.equal(adapter.configurationReady(), false);
    fails("browser_connection_state_invalid", () => adapter.prepareDesktopConfiguration());
    assert.equal(JSON.parse(adapter.desktopSnapshot()).retainedDecoders, 0);
    adapter.receiveControl(attempt, clockReply, 10.1);
    assert.equal(adapter.configurationReady(), true);
    noAuthority(adapter);
    adapter.disconnect(attempt);
}));

test("late decoded or presented pixels stay unqualified until a newer exact-source observation", () => {
    for (const decodedAt of [21, 90]) withAdapter((adapter) => {
        const { attempt, decoder } = configuredDesktop(adapter);
        receivePicture(adapter, attempt);
        const callback = takePicture(adapter, attempt, 20.2);
        const output = JSON.parse(adapter.desktopOutput(decoder, callback, decodedAt));
        assert.equal(output.canPresent, true, "the newest image can still be shown late");
        assert.equal(output.firstDecoded, true);
        assert.equal(JSON.parse(adapter.snapshot()).view_fresh, false);
        assert.equal(adapter.takeControl(attempt, decodedAt), undefined, "decode is not disposal credit");
        adapter.desktopPresented(decoder, callback, 100, true);
        assert.equal(JSON.parse(adapter.snapshot()).view_fresh, false, "the original 50ms display deadline survives decode and rAF delay");
        adapter.receiveVideo(attempt, progress(1, 20000, 20000, 1), 105);
        assert.equal(JSON.parse(adapter.snapshot()).view_fresh, false, "replaying old capture evidence cannot qualify late pixels");
        adapter.receiveVideo(attempt, progress(1, 20000, 110000, 2), 110.1);
        const shown = JSON.parse(adapter.snapshot());
        assert.equal(shown.view_fresh, true);
        assert.equal(shown.can_request_control, false);
        assert.equal(shown.is_controlling, false);
        const released = JSON.parse(adapter.desktopFrameClosed(decoder, callback, 111));
        assert.equal(BigInt(released.releasedBytes), FRAME_CHARGE);
        assert.deepEqual(pressure(adapter, attempt, 111), {
            bytes: FRAME_CHARGE, frames: 1n, queuedBytes: 0n, queuedFrames: 0,
        });
        adapter.disconnect(attempt);
        adapter.desktopDecoderClosed(decoder);
        assert.equal(JSON.parse(adapter.desktopSnapshot()).retainedDecoders, 0);
    });
});

test("retired escaped output retains its original reservation after decoder closure", () => withAdapter((adapter) => {
    const { attempt, decoder } = configuredDesktop(adapter);
    receivePicture(adapter, attempt);
    const callback = takePicture(adapter, attempt, 20.2);
    adapter.desktopOutput(decoder, callback, 21);
    adapter.disconnect(attempt);
    assert.deepEqual(JSON.parse(adapter.desktopDecoderClosed(decoder)), []);
    assert.equal(JSON.parse(adapter.desktopSnapshot()).inflightFrames, 1);
    fails("browser_connection_state_invalid", () => adapter.begin("observer", 22));
    fails("browser_media_record_invalid", () => adapter.desktopPresented(decoder, callback, 23, true));
    const release = JSON.parse(adapter.desktopFrameClosed(decoder, callback, 24));
    assert.equal(BigInt(release.releasedBytes), FRAME_CHARGE);
    assert.equal(JSON.parse(adapter.desktopSnapshot()).inflightFrames, 0);
    assert.equal(JSON.parse(adapter.desktopSnapshot()).retainedDecoders, 0);
    const next = adapter.begin("observer", 25);
    assert.ok(next > attempt);
    noAuthority(adapter);
}));

test("reconnected decoder identities fence old callbacks even when frame tokens repeat", () => withAdapter((adapter) => {
    const old = configuredDesktop(adapter);
    receivePicture(adapter, old.attempt);
    const oldCallback = takePicture(adapter, old.attempt, 20.2);
    adapter.desktopOutput(old.decoder, oldCallback, 21);
    adapter.disconnect(old.attempt);
    adapter.desktopDecoderClosed(old.decoder);
    fails("browser_connection_state_invalid", () => adapter.begin("observer", 22));
    adapter.desktopFrameClosed(old.decoder, oldCallback, 24);

    const current = configuredDesktop(adapter, { start: 100 });
    assert.ok(current.attempt > old.attempt);
    assert.ok(current.decoder > old.decoder, "wire generation zero cannot reuse the native callback owner");
    receivePicture(adapter, current.attempt, 1, 120);
    const callback = takePicture(adapter, current.attempt, 120.2);
    assert.equal(callback, oldCallback, "per-session frame tokens intentionally restart");

    for (const late of [
        () => adapter.desktopConfigured(old.decoder, 9999),
        () => adapter.desktopOutput(old.decoder, oldCallback, 9999),
        () => adapter.desktopPresented(old.decoder, oldCallback, 9999, true),
        () => adapter.desktopFrameClosed(old.decoder, oldCallback, 9999),
        () => adapter.desktopDecoderClosed(old.decoder),
        () => adapter.desktopReclaim(old.decoder, 9999),
    ]) fails("browser_media_record_invalid", late);
    assert.equal(JSON.parse(adapter.snapshot()).attempt, current.attempt);
    assert.equal(JSON.parse(adapter.desktopSnapshot()).inflightFrames, 1);
    const output = JSON.parse(adapter.desktopOutput(current.decoder, callback, 121));
    assert.equal(output.canPresent, true);
    adapter.desktopPresented(current.decoder, callback, 122, true);
    assert.equal(JSON.parse(adapter.snapshot()).view_fresh, true);
    adapter.desktopFrameClosed(current.decoder, callback, 123);
    assert.equal(pressure(adapter, current.attempt, 123).frames, 1n);
    adapter.disconnect(current.attempt);
    adapter.desktopDecoderClosed(current.decoder);
}));

test("a restrictive host cannot reduce a later connection's original local offer", () => withAdapter((adapter) => {
    const old = openedDesktop(adapter, true, { maxDimension: 4096 });
    adapter.disconnect(old.attempt);
    const current = openedDesktop(adapter, true, { start: 100 });
    assert.ok(current.attempt > old.attempt);
    assert.equal(adapter.configurationReady(), true);
    assert.equal(noAuthority(adapter).refusal_code, null);
    adapter.disconnect(current.attempt);
}));

test("superseded receive allocations release full credit without a decoder callback", () => withAdapter((adapter) => {
    const { attempt, decoder } = configuredDesktop(adapter);
    receivePicture(adapter, attempt);
    const first = takePicture(adapter, attempt, 20.2);
    adapter.desktopOutput(decoder, first, 21);
    adapter.desktopPresented(decoder, first, 22, true);
    adapter.desktopFrameClosed(decoder, first, 23);
    assert.equal(pressure(adapter, attempt, 23).frames, 1n);
    adapter.receiveVideo(attempt, progress(2, 30000, 30000, 1, 1), 30);
    assert.equal(adapter.takeControl(attempt, 30), undefined, "an announced allocation remains retained");
    receivePicture(adapter, attempt, 3, 31, false);
    assert.deepEqual(pressure(adapter, attempt, 31.2), {
        bytes: 2n * FRAME_CHARGE, frames: 2n, queuedBytes: FRAME_CHARGE, queuedFrames: 1,
    });
    const third = takePicture(adapter, attempt, 31.3);
    assert.ok(third > first);
    adapter.desktopOutput(decoder, third, 32);
    adapter.desktopPresented(decoder, third, 33, true);
    adapter.desktopFrameClosed(decoder, third, 34);
    assert.deepEqual(pressure(adapter, attempt, 34), {
        bytes: 3n * FRAME_CHARGE, frames: 3n, queuedBytes: 0n, queuedFrames: 0,
    });
    adapter.disconnect(attempt);
    adapter.desktopDecoderClosed(decoder);
}));

test("the actual module exposes versioned Rust bindings and linear memory", () => {
    assert.ok(rawExports.memory instanceof WebAssembly.Memory);
    assert.equal(typeof rawExports.browseradapter_new, "function");
    assert.equal(bindings.browserAbiVersion(), 10);
    assert.equal(bindings.maxBootstrapBytes(), 4096);
    assert.equal(bindings.maxControlRecordBytes(), 65536);
    withAdapter((adapter) => {
        assert.equal(JSON.parse(adapter.snapshot()).state_label, "disconnected");
        noAuthority(adapter);
    });
});

test("real WASM emits exact canonical hello bytes for both requested roles", () => {
    for (const role of ["observer", "controller"]) {
        withAdapter((adapter) => {
            const attempt = adapter.begin(role, 10);
            assert.equal(attempt, 1);
            assert.equal(adapter.bootstrapRequest(attempt), JSON.stringify({ role }));
            adapter.acceptBootstrap(attempt, bootstrap(role), 11);
            assert.equal(JSON.parse(adapter.snapshot()).state_label, "awaiting_transport");
            const hello = adapter.clientHello(attempt, 12);
            assert.ok(hello instanceof Uint8Array);
            const expected = Buffer.from(OBSERVER_HELLO);
            if (role === "controller") expected[33] = 1;
            assert.equal(expected.length, 284);
            assert.deepEqual(Buffer.from(hello), expected);
            assert.equal(noAuthority(adapter).state_label, "awaiting_host");
            fails("browser_connection_state_invalid", () => adapter.clientHello(attempt, 13));
            assert.equal(noAuthority(adapter).attempt, null);
        });
    }
});

test("unavailable or absent desktop capability refuses before hello and omits bearer data", () => {
    for (const response of [
        { desktop_available: false, nonce_hex: "private-bearer", refusal_code: "private-peer-text" },
        { nonce_hex: "private-bearer" },
    ]) {
        withAdapter((adapter) => {
            const attempt = adapter.begin("observer", 10);
            fails("browser_session_unavailable", () => adapter.acceptBootstrap(attempt, JSON.stringify(response), 11));
            const snapshot = noAuthority(adapter);
            assert.equal(snapshot.attempt, null);
            assert.equal(snapshot.refusal_code, "browser_session_unavailable");
            assert.equal(adapter.snapshot().includes("private"), false);
            assert.equal(adapter.snapshot().includes("nonce"), false);
            fails("browser_connection_cancelled", () => adapter.clientHello(attempt, 12));
        });
    }
});

test("real WASM decodes the canonical typed host refusal and closes its attempt", () => {
    withAdapter((adapter) => {
        const attempt = awaitingHost(adapter);
        assert.equal(adapter.receiveControl(attempt, REQUIRED_CAPABILITY, 13), "host_required_capability_missing");
        const snapshot = noAuthority(adapter);
        assert.equal(snapshot.state_label, "refused");
        assert.equal(snapshot.refusal_code, "host_required_capability_missing");
        assert.equal(snapshot.attempt, null);
        fails("browser_connection_cancelled", () => adapter.receiveControl(attempt, REQUIRED_CAPABILITY, 14));
    });
});

test("actual WASM retains one local-consent notice without observation or media resources", () => withAdapter((adapter) => {
    const { attempt, selected } = selectApproval(adapter);
    adapter.receiveControl(attempt, approvalNotice(), 10099);
    assert.equal(noAuthority(adapter).state_label, "awaiting_approval");
    assert.equal(adapter.needsVideo(), false);
    adapter.tick(attempt, 29000);
    assert.equal(noAuthority(adapter).state_label, "awaiting_approval");
    assert.equal(JSON.parse(adapter.desktopSnapshot()).retainedDecoders, 0);
    assert.equal(adapter.configurationReady(), false);
    adapter.receiveControl(attempt, approvalOpened(selected), 29001);
    assert.equal(noAuthority(adapter).state_label, "awaiting_media");
    assert.equal(kind(adapter.takeControl(attempt, 29002)), 0x1c);
    // Even successful local consent cannot restart media startup.
    fails("browser_handshake_expired", () => adapter.tick(attempt, 30100));
}));

test("actual WASM approval timeout uses attempt start and ignores unrelated host clock magnitude", () => {
    for (const hostDeadline of [1n, 18446744073709551615n]) withAdapter((adapter) => {
        const { attempt } = selectApproval(adapter);
        adapter.receiveControl(attempt, approvalNotice(13, hostDeadline), 10099);
        adapter.tick(attempt, 30099.999);
        fails("browser_approval_expired", () => adapter.tick(attempt, 30100));
        const snapshot = noAuthority(adapter);
        assert.equal(snapshot.attempt, null);
        assert.equal(snapshot.refusal_code, "browser_approval_expired");
    });
});

test("actual WASM refuses late consent, duplicate notices and wrong approved-session identity", () => {
    withAdapter((adapter) => {
        const { attempt } = selectApproval(adapter);
        fails("browser_handshake_expired", () => adapter.receiveControl(attempt, approvalNotice(), 10100));
    });
    for (const repeated of [approvalNotice(), approvalNotice(14), approvalNotice(13, 2)]) withAdapter((adapter) => {
        const { attempt } = selectApproval(adapter);
        adapter.receiveControl(attempt, approvalNotice(), 106);
        fails("browser_control_record_unsupported", () => adapter.receiveControl(attempt, repeated, 107));
        noAuthority(adapter);
    });
    withAdapter((adapter) => {
        const { attempt, selected } = selectApproval(adapter);
        adapter.receiveControl(attempt, approvalNotice(), 106);
        fails("browser_control_record_unsupported", () => adapter.receiveControl(attempt, approvalOpened(selected, 14), 107));
        noAuthority(adapter);
    });
});

test("actual WASM requires a selected consent capability and a queued selection before waiting", () => {
    withAdapter((adapter) => {
        const { attempt, selected } = selectApproval(adapter);
        fails("browser_control_record_unsupported", () => adapter.receiveControl(attempt, approvalOpened(selected), 106));
    });
    withAdapter((adapter) => {
        const attempt = awaitingHost(adapter, 100);
        adapter.receiveControl(attempt, approvalCapabilities(), 103);
        adapter.takeControl(attempt, 104);
        fails("browser_control_record_unsupported", () => adapter.receiveControl(attempt, approvalNotice(), 105));
    });
    withAdapter((adapter) => {
        const { attempt, selected } = selectApproval(adapter, 100, false);
        adapter.receiveControl(attempt, approvalOpened(selected), 106);
        assert.equal(noAuthority(adapter).state_label, "awaiting_media");
        fails("browser_handshake_expired", () => adapter.tick(attempt, 10100));
    });
});

test("actual WASM closes denied consent and fences late opens after lifecycle replacement", () => {
    for (const [reason, code] of [[8, "host_local_approval_denied"], [9, "host_approval_expired"]]) withAdapter((adapter) => {
        const { attempt } = selectApproval(adapter);
        adapter.receiveControl(attempt, approvalNotice(), 106);
        const refused = record(4, 0, Buffer.concat([scalar(reason, 2), Buffer.from([0, 0])]));
        assert.equal(adapter.receiveControl(attempt, refused, 107), code);
        assert.equal(noAuthority(adapter).attempt, null);
    });
    for (const event of ["pagehide", "bfcache_restore"]) withAdapter((adapter) => {
        const { attempt, selected } = selectApproval(adapter);
        adapter.receiveControl(attempt, approvalNotice(), 106);
        adapter.lifecycle(attempt, event, 107);
        const replacement = adapter.begin("observer", 108);
        const before = adapter.snapshot();
        fails("browser_connection_cancelled", () => adapter.receiveControl(attempt, approvalOpened(selected), 109));
        assert.equal(adapter.snapshot(), before);
        fails("browser_handshake_expired", () => adapter.tick(replacement, 10108));
    });
});

test("actual WASM nonce expiry fences unsent hello without shortening an already-issued negotiation", () => {
    withAdapter((adapter) => {
        const attempt = adapter.begin("observer", 100);
        adapter.acceptBootstrap(attempt, bootstrap("observer", { expires_in_ms: 1000 }), 101);
        fails("browser_handshake_expired", () => adapter.clientHello(attempt, 1100));
        fails("browser_connection_cancelled", () => adapter.receiveControl(attempt, approvalNotice(), 1101));
    });
    withAdapter((adapter) => {
        const attempt = adapter.begin("observer", 100);
        adapter.acceptBootstrap(attempt, bootstrap("observer", { expires_in_ms: 1000 }), 101);
        adapter.clientHello(attempt, 1099);
        adapter.tick(attempt, 1100);
        fails("browser_handshake_expired", () => adapter.tick(attempt, 10100));
    });
});

test("stale attempts cannot mutate replacements through bytes, lifecycle or invalid clocks", () => {
    withAdapter((adapter) => {
        const old = awaitingHost(adapter);
        const current = adapter.begin("observer", 20);
        assert.ok(current > old);
        const expected = adapter.snapshot();
        fails("browser_connection_cancelled", () => adapter.acceptBootstrap(old, "invalid", 0));
        fails("browser_connection_cancelled", () => adapter.receiveControl(old, REQUIRED_CAPABILITY, NaN));
        fails("browser_connection_cancelled", () => adapter.lifecycle(old, "pagehide", 0));
        fails("browser_connection_cancelled", () => adapter.disconnect(old));
        assert.equal(adapter.snapshot(), expected);
        adapter.acceptBootstrap(current, bootstrap(), 21);
        adapter.clientHello(current, 22);
        assert.equal(noAuthority(adapter).state_label, "awaiting_host");
    });
});

test("hidden, pagehide and bfcache retire the actual Rust observation while focus events remain separate", () => {
    for (const closeEvent of ["hidden", "pagehide", "bfcache_restore"]) {
        withAdapter((adapter) => {
            const attempt = awaitingHost(adapter);
            adapter.lifecycle(attempt, "focus_lost", 14);
            assert.equal(noAuthority(adapter).visible, true);
            assert.equal(noAuthority(adapter).focused, false);
            adapter.lifecycle(attempt, "visible", 15);
            adapter.lifecycle(attempt, "focus_gained", 16);
            assert.equal(noAuthority(adapter).visible, true);
            assert.equal(noAuthority(adapter).focused, true);
            adapter.lifecycle(attempt, closeEvent, 17);
            const closed = noAuthority(adapter);
            assert.equal(closed.attempt, null);
            assert.equal(closed.state_label, "closed");
            assert.equal(closed.visible, false);
            fails("browser_connection_cancelled", () => adapter.receiveControl(attempt, REQUIRED_CAPABILITY, 18));
        });
    }
});

test("handshake progress and delayed bootstrap cannot restart the original expiry", () => {
    withAdapter((adapter) => {
        const attempt = awaitingHost(adapter);
        adapter.tick(attempt, 9000);
        fails("browser_handshake_expired", () => adapter.tick(attempt, 10010));
        assert.equal(noAuthority(adapter).refusal_code, "browser_handshake_expired");
    });
    withAdapter((adapter) => {
        const attempt = adapter.begin("observer", 10);
        fails("browser_handshake_expired", () => adapter.acceptBootstrap(attempt, bootstrap("observer", { expires_in_ms: 1000 }), 1010));
        assert.equal(noAuthority(adapter).attempt, null);
    });
});

test("invalid browser times are typed terminal failures instead of saturating conversions", () => {
    for (const now of [NaN, Infinity, -1, Number.MAX_VALUE]) {
        withAdapter((adapter) => {
            const attempt = awaitingHost(adapter);
            fails("browser_clock_invalid", () => adapter.tick(attempt, now));
            assert.equal(noAuthority(adapter).attempt, null);
            assert.equal(noAuthority(adapter).refusal_code, "browser_clock_invalid");
        });
    }
    withAdapter((adapter) => {
        const attempt = awaitingHost(adapter);
        fails("browser_clock_invalid", () => adapter.tick(attempt, 11));
        assert.equal(noAuthority(adapter).attempt, null);
    });
});

test("bounded control input refuses wrong bindings, truncation, trailing data and legacy magic", () => {
    const wrongBinding = Buffer.from(REQUIRED_CAPABILITY);
    wrongBinding[19] = 7;
    for (const bytes of [
        REQUIRED_CAPABILITY.subarray(0, 27),
        Buffer.concat([REQUIRED_CAPABILITY, Buffer.from([0])]),
        wrongBinding,
        Buffer.from("FRBA"),
        Buffer.from("FRAT"),
    ]) {
        withAdapter((adapter) => {
            const attempt = awaitingHost(adapter);
            fails("browser_control_record_invalid", () => adapter.receiveControl(attempt, bytes, 13));
            assert.equal(noAuthority(adapter).attempt, null);
        });
    }
    withAdapter((adapter) => {
        const attempt = awaitingHost(adapter);
        fails("browser_message_too_large", () => adapter.receiveControl(attempt, new Uint8Array(65537), 13));
        noAuthority(adapter);
    });
});

test("bootstrap rejects profile skew, role mismatch, duplicate fields and invented session authority", () => {
    const cases = [
        [bootstrap("observer", { profile_id: 1 }), "browser_transport_profile_unsupported"],
        [bootstrap("observer", { profile_version: 99 }), "browser_transport_profile_unsupported"],
        [bootstrap("controller"), "browser_bootstrap_invalid"],
        [bootstrap("observer", { nonce_hex: "0g".repeat(32) }), "browser_bootstrap_invalid"],
        [bootstrap("observer", { session_id_hex: "ff".repeat(16) }), "browser_bootstrap_invalid"],
        ['{"desktop_available":false,"desktop_available":true}', "browser_bootstrap_invalid"],
        [" ".repeat(4097), "browser_message_too_large"],
    ];
    for (const [body, code] of cases) {
        withAdapter((adapter) => {
            const attempt = adapter.begin("observer", 10);
            fails(code, () => adapter.acceptBootstrap(attempt, body, 11));
            assert.equal(noAuthority(adapter).attempt, null);
        });
    }
    withAdapter((adapter) => {
        fails("browser_role_invalid", () => adapter.begin("administrator", 10));
        assert.equal(noAuthority(adapter).state_label, "disconnected");
    });
});

test("a non-refusal canonical record cannot fabricate a desktop session", () => {
    withAdapter((adapter) => {
        const attempt = awaitingHost(adapter);
        fails("browser_control_record_unsupported", () => adapter.receiveControl(attempt, OBSERVER_HELLO, 13));
        assert.equal(noAuthority(adapter).state_label, "refused");
    });
});

require("./wasm_recovery.cjs")({
    newAdapter: () => new bindings.BrowserAdapter(),
    withAdapter, fails, noAuthority, openedDesktop, configuredDesktop,
    receivePicture, takePicture, pressure, record, kind, progress,
    scalar, u32, u64, mediaTuple, FRAME_CHARGE, HVCC, PICTURE, cursorFixture, renewObservation,
});

require("./wasm_observation.cjs")({
    newAdapter: () => new bindings.BrowserAdapter(),
    withAdapter, fails, noAuthority, openedDesktop, configuredDesktop, receivePicture,
    takePicture, pressure, record, kind, scalar, u64, FRAME_CHARGE, observationChallenge,
    renewObservation, displayFixture,
});

test("real WASM reconnect owner retains the original episode independently of its disposed adapter", () => {
    const owner = new bindings.BrowserReconnect();
    const adapter = new bindings.BrowserAdapter();
    try {
        assert.equal(owner.serial(), 0);
        assert.equal(owner.viewing(0, 5), true);
        assert.equal(owner.loss(0, "abnormal_close", 10), true);
        adapter.free();
        assert.equal(owner.poll(false, 260), "waiting");
        assert.equal(owner.poll(true, 260), "retry");
        assert.equal(owner.serial(), 1);
        assert.equal(owner.loss(0, "unknown", NaN), false);
        assert.equal(owner.unverified(0, Infinity), false);
        for (const stale of [1.5, -4294967295, 4294967297, NaN]) {
            assert.equal(owner.loss(stale, "abnormal_close", NaN), false);
        }
        assert.equal(owner.viewing(0, -1), false);
        assert.equal(owner.loss(1, "host_busy", 261), true);
        assert.equal(owner.poll(true, 60010), "expired");
        assert.equal(owner.retries(), 1);
    } finally { owner.free(); }
});

test("real WASM rejects a regressed or nonfinite reconnect clock without scheduling a replacement", () => {
    for (const value of [NaN, Infinity, -1, 99]) {
        const owner = new bindings.BrowserReconnect();
        try {
            assert.equal(owner.viewing(0, 100), true);
            assert.equal(owner.loss(0, "abnormal_close", value), false);
            assert.equal(owner.poll(true, 200), "invalid_clock");
        } finally { owner.free(); }
    }
});
