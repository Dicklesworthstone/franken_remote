"use strict";
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");
const test = require("node:test");
const { ioFixture, nextTurn } = require("./browser_fixture.cjs");
const source = fs.readFileSync(path.join(__dirname, "..", "cursor.js"), "utf8");

function dom(window = {}) {
    const events = new Map(), observers = [], images = [], layers = [];
    const context = {
        createImageData(width, height) { return { width, height, data: new Uint8ClampedArray(width * height * 4) }; },
        putImageData(image, x, y) { images.push({ width: image.width, height: image.height, data: [...image.data], x, y }); },
    };
    const node = () => ({
        style: {}, hidden: false, children: [], scrollLeft: 0, scrollTop: 0,
        setAttribute() {},
        appendChild(child) { child.parentElement = this; this.children.push(child); },
        remove() { this.parentElement.children = this.parentElement.children.filter((child) => child !== this); },
        getContext: () => context,
    });
    const parent = node();
    parent.getBoundingClientRect = () => ({ left: 100, top: 200, width: 1000, height: 800 });
    const viewport = node();
    viewport.width = 320;
    viewport.height = 240;
    let rect = { left: 150, top: 250, width: 640, height: 480 };
    viewport.getBoundingClientRect = () => rect;
    parent.appendChild(viewport);
    Object.assign(window, {
        document: { createElement(type) { const result = node(); if (type === "div") layers.push(result); return result; } },
        addEventListener: (name, callback) => events.set(name, callback),
        removeEventListener: (name, callback) => { if (events.get(name) === callback) events.delete(name); },
        ResizeObserver: class {
            constructor(callback) { this.callback = callback; this.targets = []; observers.push(this); }
            observe(target) { this.targets.push(target); }
            disconnect() { this.targets = []; }
        },
    });
    vm.runInNewContext(source, { window, Uint8Array });
    return { window, viewport, parent, context, images, layers, events, observers, setRect(value) { rect = value; } };
}
const projection = (extra = {}) => ({
    revision: 1, shapeId: 3, width: 4, height: 5, hotspotX: 1, hotspotY: 2,
    x: 10, y: 20, displayWidth: 320, displayHeight: 240, scale1000: 1000, fallback: false,
    ...extra,
});
const pixels = () => new Uint8Array(4 * 5 * 4).fill(127);

test("confirmed cursor uses the measured video rectangle and hotspot, clips at its edge, and keeps a small bitmap", () => {
    const d = dom();
    const cursor = new d.window.FrankenCursor.ConfirmedCursor(d.viewport, () => {});
    assert.equal(cursor.render(projection(), pixels()), true);
    assert.deepEqual({ ...cursor.layer.style }, { left: "50px", top: "50px", width: "640px", height: "480px" });
    assert.deepEqual({ ...cursor.canvas.style }, { left: "18px", top: "36px", width: "8px", height: "10px" });
    assert.equal(cursor.canvas.width, 4);
    assert.equal(cursor.canvas.height, 5);
    assert.equal(d.images.length, 1);
    assert.equal(cursor.needsPixels(projection()), false);
    cursor.render(projection({ x: 0, y: 0 }), null);
    assert.equal(cursor.canvas.style.left, "-2px", "the clipped layer retains the true hotspot at the left edge");
    assert.equal(cursor.canvas.style.top, "-4px");
    assert.equal(d.images.length, 1, "motion does not copy another RGBA image");
    cursor.render(projection({ revision: 2 }), pixels());
    assert.equal(d.images.length, 2, "a replaced shape ID refreshes its pixels");
    cursor.close();
});

test("resize obtains a fresh Rust projection; hidden, expired or malformed projections do not draw", () => {
    const d = dom();
    let value = projection(), queries = 0;
    const cursor = new d.window.FrankenCursor.ConfirmedCursor(d.viewport, () => { queries++; cursor.render(value, null); });
    cursor.render(value, pixels());
    d.setRect({ left: 200, top: 300, width: 320, height: 240 });
    d.observers[0].callback();
    assert.equal(queries, 1);
    assert.equal(cursor.canvas.style.left, "9px");
    assert.equal(cursor.canvas.style.top, "18px");
    value = null;
    d.events.get("resize")();
    assert.equal(cursor.layer.hidden, true, "resizing cannot revive an expired Rust observation");
    for (const invalid of [{ width: 257 }, { height: 0 }, { x: -1 }, { y: 240 }, { hotspotX: 4 }, { x: Infinity }]) {
        assert.equal(cursor.render(projection(invalid), pixels()), false);
        assert.equal(cursor.layer.hidden, true);
    }
    assert.equal(cursor.render(projection({ revision: 2 }), new Uint8Array(0)), false, "expiry between metadata and pixels fails closed");
    const callback = d.observers[0].callback;
    cursor.close();
    callback();
    assert.equal(queries, 2, "a retired observer cannot touch its replacement");
    assert.equal(d.events.size, 0);
    assert.equal(d.observers[0].targets.length, 0);
    assert.deepEqual(d.parent.children, [d.viewport]);
    assert.equal(cursor.canvas.width, 1);
});

test("production WSS cursor callbacks stay with their original attempt through hide, disconnect and reconnect", async () => {
    const f = ioFixture();
    const d = dom(f.window);
    const cursors = [];
    const client = new f.window.FrankenWss.FrankenWssClient({}, {
        canvas: d.viewport,
        createCursor(canvas, changed) { const cursor = new f.window.FrankenCursor.ConfirmedCursor(canvas, changed); cursors.push(cursor); return cursor; },
    });
    async function connect() {
        const opening = client.connect("observer");
        await nextTurn();
        const core = f.cores.at(-1);
        // These are DOM ownership stubs only. Actual Rust parsing, time,
        // capability and authority checks are in wasm_adapter.test.cjs.
        core.cursorCalls = 0;
        core.cursorSnapshot = () => { core.cursorCalls++; return core.visible && core.focused ? JSON.stringify(projection()) : "null"; };
        core.cursorPixels = () => pixels();
        f.sockets.at(-1).open();
        await opening;
        f.tick(101);
        return core;
    }
    const first = await connect();
    const old = cursors[0], lateResize = d.observers[0].callback;
    assert.equal(old.layer.hidden, false);
    client.lifecycle("focus_lost");
    assert.equal(old.layer.hidden, true);
    client.disconnect();
    assert.equal(old.closed, true);
    client.lifecycle("focus_gained");
    const second = await connect();
    const before = second.cursorCalls, retired = first.cursorCalls;
    lateResize();
    assert.equal(first.cursorCalls, retired);
    assert.equal(second.cursorCalls, before, "old native callback cannot route into the replacement Rust adapter");
    assert.equal(cursors[1].layer.hidden, false);
    client.disconnect();
    assert.equal(d.parent.children.length, 1);
});

test("a Rust getter failure from the native resize callback retires the original transport and cursor", async () => {
    const f = ioFixture();
    const d = dom(f.window);
    const refused = [];
    const client = new f.window.FrankenWss.FrankenWssClient({
        onRefused(error) { refused.push(error.code); },
    }, { canvas: d.viewport });
    const opening = client.connect("observer");
    await nextTurn();
    const core = f.cores[0];
    core.cursorSnapshot = () => JSON.stringify(projection());
    core.cursorPixels = () => pixels();
    f.sockets[0].open();
    await opening;
    f.tick(101);
    const callback = d.observers[0].callback;
    core.cursorSnapshot = () => { throw "browser_clock_invalid"; };
    callback();
    assert.deepEqual(refused, ["browser_clock_invalid"]);
    assert.equal(client.closed, true);
    assert.equal(core.freed, 1);
    assert.equal(d.layers[0].hidden, true);
    assert.equal(d.parent.children.length, 1);
    callback();
    assert.equal(core.freed, 1);
});
