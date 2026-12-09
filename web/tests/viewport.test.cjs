"use strict";
const assert = require("node:assert/strict");
const test = require("node:test");
const { surfaceFixture } = require("./viewport_fixture.cjs");
const turn = async () => { await Promise.resolve(); await Promise.resolve(); };
const near = (actual, expected) => assert.ok(Math.abs(actual - expected) < 0.000001, actual + " != " + expected);
const wheel = (f, extra = {}) => f.event(f.canvas, "wheel", { deltaX: 0, deltaY: 40, deltaMode: 0, ...extra });
const down = (f, extra = {}) => f.event(f.canvas, "pointerdown", { pointerId: 7, button: 0, isPrimary: true, clientX: 100, clientY: 100, ...extra });
const move = (f, extra = {}) => f.event(f.canvas, "pointermove", { pointerId: 7, buttons: 1, clientX: 120, clientY: 130, ...extra });

test("Fit preserves the full display aspect and native-pixel mode leaves the decoder bitmap untouched", () => {
    const f = surfaceFixture({ ratio: 2 });
    f.ready();
    near(f.viewport.layout.imageWidth, 1200);
    near(f.viewport.layout.imageHeight, 675);
    near(f.viewport.layout.left, 0);
    near(f.viewport.layout.top, 62.5);
    assert.equal(f.viewport.setMode("pixels"), true);
    near(f.viewport.layout.imageWidth, 1920);
    near(f.viewport.layout.imageHeight, 1080);
    near(f.viewport.layout.left, -360);
    near(f.viewport.layout.top, -140);
    assert.equal(f.canvas.style.imageRendering, "pixelated");
    assert.equal(f.canvas.style.touchAction, "pinch-zoom", "native-size panning preserves the browser pinch gesture");
    assert.equal(f.canvas.width, 3840);
    assert.equal(f.canvas.height, 2160);
    assert.deepEqual(f.backingWrites, [], "viewing controls never resize or repaint the decoded backing store");
    f.viewport.dispose();
});

test("Integer magnification keeps the inspected source center across zoom and monitor changes", () => {
    const f = surfaceFixture({ ratio: 1.25 });
    assert.equal(f.viewport.setMode("zoom2"), false);
    f.ready();
    f.viewport.setMode("pixels");
    f.viewport.pan(100, 50);
    const { centerX, centerY } = f.viewport;
    for (const [mode, factor] of [["zoom2", 2], ["zoom4", 4], ["pixels", 1]]) {
        down(f);
        assert.equal(f.viewport.setMode(mode), true);
        assert.equal(f.viewport.drag, null);
        const v = f.viewport.layout;
        near(v.imageWidth, f.canvas.width * factor / 1.25);
        near(v.imageHeight, f.canvas.height * factor / 1.25);
        near((v.panX + v.width / 2) / v.imageWidth, centerX);
        near((v.panY + v.height / 2) / v.imageHeight, centerY);
        assert.equal(f.canvas.style.imageRendering, "pixelated");
    }
    f.viewport.setMode("zoom4");
    f.window.devicePixelRatio = 2;
    f.event(f.queries.at(-1), "change");
    near(f.viewport.layout.imageWidth, 7680);
    f.event(f.canvas, "keydown", { key: "End" });
    near(f.viewport.layout.panX, f.viewport.layout.maxX);
    near(f.viewport.layout.panY, f.viewport.layout.maxY);
    for (const mode of ["zoom8", "constructor", "__proto__"]) {
        assert.equal(f.viewport.setMode(mode), false);
    }
    f.viewport.end(f.owner);
    f.viewport.begin({});
    assert.equal(f.viewport.mode, "fit");
    assert.deepEqual(f.backingWrites, []);
    f.viewport.dispose();
});

test("Fit does not enlarge a smaller display and correctly fits portrait desktops", () => {
    const f = surfaceFixture({ sourceWidth: 640, sourceHeight: 480, ratio: 2 });
    f.ready();
    near(f.viewport.layout.imageWidth, 320);
    near(f.viewport.layout.imageHeight, 240);
    near(f.viewport.layout.left, 440);
    near(f.viewport.layout.top, 280);
    f.source(1080, 1920);
    f.resize(800, 600);
    near(f.viewport.layout.imageWidth, 337.5);
    near(f.viewport.layout.imageHeight, 600);
    near(f.viewport.layout.left, 231.25);
    near(f.viewport.layout.top, 0);
    f.viewport.dispose();
});

test("Native-pixel pan is bounded for pixel, line, page and shifted wheel events while browser zoom remains local", () => {
    const f = surfaceFixture({ ratio: 2 });
    f.ready(); f.viewport.setMode("pixels");
    let y = f.viewport.layout.panY;
    assert.equal(wheel(f).defaultPrevented, true);
    near(f.viewport.layout.panY, y + 40);
    y = f.viewport.layout.panY;
    wheel(f, { deltaY: -2, deltaMode: 1 });
    near(f.viewport.layout.panY, y - 32);
    const x = f.viewport.layout.panX;
    wheel(f, { shiftKey: true, deltaY: 16 });
    near(f.viewport.layout.panX, x + 16);
    wheel(f, { deltaY: 9, deltaMode: 2 });
    near(f.viewport.layout.panY, f.viewport.layout.maxY);
    f.viewport.pan(-Number.MAX_VALUE, -Number.MAX_VALUE);
    near(f.viewport.layout.panX, 0); near(f.viewport.layout.panY, 0);
    f.viewport.pan(Number.MAX_VALUE, Number.MAX_VALUE);
    near(f.viewport.layout.panX, f.viewport.layout.maxX);
    near(f.viewport.layout.panY, f.viewport.layout.maxY);
    const before = { x: f.viewport.layout.panX, y: f.viewport.layout.panY };
    for (const invalid of [{ deltaY: Infinity }, { deltaX: NaN }, { deltaMode: 3 }, { ctrlKey: true }, { metaKey: true }, { altKey: true }]) {
        assert.equal(wheel(f, invalid).defaultPrevented, false);
        near(f.viewport.layout.panX, before.x); near(f.viewport.layout.panY, before.y);
    }
    assert.equal(f.viewport.pan(NaN, 1), false);
    f.viewport.setMode("fit");
    assert.equal(wheel(f).defaultPrevented, false);
    f.viewport.dispose();
});

test("Keyboard pan is confined to the usable actual-pixel surface and leaves reserved shortcuts alone", () => {
    const f = surfaceFixture();
    f.ready(); f.viewport.setMode("pixels");
    const key = (value, extra = {}) => f.event(f.canvas, "keydown", { key: value, ...extra });
    assert.equal(key("Home").defaultPrevented, true);
    near(f.viewport.layout.panX, 0); near(f.viewport.layout.panY, 0);
    key("ArrowRight"); key("ArrowDown");
    near(f.viewport.layout.panX, 40); near(f.viewport.layout.panY, 40);
    key("PageDown");
    near(f.viewport.layout.panY, 40 + 800 * 0.85);
    key("End");
    near(f.viewport.layout.panX, f.viewport.layout.maxX);
    near(f.viewport.layout.panY, f.viewport.layout.maxY);
    for (const value of ["w", "Tab", "Escape", "constructor", "__proto__"]) {
        assert.equal(key(value).defaultPrevented, false);
    }
    assert.equal(key("Home", { ctrlKey: true }).defaultPrevented, false);
    f.viewport.update(f.owner, false);
    assert.equal(key("Home").defaultPrevented, false);
    f.viewport.dispose();
});

test("A drag owns one original pointer and is released before end, focus loss and late events", () => {
    const f = surfaceFixture();
    f.ready(); f.viewport.setMode("pixels");
    assert.equal(down(f).defaultPrevented, true);
    assert.deepEqual(f.captures, [7]);
    const x = f.viewport.layout.panX, y = f.viewport.layout.panY;
    move(f, { pointerId: 99 });
    near(f.viewport.layout.panX, x);
    move(f);
    near(f.viewport.layout.panX, x - 20); near(f.viewport.layout.panY, y - 30);
    f.event(f.window, "blur");
    assert.equal(f.viewport.drag, null);
    assert.deepEqual(f.releases, [7]);
    assert.equal(move(f).defaultPrevented, false);
    down(f);
    assert.equal(f.viewport.end(f.owner), true);
    assert.equal(f.viewport.drag, null);
    assert.equal(f.releases.length, 2);
    const next = {};
    assert.equal(f.viewport.begin(next), true);
    assert.equal(f.viewport.update(next, true), true);
    f.viewport.setMode("pixels");
    const center = f.viewport.layout.panX;
    move(f);
    near(f.viewport.layout.panX, center, "an old captured gesture cannot pan its successor");
    assert.equal(f.viewport.update(f.owner, true), false);
    assert.equal(f.viewport.end(f.owner), false);
    assert.equal(down(f, { button: 1 }).defaultPrevented, false);
    assert.equal(down(f, { isPrimary: false }).defaultPrevented, false);
    f.viewport.dispose();
});

test("Readiness and hidden-page transitions stop local gestures without manufacturing another owner", () => {
    const f = surfaceFixture();
    assert.equal(f.viewport.setMode("pixels"), false);
    assert.equal(f.viewport.pan(1, 1), false);
    f.viewport.begin(f.owner);
    assert.equal(f.viewport.setMode("pixels"), false);
    f.viewport.update(f.owner, true);
    f.viewport.setMode("pixels"); down(f);
    f.document.hidden = true;
    f.event(f.document, "visibilitychange");
    assert.equal(f.viewport.drag, null);
    assert.equal(f.viewport.snapshot().ready, false);
    assert.equal(f.viewport.setMode("fit"), false);
    assert.equal(wheel(f).defaultPrevented, false);
    f.document.hidden = false;
    f.event(f.document, "visibilitychange");
    assert.equal(f.viewport.owner, f.owner);
    assert.equal(f.viewport.snapshot().ready, true);
    assert.equal(f.viewport.begin({}), false, "a new session cannot silently replace the original");
    f.viewport.dispose();
});

test("Resize and DPR changes retain the inspected source center but cancel the old pointer mapping", () => {
    const f = surfaceFixture({ ratio: 1.25 });
    f.ready(); f.viewport.setMode("pixels");
    f.viewport.pan(120, 80);
    const center = { x: f.viewport.centerX, y: f.viewport.centerY };
    down(f);
    f.resize(900, 600);
    assert.equal(f.viewport.drag, null);
    near(f.viewport.centerX, center.x); near(f.viewport.centerY, center.y);
    near(f.viewport.layout.panX, center.x * (3840 / 1.25) - 450);
    const oldQuery = f.queries.at(-1);
    f.window.devicePixelRatio = 1.5;
    f.event(oldQuery, "change");
    assert.equal(oldQuery.events.size, 0);
    near(f.viewport.layout.imageWidth, 2560);
    near(f.viewport.layout.imageHeight, 1440);
    near(f.viewport.layout.panX, center.x * 2560 - 450);
    near(f.viewport.layout.left * 1.5, Math.round(f.viewport.layout.left * 1.5));
    assert.equal(f.queries.at(-1).media, "(resolution: 1.5dppx)");
    f.viewport.dispose();
});

test("New decoded dimensions reset pan even if the surface was minimized during replacement", () => {
    const f = surfaceFixture();
    f.ready(); f.viewport.setMode("pixels"); f.viewport.pan(400, 200);
    f.resize(0, 0);
    assert.equal(f.viewport.layout, null);
    f.source(2560, 1440);
    f.resize(1000, 700);
    near(f.viewport.centerX, 0.5); near(f.viewport.centerY, 0.5);
    near(f.viewport.layout.panX, 780); near(f.viewport.layout.panY, 370);
    f.viewport.dispose();
});

test("Fullscreen owns the common video/cursor/control subtree and keeps one original native operation", async () => {
    const f = surfaceFixture();
    f.ready();
    assert.equal(f.viewport.toggleFullscreen(), true);
    assert.equal(f.requests[0].element, f.root);
    assert.equal(f.root.contains(f.canvas), true);
    assert.equal(f.root.contains(f.controls), true);
    assert.equal(f.viewport.toggleFullscreen(), false, "a pending request cannot be duplicated");
    f.requests[0].resolve(); await turn();
    assert.equal(f.viewport.snapshot().fullscreen, true);
    assert.equal(f.viewport.snapshot().fullscreenPending, false);
    assert.equal(f.viewport.toggleFullscreen(), true);
    assert.equal(f.exits.length, 1);
    f.exits[0].resolve(); await turn();
    assert.equal(f.viewport.snapshot().fullscreen, false);
    f.viewport.dispose();
});

test("Late fullscreen success is retired after disconnect and cannot authorize a successor fullscreen request", async () => {
    const f = surfaceFixture();
    f.ready(); f.viewport.toggleFullscreen();
    f.viewport.end(f.owner);
    const next = {};
    f.viewport.begin(next); f.viewport.update(next, true);
    f.viewport.setMode("pixels");
    assert.equal(f.viewport.toggleFullscreen(), false);
    f.requests[0].resolve(); await turn();
    assert.equal(f.exits.length, 1, "late native entry is explicitly exited");
    assert.equal(f.viewport.owner, next);
    assert.equal(f.viewport.mode, "pixels", "old completion does not change successor mode");
    assert.equal(f.viewport.snapshot().fullscreenPending, true);
    f.exits[0].resolve(); await turn();
    assert.equal(f.document.fullscreenElement, null);
    assert.equal(f.viewport.toggleFullscreen(), true, "another native request waits for positive exit completion");
    f.requests[1].reject(new Error("denied")); await turn();
    f.viewport.dispose();
});

test("Fullscreen denial and another element's fullscreen state never trigger a fabricated success or unrelated exit", async () => {
    const f = surfaceFixture();
    f.ready();
    const unrelated = {};
    f.document.fullscreenElement = unrelated;
    assert.equal(f.viewport.toggleFullscreen(), false);
    assert.equal(f.exits.length, 0);
    f.document.fullscreenElement = null;
    f.viewport.toggleFullscreen();
    f.requests[0].reject(new Error("user declined")); await turn();
    assert.equal(f.viewport.snapshot().fullscreen, false);
    assert.equal(f.viewport.snapshot().fullscreenFailed, true);
    assert.equal(f.viewport.snapshot().fullscreenPending, false);
    f.root.requestFullscreen = () => { throw new Error("unavailable"); };
    assert.equal(f.viewport.toggleFullscreen(), false);
    assert.equal(f.viewport.snapshot().fullscreenFailed, true);
    f.viewport.dispose();
});

test("Retired fullscreen cleanup failures stay with the old session rather than marking the new session failed", async () => {
    const f = surfaceFixture();
    f.ready(); f.viewport.toggleFullscreen(); f.viewport.end(f.owner);
    const next = {};
    f.viewport.begin(next); f.viewport.update(next, true);
    f.requests[0].resolve(); await turn();
    f.exits[0].reject(new Error("native cleanup rejected")); await turn();
    assert.equal(f.viewport.owner, next);
    assert.equal(f.viewport.snapshot().fullscreenFailed, false);
    assert.equal(f.viewport.toggleFullscreen(), true, "the current user may explicitly retry exiting the retained native surface");
    f.exits[1].resolve(); await turn();
    f.viewport.dispose();
});

test("Disposal releases native listeners and a later fullscreen completion without touching another view", async () => {
    const f = surfaceFixture();
    f.ready(); f.viewport.setMode("pixels"); down(f); f.viewport.toggleFullscreen();
    const resize = f.resizeObservers[0].callback;
    const mutation = f.mutationObservers[0].callback;
    f.viewport.dispose();
    assert.equal(f.viewport.closed, true);
    assert.equal(f.canvas.events.size, 0);
    assert.equal(f.window.events.size, 0);
    assert.equal(f.document.events.size, 0);
    assert.equal(f.window.visualViewport.events.size, 0);
    assert.equal(f.resizeObservers[0].targets.length, 0);
    assert.equal(f.mutationObservers[0].targets.length, 0);
    assert.equal(f.queries.at(-1).events.size, 0);
    const count = f.states.length;
    resize(); mutation(); move(f);
    assert.equal(f.states.length, count);
    f.requests[0].resolve(); await turn();
    assert.equal(f.exits.length, 1);
    f.exits[0].resolve(); await turn();
    assert.equal(f.document.fullscreenElement, null);
    assert.equal(f.states.length, count);
});

test("Actual-pixel and fitted transforms keep the confirmed cursor aligned and never revive an expired Rust projection", () => {
    const f = surfaceFixture({ ratio: 2 });
    f.ready();
    let queries = 0;
    let value = {
        revision: 1, shapeId: 3, width: 4, height: 6, hotspotX: 1, hotspotY: 2,
        x: 2000, y: 1000, displayWidth: 3840, displayHeight: 2160, scale1000: 1000,
    };
    const pixels = new Uint8Array(4 * 6 * 4).fill(128);
    const cursor = new f.window.FrankenCursor.ConfirmedCursor(f.canvas, () => { queries++; cursor.render(value, null); });
    cursor.render(value, pixels);
    f.viewport.setMode("pixels");
    assert.ok(queries > 0);
    near(parseFloat(cursor.layer.style.left), f.viewport.layout.left);
    near(parseFloat(cursor.layer.style.top), f.viewport.layout.top);
    near(parseFloat(cursor.layer.style.width), 1920);
    near(parseFloat(cursor.canvas.style.left), (2000 - 1) / 2);
    near(parseFloat(cursor.canvas.style.top), (1000 - 2) / 2);
    f.viewport.pan(60, 20);
    near(parseFloat(cursor.layer.style.left), f.viewport.layout.left);
    assert.equal(f.images.length, 1, "panning only repositions the existing small cursor bitmap");
    value = null;
    f.viewport.pan(-30, -10);
    assert.equal(cursor.layer.hidden, true);
    assert.equal(f.root.contains(cursor.layer), true, "fullscreen retains the cursor layer");
    cursor.close();
    const before = queries;
    f.viewport.pan(10, 0);
    assert.equal(queries, before, "retired cursor callback cannot follow another local transform");
    f.viewport.dispose();
});

test("Production application wires view controls to the original observer and fullscreens the common surface", async () => {
    const f = surfaceFixture({ ratio: 2 });
    f.viewport.dispose();
    let client;
    const calls = [];
    f.window.FrankenWss = {
        FrankenWssClient: class {
            constructor(callbacks) { this.callbacks = callbacks; this.closed = true; client = this; }
            async connect(role) { calls.push(["connect", role]); this.closed = false; }
            disconnect(reason) { calls.push(["disconnect", reason]); this.closed = true; }
            lifecycle(value) { calls.push(["lifecycle", value]); }
        },
    };
    f.loadApp();
    const button = (id) => f.document.getElementById(id);
    assert.equal(button("btn-pixels").disabled, true);
    f.event(button("btn-connect"), "click"); await turn();
    assert.deepEqual(calls.find((call) => call[0] === "connect"), ["connect", "observer"]);
    client.callbacks.onState({ state_label: "viewing", view_fresh: true }, { createReconnect: () => null });
    assert.equal(button("btn-pixels").disabled, false);
    assert.equal(button("btn-request-control").disabled, true);
    f.event(button("btn-pixels"), "click");
    assert.equal(button("btn-pixels").getAttribute("aria-pressed"), "true");
    near(parseFloat(f.canvas.style.width), 1920);
    assert.equal(f.canvas.width, 3840);
    f.event(button("btn-zoom4"), "click");
    assert.equal(button("btn-zoom4").getAttribute("aria-pressed"), "true");
    assert.equal(button("btn-pixels").getAttribute("aria-pressed"), "false");
    near(parseFloat(f.canvas.style.width), 7680);
    f.event(button("btn-zoom2"), "click");
    near(parseFloat(f.canvas.style.width), 3840);
    f.event(button("btn-fullscreen"), "click");
    assert.equal(f.requests[0].element, f.root);
    f.requests[0].resolve(); await turn();
    assert.equal(button("btn-fullscreen").textContent, "Exit fullscreen");
    f.event(button("btn-disconnect"), "click");
    assert.equal(button("btn-pixels").disabled, true);
    assert.equal(f.exits.length, 1);
    f.exits[0].resolve(); await turn();
    assert.equal(button("btn-fullscreen").textContent, "Fullscreen");
    assert.deepEqual(f.backingWrites, [], "the application view controls never touch decoded pixels");
});

test("A fullscreen request cannot regain local visibility after hide, blur or readiness loss", async () => {
    for (const kind of ["hidden", "blur", "readiness"]) {
        const f = surfaceFixture();
        f.ready(); f.viewport.toggleFullscreen();
        if (kind === "hidden") {
            f.document.hidden = true;
            f.event(f.document, "visibilitychange");
            f.document.hidden = false;
            f.event(f.document, "visibilitychange");
        } else if (kind === "blur") f.event(f.window, "blur");
        else {
            f.viewport.update(f.owner, false);
            f.viewport.update(f.owner, true);
        }
        f.requests[0].resolve(); await turn();
        assert.equal(f.exits.length, 1, kind + " retired the original fullscreen intent");
        f.exits[0].resolve(); await turn();
        assert.equal(f.document.fullscreenElement, null);
        assert.equal(f.viewport.owner, f.owner);
        f.viewport.dispose();
    }
});

test("Cursor bitmap cleanup remains retryable after an original native reset throws", () => {
    const f = surfaceFixture();
    let callbacks = 0;
    const cursor = new f.window.FrankenCursor.ConfirmedCursor(f.canvas, () => callbacks++);
    let width = 8, fail = true;
    Object.defineProperty(cursor.canvas, "width", {
        get: () => width,
        set: (value) => { if (fail) { fail = false; throw new Error("native reset failed"); } width = value; },
    });
    assert.throws(() => cursor.close(), /native reset failed/);
    assert.equal(cursor.closed, true, "callbacks are fenced before native work");
    assert.equal(cursor.disposed, false, "the original cleanup obligation is retained");
    assert.equal(f.stage.contains(cursor.layer), true);
    assert.equal(cursor.layer.hidden, true);
    cursor.changed();
    assert.equal(callbacks, 0);
    cursor.close();
    assert.equal(cursor.disposed, true);
    assert.equal(width, 1);
    assert.equal(cursor.canvas.height, 1);
    assert.equal(f.stage.contains(cursor.layer), false);
    cursor.close();
    f.viewport.dispose();
});

test("Cursor overlay cleanup retries its original layer after native removal throws", () => {
    const f = surfaceFixture();
    const cursor = new f.window.FrankenCursor.ConfirmedCursor(f.canvas, () => {});
    const remove = cursor.layer.remove.bind(cursor.layer);
    let calls = 0;
    cursor.layer.remove = () => {
        calls++;
        if (calls === 1) throw new Error("native removal failed");
        remove();
    };
    assert.throws(() => cursor.close(), /native removal failed/);
    assert.equal(cursor.closed, true);
    assert.equal(cursor.disposed, false);
    assert.equal(f.stage.contains(cursor.layer), true);
    cursor.close();
    assert.equal(cursor.disposed, true);
    assert.equal(f.stage.contains(cursor.layer), false);
    assert.equal(calls, 2);
    cursor.close();
    assert.equal(calls, 2, "positive disposal makes subsequent close idempotent");
    f.viewport.dispose();
});

test("fullscreen keeps local audio controls and disconnect inside the viewed surface", () => {
    const html = require("node:fs").readFileSync(require("node:path").join(__dirname, "../index.html"), "utf8");
    const main = html.match(/<main id="viewport-wrap">([\s\S]*?)<\/main>/)[1];
    for (const id of ["btn-disconnect", "audio-volume", "btn-mute-audio", "btn-stop-audio"]) {
        assert.ok(main.includes('id="' + id + '"'), id);
    }
});

test("local volume changes during mute apply on unmute and survive a reconnect", async () => {
    const f = surfaceFixture({ createViewport: false });
    let callbacks;
    const gains = [], preferences = [];
    f.window.FrankenWss = { FrankenWssClient: class {
        constructor(events) { callbacks = events; }
        connect(_role, options) { preferences.push(options); }
        lifecycle() {}
        disconnect() {}
    } };
    f.loadApp();
    const element = (id) => f.document.getElementById(id);
    element("enable-host-audio").checked = true;
    const volume = element("audio-volume"), mute = element("btn-mute-audio");
    f.event(element("btn-connect"), "click"); await turn();
    const active = { requested: true, selected: true, state_label: "ready" };
    const change = (gain) => { gains.push(gain); return true; };
    callbacks.onAudioState({ ...active, selected: false }, change);
    assert.equal(volume.disabled, true);
    f.event(mute, "click");
    assert.deepEqual(gains, []);
    callbacks.onAudioState(active, change);
    volume.value = "40"; f.event(volume, "input");
    f.event(mute, "click");
    assert.equal(mute.getAttribute("aria-pressed"), "true");
    volume.value = "15"; f.event(volume, "input");
    assert.equal(volume.getAttribute("aria-valuetext"), "15 percent");
    f.event(element("btn-disconnect"), "click");
    assert.equal(mute.disabled, true);
    f.event(mute, "click");
    f.event(element("btn-connect"), "click"); await turn();
    assert.equal(preferences[1].audioGain, 0);
    callbacks.onAudioState(active, change);
    f.event(mute, "click");
    assert.deepEqual(gains, [0.4, 0, 0, 0.15]);
    assert.equal(mute.getAttribute("aria-pressed"), "false");
});
