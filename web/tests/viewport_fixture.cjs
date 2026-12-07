"use strict";
// Browser/DOM boundary only. Tests load the actual production surface and
// cursor modules; this fixture does not implement their layout or ownership.
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

class Events {
    constructor() { this.events = new Map(); this.listeners = new Map(); }
    addEventListener(name, listener) {
        if (!this.events.has(name)) this.events.set(name, new Set());
        this.events.get(name).add(listener);
        this.listeners.set(name, listener);
    }
    removeEventListener(name, listener) {
        this.events.get(name)?.delete(listener);
        if (this.events.get(name)?.size === 0) this.events.delete(name);
        if (this.listeners.get(name) === listener) {
            const remaining = [...(this.events.get(name) || [])];
            if (remaining.length) this.listeners.set(name, remaining.at(-1));
            else this.listeners.delete(name);
        }
    }
    dispatchEvent(event) {
        if (!event.target) event.target = this;
        event.currentTarget = this;
        if (!event.preventDefault) event.preventDefault = () => { event.defaultPrevented = true; };
        for (const listener of [...(this.events.get(event.type) || [])]) listener(event);
        return !event.defaultPrevented;
    }
}
function deferred() {
    let resolve, reject;
    const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
    return { promise, resolve, reject };
}
function surfaceFixture({ sourceWidth = 3840, sourceHeight = 2160, width = 1200, height = 800, ratio = 1, window: existingWindow, createViewport = true } = {}) {
    const document = new Events();
    document.hidden = false;
    document.fullscreenElement = null;
    document.fullscreenEnabled = true;
    document.hasFocus = () => true;
    const images = [], captures = [], releases = [], backingWrites = [], requests = [], exits = [];
    const resizeObservers = [], mutationObservers = [], queries = [], elements = new Map();
    const context = {
        createImageData(w, h) { return { data: new Uint8ClampedArray(w * h * 4) }; },
        putImageData(image, x, y) { images.push({ bytes: image.data.length, x, y }); },
    };
    class Element extends Events {
        constructor(id = "", tag = "div") {
            super();
            this.id = id; this.tagName = tag.toUpperCase(); this.ownerDocument = document;
            this.children = []; this.style = {}; this.attributes = new Map();
            this.classes = new Set(); this.hidden = false; this.disabled = false;
            this.scrollLeft = this.scrollTop = 0; this.clientWidth = this.clientHeight = 0;
            this.textContent = ""; this.width = this.height = 0;
            this.classList = {
                add: (...names) => names.forEach((name) => this.classes.add(name)),
                remove: (...names) => names.forEach((name) => this.classes.delete(name)),
                contains: (name) => this.classes.has(name),
            };
            this.rect = { left: 0, top: 0, width: 0, height: 0 };
            this.captured = new Set();
            if (id) elements.set(id, this);
        }
        appendChild(child) { child.parentElement = this; this.children.push(child); return child; }
        append(child) { return this.appendChild(child); }
        remove() {
            if (this.parentElement) this.parentElement.children = this.parentElement.children.filter((child) => child !== this);
            this.parentElement = null;
        }
        replaceChildren() { for (const child of this.children) child.parentElement = null; this.children = []; }
        contains(child) { return child === this || this.children.some((node) => node.contains(child)); }
        setAttribute(name, value) { this.attributes.set(name, String(value)); }
        getAttribute(name) { return this.attributes.get(name) ?? null; }
        getContext() { return context; }
        getBoundingClientRect() {
            if (this.id === "viewport") {
                const parent = this.parentElement.getBoundingClientRect();
                return {
                    left: parent.left + (parseFloat(this.style.left) || 0),
                    top: parent.top + (parseFloat(this.style.top) || 0),
                    width: parseFloat(this.style.width) || this.width,
                    height: parseFloat(this.style.height) || this.height,
                };
            }
            return { ...this.rect, width: this.clientWidth || this.rect.width, height: this.clientHeight || this.rect.height };
        }
        focus() { document.activeElement = this; }
        setPointerCapture(id) { this.captured.add(id); captures.push(id); }
        releasePointerCapture(id) { this.captured.delete(id); releases.push(id); }
        requestFullscreen() {
            const pending = deferred();
            requests.push({
                element: this,
                resolve: () => {
                    document.fullscreenElement = this;
                    document.dispatchEvent({ type: "fullscreenchange" });
                    pending.resolve();
                },
                reject: pending.reject,
            });
            return pending.promise;
        }
    }
    const root = new Element("viewport-wrap"), stage = new Element("viewport-stage");
    const canvas = new Element("viewport", "canvas");
    root.appendChild(stage); stage.appendChild(canvas);
    stage.clientWidth = width; stage.clientHeight = height;
    root.clientWidth = width; root.clientHeight = height + 40;
    let canvasWidth = sourceWidth, canvasHeight = sourceHeight;
    Object.defineProperties(canvas, {
        width: { get: () => canvasWidth, set: (value) => { canvasWidth = value; backingWrites.push(["width", value]); }, configurable: true },
        height: { get: () => canvasHeight, set: (value) => { canvasHeight = value; backingWrites.push(["height", value]); }, configurable: true },
    });
    const controls = new Element("view-controls");
    root.appendChild(controls);
    for (const id of ["btn-fit", "btn-pixels", "btn-zoom2", "btn-zoom4", "btn-fullscreen", "view-notice"]) controls.appendChild(new Element(id, "button"));
    document.getElementById = (id) => elements.get(id) || new Element(id);
    document.createElement = (tag) => new Element("", tag);
    document.exitFullscreen = () => {
        const pending = deferred();
        exits.push({
            resolve: () => {
                document.fullscreenElement = null;
                document.dispatchEvent({ type: "fullscreenchange" });
                pending.resolve();
            },
            reject: pending.reject,
        });
        return pending.promise;
    };
    const window = existingWindow || new Events();
    if (existingWindow) {
        window.events = new Map();
        window.listeners = new Map();
        for (const method of ["addEventListener", "removeEventListener", "dispatchEvent"]) {
            window[method] = Events.prototype[method].bind(window);
        }
    }
    Object.assign(window, {
        document, devicePixelRatio: ratio, visualViewport: new Events(),
        Event: class { constructor(type) { this.type = type; } },
        ResizeObserver: class {
            constructor(callback) { this.callback = callback; this.targets = []; resizeObservers.push(this); }
            observe(target) { this.targets.push(target); }
            disconnect() { this.targets = []; }
        },
        MutationObserver: class {
            constructor(callback) { this.callback = callback; this.targets = []; mutationObservers.push(this); }
            observe(target) { this.targets.push(target); }
            disconnect() { this.targets = []; }
        },
        matchMedia(query) { const result = new Events(); result.media = query; queries.push(result); return result; },
    });
    const environment = vm.createContext({ window, document, Uint8Array, Promise });
    vm.runInContext(fs.readFileSync(path.join(__dirname, "..", "cursor.js"), "utf8"), environment);
    const states = [];
    const viewport = createViewport
        ? new window.FrankenCursor.Viewport(canvas, (state) => states.push({ ...state }), root) : null;
    const event = (target, type, extra = {}) => {
        const value = { type, defaultPrevented: false, ...extra };
        target.dispatchEvent(value);
        return value;
    };
    const owner = {};
    const ready = () => { viewport.begin(owner); viewport.update(owner, true); return owner; };
    return {
        window, document, root, stage, canvas, controls, elements, viewport, owner, states, event, ready, environment,
        images, captures, releases, backingWrites, requests, exits, resizeObservers, mutationObservers, queries,
        resize(w, h) { stage.clientWidth = w; stage.clientHeight = h; event(window, "resize"); },
        source(w, h) { canvas.width = w; canvas.height = h; for (const observer of mutationObservers) observer.callback(); },
        loadApp() { vm.runInContext(fs.readFileSync(path.join(__dirname, "..", "app.js"), "utf8"), environment); },
    };
}
module.exports = { surfaceFixture, deferred };
