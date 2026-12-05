"use strict";

// Real browser transport and DOM modules with explicit native-boundary fixtures.
// These tests do not substitute for Rust negotiation or native HEVC qualification.
const assert = require("node:assert/strict");
const test = require("node:test");
const { ioFixture, uiFixture, deferred, nextTurn } = require("./browser_fixture.cjs");

async function open(client, f, preferences) {
    const connected = client.connect("observer", preferences);
    await nextTurn();
    f.sockets.at(-1).open();
    await connected;
}
async function openUi(f) {
    const connected = f.click("btn-connect");
    await nextTurn();
    f.sockets.at(-1).open();
    await connected;
    return f.cores.at(-1);
}

test("limited picture choice is copied before loading and reaches Rust before bootstrap", async () => {
    const loading = deferred();
    const f = ioFixture(undefined, {
        createAdapter: async () => {
            await loading.promise;
            return { core: new f.AdapterStub(), maxBootstrapBytes: 4096,
                maxControlRecordBytes: 4096, maxVideoRecordBytes: 65536 };
        },
    });
    const client = f.makeClient(), preference = { width: 1920, height: 1080 };
    const connected = client.connect("observer", { picture: preference });
    preference.width = 64;
    preference.height = 64;
    loading.resolve();
    try {
        await nextTurn();
        f.sockets[0].open();
        await connected;
        const calls = f.cores[0].calls;
        assert.deepEqual(calls.find((call) => call[0] === "requestPicture").slice(1, 4),
            [1, 1920, 1080]);
        assert.ok(calls.findIndex((call) => call[0] === "requestPicture")
            < calls.findIndex((call) => call[0] === "bootstrapRequest"));
        assert.equal(calls.filter((call) => call[0] === "requestPicture").length, 1);
    } finally { client.disconnect(); }
});

test("native picture preserves the ordinary negotiation and reconnect gets a new size", async () => {
    const f = ioFixture(), client = f.makeClient();
    try {
        await open(client, f);
        assert.equal(f.cores[0].calls.some((call) => call[0] === "requestPicture"), false);
        client.disconnect();
        await open(client, f, { picture: { width: 1280, height: 720 } });
        assert.deepEqual(f.cores[1].calls.find((call) => call[0] === "requestPicture").slice(1, 4),
            [1, 1280, 720]);
        assert.equal(f.cores[0].freed, 1);
    } finally { client.disconnect(); }
});

test("Rust picture refusal settles before any bootstrap request or socket", async () => {
    const f = ioFixture(undefined, { requestPicture() { throw "browser_picture_invalid"; } });
    const client = f.makeClient();
    await assert.rejects(client.connect("observer", { picture: { width: 0, height: 1080 } }),
        { code: "browser_picture_invalid" });
    assert.equal(f.requests.length, 0);
    assert.equal(f.sockets.length, 0);
    assert.equal(f.cores[0].freed, 1);
    assert.equal(client.closed, true);
});

test("browser size presets remain fixed for the connected attempt and survive reconnect", async () => {
    for (const [value, width, height] of [["1080p", 1920, 1080], ["720p", 1280, 720]]) {
        const f = uiFixture();
        f.element("video-size").value = value;
        try {
            const core = await openUi(f);
            assert.equal(f.element("video-size").disabled, true);
            assert.deepEqual(core.calls.find((call) => call[0] === "requestPicture").slice(2, 4),
                [width, height]);
            f.element("video-size").value = "native";
            f.element("video-size").dispatchEvent({ type: "change" });
            f.event("resize");
            f.tick(110);
            assert.equal(core.calls.filter((call) => call[0] === "requestPicture").length, 1);
            f.click("btn-disconnect");
            assert.equal(f.element("video-size").disabled, false);
            const replacement = await openUi(f);
            assert.equal(replacement.calls.some((call) => call[0] === "requestPicture"), false);
        } finally { f.click("btn-disconnect"); }
    }
});

test("scaled display projection names received pixels and retains full-display cursor mapping", async () => {
    const f = uiFixture();
    f.element("video-size").value = "1080p";
    let cursor;
    try {
        const core = await openUi(f);
        f.surface.source(1920, 1080);
        core.snapshot = () => JSON.stringify({
            attempt: 1, state_label: "viewing", view_fresh: true,
            requested_picture: { width: 1920, height: 1080 },
            picture: { display_width: 3840, display_height: 2160, width: 1920, height: 1080 },
        });
        f.tick(110);
        assert.match(f.element("video-size-status").textContent, /1920 × 1080.*3840 × 2160/);
        assert.equal(f.element("btn-pixels").textContent, "Picture pixels");
        f.click("btn-pixels");
        assert.equal(f.surface.canvas.width, 1920);
        assert.equal(f.surface.canvas.height, 1080);
        f.click("btn-fit");
        cursor = new f.window.FrankenCursor.ConfirmedCursor(f.surface.canvas, () => {});
        const value = { revision: 1, shapeId: 2, width: 16, height: 16,
            hotspotX: 0, hotspotY: 0, x: 1920, y: 1080,
            displayWidth: 3840, displayHeight: 2160, scale1000: 1000 };
        assert.equal(cursor.render(value, new Uint8Array(16 * 16 * 4)), true);
        const rectangle = f.surface.canvas.getBoundingClientRect();
        assert.equal(parseFloat(cursor.canvas.style.left), rectangle.width / 2);
        assert.equal(parseFloat(cursor.canvas.style.top), rectangle.height / 2);
        f.click("btn-disconnect");
        assert.equal(f.element("btn-pixels").textContent, "Actual pixels");
    } finally { cursor?.close(); f.click("btn-disconnect"); }
});

test("unsupported host size gives an actionable refusal without silently choosing native", async () => {
    const f = uiFixture(undefined, { receiveControl() { throw "browser_picture_unavailable"; } });
    f.element("video-size").value = "720p";
    try {
        await openUi(f);
        f.sockets[0].message(Uint8Array.of(1).buffer);
        assert.equal(f.element("video-size").disabled, false);
        assert.equal(f.element("video-size").value, "720p");
        assert.match(f.element("refusal-detail").textContent, /Native resolution/);
        assert.equal(f.element("refusal-overlay").classList.contains("hidden"), false);
        assert.equal(f.cores[0].calls.filter((call) => call[0] === "requestPicture").length, 1);
        assert.equal(f.cores[0].freed, 1);
    } finally { f.click("btn-disconnect"); }
});

test("viewport size uses the stage's backing pixels and is frozen until reconnect", async () => {
    const f = uiFixture();
    f.element("video-size").value = "viewport";
    f.window.devicePixelRatio = 1.5;
    f.surface.resize(375, 809);
    f.window.visualViewport.scale = 2;
    try {
        const core = await openUi(f);
        const sizes = (adapter) => adapter.calls.filter((call) => call[0] === "requestPicture")
            .map((call) => call.slice(2, 4));
        assert.deepEqual(sizes(core), [[562, 1213]]);
        f.surface.resize(1000, 500);
        f.window.devicePixelRatio = 2;
        f.tick(120);
        assert.deepEqual(sizes(core), [[562, 1213]]);
        assert.match(f.element("video-size-status").textContent, /562 × 1213 requested/);
        f.click("btn-disconnect");
        assert.deepEqual(sizes(await openUi(f)), [[2000, 1000]]);
    } finally { f.click("btn-disconnect"); }
});

test("very large viewports respect the axis and total pixel budgets", async () => {
    for (const [width, height, expected] of [[10000, 256, [8192, 256]], [8000, 8000, [4096, 4096]]]) {
        const f = uiFixture();
        f.element("video-size").value = "viewport";
        f.surface.resize(width, height);
        try {
            const core = await openUi(f);
            assert.deepEqual(core.calls.find((call) => call[0] === "requestPicture").slice(2, 4), expected);
        } finally { f.click("btn-disconnect"); }
    }
});

test("unmeasurable or too small viewports never silently request native video", async () => {
    for (const [ratio, height] of [[NaN, 600], [0, 600], [1, 0], [1, 63]]) {
        const f = uiFixture();
        f.element("video-size").value = "viewport";
        f.surface.resize(800, height);
        f.window.devicePixelRatio = ratio;
        await f.click("btn-connect");
        assert.equal(f.requests.length, 0);
        assert.equal(f.cores.length, 0);
        assert.equal(f.element("video-size").disabled, false);
        assert.match(f.element("video-size-status").textContent, /Enlarge the desktop/);
        f.window.devicePixelRatio = 1;
        f.surface.resize(800, 600);
        try { assert.ok(await openUi(f)); } finally { f.click("btn-disconnect"); }
    }
});

test("repeated snapshots leave live regions and layout quiet while changes still reach the viewer", async () => {
    const f = uiFixture(), writes = [];
    const core = await openUi(f);
    const snapshot = { attempt: 1, state_label: "viewing", view_fresh: true,
        picture: { width: 800, height: 600, display_width: 800, display_height: 600 } };
    core.snapshot = () => JSON.stringify(snapshot);
    f.tick(200);
    for (const id of ["connection-state", "transport-badge", "authority-badge", "freshness-badge",
        "video-size-status", "host-audio-status", "degradation-banner", "view-notice"]) {
        const element = f.element(id);
        let value = element.textContent;
        Object.defineProperty(element, "textContent", {
            get: () => value, set: (next) => { value = next; writes.push(id); },
        });
    }
    try {
        for (let i = 1; i <= 20; ++i) f.tick(200 + 100 * i);
        assert.deepEqual(writes, []);
        snapshot.view_fresh = false;
        f.tick(2300);
        assert.deepEqual(writes, ["freshness-badge"]);
        assert.equal(f.element("freshness-badge").textContent, "View: Unverified");
        snapshot.picture.display_width = 1600;
        f.tick(2400);
        assert.equal(f.element("btn-pixels").textContent, "Picture pixels");
        assert.match(f.element("video-size-status").textContent, /1600 × 600/);
        f.surface.source(800, 600);
        f.surface.resize(450, 300);
        assert.equal(parseFloat(f.surface.canvas.style.width), 400);
        snapshot.state_label = "awaiting_media";
        f.tick(2500);
        assert.equal(f.element("btn-fit").disabled, true);
        assert.equal(f.element("connection-state").textContent, "Preparing desktop video...");
        f.click("btn-disconnect");
        await openUi(f);
        assert.equal(f.element("connection-state").textContent, "Awaiting session authorization");
        assert.equal(f.element("btn-pixels").textContent, "Actual pixels");
    } finally { f.click("btn-disconnect"); }
});

test("a disconnect during a layout callback cannot reannounce the retired observation", async () => {
    const f = uiFixture();
    try {
        const core = await openUi(f);
        core.snapshot = () => JSON.stringify({ attempt: 1, state_label: "viewing", view_fresh: true,
            picture: { width: 320, height: 240, display_width: 320, display_height: 240 } });
        f.surface.canvas.addEventListener("frankenviewportchange", () => f.click("btn-disconnect"));
        // The decoded bitmap changed, but its MutationObserver has not yet run.
        f.surface.canvas.width = 320;
        f.surface.canvas.height = 240;
        f.tick(200);
        assert.equal(f.element("connection-state").textContent, "Disconnected");
        assert.equal(f.element("freshness-badge").textContent, "View: Unverified");
        assert.equal(f.element("btn-fit").disabled, true);
        assert.equal(core.freed, 1);
    } finally { f.click("btn-disconnect"); }
});
