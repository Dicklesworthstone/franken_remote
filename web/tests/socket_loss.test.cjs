"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const { available, ioFixture, nextTurn } = require("./browser_fixture.cjs");

async function session(extraCallbacks = {}, options = {}) {
    const fixture = ioFixture(available(), { deferSocketClose: true, ...options });
    const ended = [];
    const client = fixture.makeClient({
        onClosed: (code, lostAtMs) => ended.push([code, lostAtMs]),
        ...extraCallbacks,
    });
    const connecting = client.connect("observer");
    await nextTurn();
    fixture.sockets[0].open();
    await connecting;
    return { fixture, client, ended };
}

function receipt(socket, code, extra = {}) {
    socket.readyState = 3;
    socket.onclose?.({ isTrusted: true, code, ...extra });
}

test("only code 1006 on the original control or video socket classifies an interruption", async () => {
    for (const lane of ["control", "video"]) {
        for (const code of [1006, 1000, 1001, 1008, 1011, 4001, undefined, "1006"]) {
            const { fixture, client, ended } = await session();
            if (lane === "video") client._openVideo(client.connectionAttempt);
            fixture.tick(300);
            const socket = fixture.sockets.at(-1);
            const late = socket.onclose;
            receipt(socket, code, { reason: "browser_transport_lost" });
            assert.deepEqual(ended, [[code === 1006 ? "browser_transport_lost" : "browser_transport_closed", code === 1006 ? 300 : undefined]]);
            late({ code: 1006 });
            assert.equal(ended.length, 1);
            assert.equal(client.closed, true);
            assert.equal(fixture.cores[0].freed, 1);
        }
    }
});

test("an error fences immediately while only the same socket's native close can name the loss", async () => {
    for (const failingLane of [0, 1]) {
        const { fixture, client, ended } = await session();
        client._openVideo(client.connectionAttempt);
        const original = fixture.sockets[failingLane];
        const lateMessage = original.onmessage;
        fixture.tick(260);
        original.onerror();
        assert.equal(client.closed, true);
        assert.equal(fixture.cores[0].freed, 1);
        assert.equal(client.cleanupPending, true);
        assert.deepEqual(ended, []);
        lateMessage({ data: new Uint8Array(10).buffer });
        receipt(fixture.sockets[1 - failingLane], 1006);
        assert.deepEqual(ended, []);
        fixture.tick(740);
        receipt(original, 1006);
        assert.deepEqual(ended, [["browser_transport_lost", 740]]);
        assert.equal(client.cleanupPending, false);
        assert.equal(fixture.timers.size, 0);
    }
});

test("late, ambiguous or locally dispatched close events cannot authorize reconnect", async () => {
    for (const [now, code, extra] of [
        [1100, 1006, {}], [99, 1006, {}], [500, 1000, {}],
        [500, undefined, {}], [500, 1006, { isTrusted: false }],
        [500, 1006, { isTrusted: undefined }],
    ]) {
        const { fixture, client, ended } = await session();
        const socket = fixture.sockets[0];
        socket.onerror();
        fixture.tick(now);
        receipt(socket, code, extra);
        assert.deepEqual(ended, [["browser_transport_failed", undefined]]);
        assert.equal(client.cleanupPending, false);
    }
});

test("an error without a close event expires its cause while retaining native socket custody", async () => {
    const { fixture, client, ended } = await session();
    const socket = fixture.sockets[0];
    socket.onerror();
    fixture.tick(1099);
    assert.deepEqual(ended, []);
    fixture.tick(1100);
    assert.deepEqual(ended, [["browser_transport_failed", undefined]]);
    assert.equal(client.cleanupPending, true);
    receipt(socket, 1006);
    assert.equal(ended.length, 1);
    assert.equal(client.cleanupPending, false);
});

test("manual disconnect and page retirement suppress a pending original error classification", async () => {
    for (const cancel of [c => c.disconnect(), c => c.lifecycle("hidden"), c => c.lifecycle("pagehide")]) {
        const { fixture, client, ended } = await session();
        const socket = fixture.sockets[0];
        const oldReceipt = socket.onclose;
        socket.onerror();
        cancel(client);
        receipt(socket, 1006);
        fixture.tick(3000);
        assert.equal(client.cleanupPending, false);
        assert.deepEqual(ended, []);
        const replacement = client.connect("observer");
        await nextTurn();
        fixture.sockets[1].open();
        await replacement;
        oldReceipt({ code: 1006 });
        assert.deepEqual(ended, []);
        assert.equal(client.closed, false);
        client.disconnect();
    }
});

test("connect promise and callback agree on an error followed by its close before open", async () => {
    const f = ioFixture(available(), { deferSocketClose: true });
    const ended = [];
    const c = f.makeClient({ onClosed: reason => ended.push(reason) });
    const connecting = c.connect("observer");
    await nextTurn();
    f.sockets[0].onerror();
    assert.equal(c.closed, true);
    assert.deepEqual(ended, []);
    receipt(f.sockets[0], 1006);
    await assert.rejects(connecting, { code: "browser_transport_lost" });
    assert.deepEqual(ended, ["browser_transport_lost"]);
});

test("audio socket loss leaves the observer and its reconnect owner unchanged", async () => {
    let actions;
    const { fixture, client, ended } = await session({ onState: (_, a) => { actions = a; } });
    const attempt = client.connectionAttempt;
    const owner = {};
    attempt.binding.createReconnect = () => owner;
    assert.equal(actions.createReconnect(), owner);
    client._openAudio(attempt, Uint8Array.of(1));
    receipt(fixture.sockets[1], 1006);
    assert.equal(attempt.audioFailure, "browser_audio_transport_closed");
    assert.equal(client.closed, false);
    assert.deepEqual(ended, []);
    client.disconnect();
    assert.equal(actions.createReconnect(), null);
});

test("only the original Rust bootstrap parser's exact busy refusal is retryable", async () => {
    for (const [acceptBootstrap, expected] of [
        [() => { throw "browser_session_busy"; }, true],
        [() => { throw { code: "browser_session_busy", bootstrapBusy: true }; }, undefined],
    ]) {
        const f = ioFixture(available(), { acceptBootstrap });
        await assert.rejects(f.makeClient().connect("observer"), error => {
            assert.equal(error.code, "browser_session_busy");
            assert.equal(error.bootstrapBusy, expected);
            return true;
        });
    }
    const f = ioFixture(available(), {
        createAdapter: async () => { throw { code: "browser_session_busy", bootstrapBusy: true }; },
    });
    await assert.rejects(f.makeClient().connect("observer"), error => {
        assert.equal(error.code, "browser_session_busy");
        assert.equal(error.bootstrapBusy, undefined);
        return true;
    });
});
