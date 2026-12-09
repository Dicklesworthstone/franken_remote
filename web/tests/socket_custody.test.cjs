"use strict";
// Exact production I/O ownership with simulated native socket completion.
// These tests do not qualify a browser TCP stack, HEVC, or live-tailnet host.
const test = require("node:test");
const assert = require("node:assert/strict");
const { available, nextTurn, ioFixture } = require("./browser_fixture.cjs");

async function start(client, fixture, index = 0) {
    const pending = client.connect("observer");
    await nextTurn();
    fixture.sockets[index].open();
    await pending;
}

async function blocked(client) {
    await assert.rejects(client.connect("observer"), {
        code: "browser_transport_cleanup_incomplete",
    });
}

test("repeated reconnects cannot abandon a still-closing original socket", async () => {
    const f = ioFixture(available(), { deferSocketClose: true });
    const client = f.makeClient();
    await start(client, f);
    const original = f.sockets[0];
    client.disconnect();
    for (let i = 0; i < 64; ++i) await blocked(client);
    assert.equal(f.sockets.length, 1);
    assert.equal(f.requests.length, 1);
    assert.equal(f.cores.length, 1);
    assert.equal(f.cores[0].freed, 1);
    assert.equal(f.timers.size, 0);
    assert.equal(original.closeCalls.length, 1);
    assert.equal(original.readyState, 2);
    assert.equal(typeof original.onclose, "function");
    original.peerClose();
    await start(client, f, 1);
    assert.equal(client.closed, false);
    client.disconnect();
    f.sockets[1].peerClose();
});

test("control and connecting video each require their own native close receipt", async () => {
    for (const first of [0, 1]) {
        const f = ioFixture(available(), { deferSocketClose: true });
        const client = f.makeClient();
        await start(client, f);
        f.cores[0].needsVideo = () => true;
        client._pump(client.connectionAttempt);
        assert.equal(f.sockets.length, 2);
        assert.equal(f.sockets[1].readyState, 0);
        client.disconnect();
        f.sockets[first].peerClose();
        await blocked(client);
        assert.equal(f.cores.length, 1);
        f.sockets[1 - first].peerClose();
        await start(client, f, 2);
        client.disconnect();
        f.sockets[2].peerClose();
    }
});

test("an error is terminal authority loss but not a socket disposal receipt", async () => {
    const ended = [];
    const f = ioFixture(available(), { deferSocketClose: true });
    const client = f.makeClient({ onClosed: code => ended.push(code) });
    await start(client, f);
    const original = f.sockets[0];
    const oldError = original.onerror;
    oldError();
    assert.equal(client.closed, true);
    assert.equal(f.cores[0].freed, 1);
    assert.equal(client.cleanupPending, true);
    assert.deepEqual(ended, []);
    oldError();
    f.tick(1100);
    assert.deepEqual(ended, ["browser_transport_failed"]);
    await blocked(client);
    original.peerClose();
    await start(client, f, 1);
    oldError();
    assert.equal(client.closed, false);
    client.disconnect();
    f.sockets[1].peerClose();
});

test("a throwing native close retains custody until an explicit retry confirms closure", async () => {
    const options = { socketCloseThrows: true };
    const f = ioFixture(available(), options);
    const client = f.makeClient();
    await start(client, f);
    client.disconnect();
    await blocked(client);
    assert.equal(f.sockets.length, 1);
    assert.equal(f.sockets[0].readyState, 1);
    assert.equal(f.timers.size, 0);
    options.socketCloseThrows = false;
    await start(client, f, 1);
    assert.equal(f.sockets[0].readyState, 3);
    assert.equal(f.cores[0].freed, 1);
    client.disconnect();
});

test("a late original close callback cannot free or close a replacement", async () => {
    const f = ioFixture(available(), { deferSocketClose: true });
    const client = f.makeClient();
    await start(client, f);
    const original = f.sockets[0];
    client.disconnect();
    const receipt = original.onclose;
    // A callback without the original native CLOSED state proves nothing.
    if (receipt) receipt();
    await blocked(client);
    original.peerClose();
    await start(client, f, 1);
    receipt();
    receipt();
    assert.equal(client.controlSocket, f.sockets[1]);
    assert.equal(f.cores[0].freed, 1);
    assert.equal(f.cores[1].freed, 0);
    assert.equal(f.sockets[1].closeCalls.length, 0);
    assert.equal(client.closed, false);
    client.disconnect();
    f.sockets[1].peerClose();
});

test("disconnect fences custody before abort listeners can request a replacement", async () => {
    const f = ioFixture(available(), { deferSocketClose: true });
    const client = f.makeClient();
    await start(client, f);
    let replacement;
    f.requests[0].options.signal.addEventListener("abort", () => {
        replacement = blocked(client);
    });
    client.disconnect();
    await replacement;
    assert.equal(f.sockets.length, 1);
    assert.equal(f.cores.length, 1);
    assert.equal(f.cores[0].freed, 1);
    f.sockets[0].peerClose();
    assert.equal(client.retiredAttempt, null);
});

test("socket and decoder completion in either order retain the original cleanup owner", async () => {
    for (const socketFirst of [false, true]) {
        const f = ioFixture(available(), { deferSocketClose: true });
        const client = f.makeClient();
        await start(client, f);
        const attempt = client.connectionAttempt;
        let nativeClosed = false;
        attempt.player = { reset: () => nativeClosed };
        f.cores[0].desktopSnapshot = () => JSON.stringify({
            retainedDecoders: nativeClosed ? 0 : 1, inflightFrames: 0, quarantined: false,
        });
        client.disconnect();
        if (socketFirst) {
            f.sockets[0].peerClose();
            await assert.rejects(client.connect(), { code: "browser_media_cleanup_incomplete" });
            nativeClosed = true;
            client._cleanupAttempt(attempt);
        } else {
            nativeClosed = true;
            client._cleanupAttempt(attempt);
            await blocked(client);
            f.sockets[0].peerClose();
        }
        assert.equal(client.retiredAttempt, null);
        assert.equal(f.cores[0].freed, 1);
        await start(client, f, 1);
        // Duplicate decoder completion cannot restore the old retirement.
        client._cleanupAttempt(attempt);
        assert.equal(client.retiredAttempt, null);
        assert.equal(f.cores[1].freed, 0);
        client.disconnect();
        f.sockets[1].peerClose();
    }
});

test("a failed cursor close cannot skip authority revocation or socket retirement", async () => {
    const f = ioFixture(available(), { deferSocketClose: true });
    const client = f.makeClient();
    await start(client, f);
    let cursorClosed = false;
    client.connectionAttempt.cursor = { close() {
        if (!cursorClosed) throw new Error("native overlay disposal uncertain");
    } };
    assert.doesNotThrow(() => client.disconnect());
    assert.equal(f.requests[0].options.signal.aborted, true);
    assert.equal(f.cores[0].calls.filter(call => call[0] === "disconnect").length, 1);
    assert.equal(f.timers.size, 0);
    assert.equal(f.sockets[0].closeCalls.length, 1);
    f.sockets[0].peerClose();
    await assert.rejects(client.connect(), { code: "browser_media_cleanup_incomplete" });
    cursorClosed = true;
    await start(client, f, 1);
    client.disconnect();
    f.sockets[1].peerClose();
});

test("peer closure of control retains the original connecting video socket", async () => {
    const f = ioFixture(available(), { deferSocketClose: true });
    const ended = [];
    const client = f.makeClient({ onClosed: code => ended.push(code) });
    await start(client, f);
    f.cores[0].needsVideo = () => true;
    client._pump(client.connectionAttempt);
    assert.equal(f.sockets[1].readyState, 0);
    f.sockets[0].peerClose();
    assert.equal(client.closed, true);
    assert.equal(client.retiredAttempt.sockets.size, 1);
    assert.equal(f.sockets[1].readyState, 2);
    assert.equal(f.cores[0].freed, 1);
    await blocked(client);
    f.sockets[1].peerClose();
    assert.equal(client.retiredAttempt, null);
    assert.deepEqual(ended, ["browser_transport_closed"]);
});

test("native socket close cannot reenter a replacement before the cleanup turn finishes", async () => {
    const f = ioFixture();
    const client = f.makeClient();
    await start(client, f);
    const original = f.sockets[0];
    const nativeClose = original.close.bind(original);
    let replacement;
    original.close = (...args) => {
        replacement = blocked(client);
        nativeClose(...args);
    };
    client.disconnect();
    await replacement;
    assert.equal(f.sockets.length, 1);
    assert.equal(client.retiredAttempt, null);
    assert.equal(f.cores[0].freed, 1);
});

test("native decoder reset cannot reenter a replacement before cleanup is confirmed", async () => {
    const f = ioFixture();
    const client = f.makeClient();
    await start(client, f);
    let replacement;
    client.connectionAttempt.player = { reset() {
        replacement = assert.rejects(client.connect(), {
            code: "browser_media_cleanup_incomplete",
        });
        return true;
    } };
    client.disconnect();
    await replacement;
    assert.equal(f.sockets.length, 1);
    assert.equal(client.retiredAttempt, null);
    assert.equal(f.cores[0].freed, 1);
});

test("cancelling an unopened control socket blocks another attempt until its close receipt", async () => {
    const f = ioFixture(available(), { deferSocketClose: true });
    const client = f.makeClient();
    const pending = client.connect();
    const cancelled = assert.rejects(pending, { code: "browser_connection_cancelled" });
    await nextTurn();
    assert.equal(f.sockets[0].readyState, 0);
    client.disconnect();
    await cancelled;
    await blocked(client);
    assert.equal(f.sockets.length, 1);
    f.sockets[0].peerClose();
    await start(client, f, 1);
    assert.equal(client.closed, false);
    client.disconnect();
    f.sockets[1].peerClose();
});
