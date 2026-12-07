"use strict";
// Paint only the bounded, confirmed projection supplied by the original Rust
// session. This canvas never receives VideoFrames or emits presentation/input
// receipts. Its small backing store is independent of desktop resolution.
(function (global) {
    // A local CSS projection of the original decoded canvas. This owner never
    // accepts VideoFrames, resizes a backing store, or emits input/freshness
    // receipts. Native pixels refer to the browser's current device pixel ratio.
    const pixelScales = new Map([["pixels", 1], ["zoom2", 2], ["zoom4", 4]]);
    class Viewport {
        constructor(canvas, changed = () => {}, fullscreenSurface = canvas.parentElement) {
            this.canvas = canvas;
            this.surface = canvas.parentElement;
            this.fullscreenSurface = fullscreenSurface;
            this.document = canvas.ownerDocument || global.document;
            if (!this.surface || !this.fullscreenSurface?.contains(canvas)) throw new Error("browser_canvas_unavailable");
            this.changed = changed;
            this.owner = null;
            this.ready = false;
            this.closed = false;
            this.mode = "fit";
            this.centerX = this.centerY = 0.5;
            this.layout = null;
            this.sourceSize = null;
            this.drag = null;
            this.fullscreenPending = null;
            this.fullscreenFailed = false;
            this.listeners = [];
            this.resizing = false;
            this.ratioQuery = null;
            this.ratio = 0;
            this._listen(global, "resize", () => this.refresh());
            this._listen(global, "blur", () => {
                this._releaseDrag();
                this._cancelFullscreenEntry();
            });
            this._listen(this.document, "visibilitychange", () => {
                if (this.document.hidden) {
                    this._releaseDrag();
                    this._cancelFullscreenEntry();
                }
                this.refresh();
            });
            this._listen(this.document, "fullscreenchange", () => {
                this._releaseDrag();
                this.refresh();
                if (!this.owner) this._exitRetiredFullscreen();
            });
            this._listen(canvas, "wheel", (event) => this._wheel(event), { passive: false });
            this._listen(canvas, "keydown", (event) => this._key(event));
            this._listen(canvas, "pointerdown", (event) => this._pointerDown(event));
            this._listen(canvas, "pointermove", (event) => this._pointerMove(event));
            this._listen(canvas, "pointerup", (event) => this._pointerEnd(event));
            this._listen(canvas, "pointercancel", (event) => this._pointerEnd(event));
            this._listen(canvas, "lostpointercapture", (event) => this._pointerEnd(event));
            this.resize = typeof global.ResizeObserver === "function"
                ? new global.ResizeObserver(() => this.refresh()) : null;
            this.resize?.observe(this.surface);
            this.resize?.observe(canvas);
            this.mutation = typeof global.MutationObserver === "function"
                ? new global.MutationObserver(() => this.refresh()) : null;
            this.mutation?.observe(canvas, { attributes: true, attributeFilter: ["width", "height"] });
            if (global.visualViewport) {
                this._listen(global.visualViewport, "resize", () => this.refresh());
                this._listen(global.visualViewport, "scroll", () => this.refresh());
            }
            this.refresh();
        }
        _listen(target, name, listener, options) {
            target.addEventListener(name, listener, options);
            this.listeners.push([target, name, listener, options]);
        }
        _usable() { return !this.closed && !!this.owner && this.ready && !this.document.hidden; }
        begin(owner) {
            if (this.closed || !owner || (this.owner && this.owner !== owner)) return false;
            if (this.owner === owner) return true;
            this._releaseDrag();
            this.owner = owner;
            this.ready = false;
            this.mode = "fit";
            this.centerX = this.centerY = 0.5;
            this.fullscreenFailed = false;
            this.refresh();
            return true;
        }
        update(owner, ready) {
            if (this.closed || this.owner !== owner) return false;
            this.ready = ready === true;
            if (!this.ready) {
                this._releaseDrag();
                this._cancelFullscreenEntry();
            }
            this.refresh();
            return true;
        }
        end(owner) {
            if (this.closed || !this.owner || this.owner !== owner) return false;
            this._releaseDrag();
            this.owner = null;
            this.ready = false;
            this.mode = "fit";
            this.centerX = this.centerY = 0.5;
            this.refresh();
            this._exitRetiredFullscreen(owner);
            return true;
        }
        setMode(mode) {
            if (!this._usable() || (mode !== "fit" && !pixelScales.has(mode))) return false;
            this._releaseDrag();
            this.mode = mode;
            this.refresh();
            return true;
        }
        snapshot() {
            return {
                ready: this._usable(), mode: this.mode,
                pannable: this._usable() && this.mode !== "fit"
                    && !!this.layout && (this.layout.maxX > 0 || this.layout.maxY > 0),
                fullscreen: this.document.fullscreenElement === this.fullscreenSurface,
                fullscreenAvailable: typeof this.fullscreenSurface.requestFullscreen === "function"
                    && typeof this.document.exitFullscreen === "function"
                    && this.document.fullscreenEnabled !== false,
                fullscreenPending: !!this.fullscreenPending,
                fullscreenFailed: this.fullscreenFailed,
            };
        }
        _watchRatio(ratio) {
            if (ratio === this.ratio) return;
            this.ratio = ratio;
            if (this.ratioQuery) {
                this.ratioQuery.removeEventListener("change", this.ratioChanged);
                this.ratioQuery = null;
            }
            if (typeof global.matchMedia !== "function") return;
            const query = global.matchMedia("(resolution: " + ratio + "dppx)");
            if (typeof query.addEventListener !== "function") return;
            this.ratioChanged = () => this.refresh();
            query.addEventListener("change", this.ratioChanged);
            this.ratioQuery = query;
        }
        refresh() {
            if (this.closed || this.resizing) return;
            this.resizing = true;
            let geometryChanged = false;
            try {
                const ratio = Number.isFinite(global.devicePixelRatio) && global.devicePixelRatio > 0
                    ? global.devicePixelRatio : 1;
                this._watchRatio(ratio);
                const width = this.canvas.width, height = this.canvas.height;
                const availableWidth = this.surface.clientWidth, availableHeight = this.surface.clientHeight;
                const validSource = [width, height].every((value) => Number.isSafeInteger(value) && value > 0);
                if (validSource && (!this.sourceSize || this.sourceSize[0] !== width || this.sourceSize[1] !== height)) {
                    this._releaseDrag();
                    this.centerX = this.centerY = 0.5;
                    this.sourceSize = [width, height];
                }
                const valid = validSource
                    && [availableWidth, availableHeight].every((value) => Number.isFinite(value) && value > 0);
                if (!valid) {
                    this._releaseDrag();
                    this.layout = null;
                    return;
                }
                const old = this.layout;
                const scale = this.mode === "fit"
                    ? Math.min(1 / ratio, availableWidth / width, availableHeight / height)
                    : pixelScales.get(this.mode) / ratio;
                const imageWidth = width * scale, imageHeight = height * scale;
                if (![scale, imageWidth, imageHeight].every((value) => Number.isFinite(value) && value > 0)) {
                    this._releaseDrag();
                    this.layout = null;
                    return;
                }
                const maxX = Math.max(0, imageWidth - availableWidth);
                const maxY = Math.max(0, imageHeight - availableHeight);
                const clamp = (value, maximum) => Math.max(0, Math.min(value, maximum));
                const panX = clamp(this.centerX * imageWidth - availableWidth / 2, maxX);
                const panY = clamp(this.centerY * imageHeight - availableHeight / 2, maxY);
                let left = maxX ? -panX : (availableWidth - imageWidth) / 2;
                let top = maxY ? -panY : (availableHeight - imageHeight) / 2;
                if (this.mode !== "fit") {
                    // Keep the bitmap origin on the browser's device-pixel grid.
                    // The enclosing surface clips a possible subpixel edge.
                    const rect = this.surface.getBoundingClientRect();
                    if (Number.isFinite(rect.left) && Number.isFinite(rect.top)) {
                        left = Math.round((rect.left + left) * ratio) / ratio - rect.left;
                        top = Math.round((rect.top + top) * ratio) / ratio - rect.top;
                    }
                }
                const next = {
                    sourceWidth: width, sourceHeight: height, ratio, scale,
                    width: availableWidth, height: availableHeight,
                    imageWidth, imageHeight, maxX, maxY, panX, panY, left, top,
                };
                if (old && (old.sourceWidth !== width || old.sourceHeight !== height
                    || old.ratio !== ratio || old.width !== availableWidth || old.height !== availableHeight)) {
                    this._releaseDrag();
                }
                geometryChanged = !old || Object.keys(next).some((key) => old[key] !== next[key]);
                this.layout = next;
                const styles = {
                    position: "absolute", maxWidth: "none", maxHeight: "none",
                    width: imageWidth + "px", height: imageHeight + "px",
                    left: left + "px", top: top + "px",
                    imageRendering: this.mode === "fit" ? "auto" : "pixelated",
                    cursor: this.snapshot().pannable ? (this.drag ? "grabbing" : "grab") : "",
                    touchAction: this.snapshot().pannable ? "pinch-zoom" : "auto",
                };
                for (const [name, value] of Object.entries(styles)) {
                    if (this.canvas.style[name] !== value) this.canvas.style[name] = value;
                }
            } finally {
                this.resizing = false;
                if (geometryChanged) {
                    // The cursor must ask its original Rust owner again. A local
                    // transform cannot revive a previously expired observation.
                    this.canvas.dispatchEvent(new global.Event("frankenviewportchange"));
                }
                this.changed(this.snapshot());
            }
        }
        pan(dx, dy) {
            if (!this._usable() || this.mode === "fit" || !this.layout
                || !Number.isFinite(dx) || !Number.isFinite(dy)) return false;
            const view = this.layout;
            const x = Math.max(0, Math.min(view.maxX, view.panX + dx));
            const y = Math.max(0, Math.min(view.maxY, view.panY + dy));
            if (x === view.panX && y === view.panY) return false;
            if (view.maxX > 0) this.centerX = (x + view.width / 2) / view.imageWidth;
            if (view.maxY > 0) this.centerY = (y + view.height / 2) / view.imageHeight;
            this.refresh();
            return true;
        }
        _wheel(event) {
            if (!this.snapshot().pannable || event.ctrlKey || event.metaKey || event.altKey
                || ![0, 1, 2].includes(event.deltaMode)) return;
            let x = event.deltaX, y = event.deltaY;
            if (!Number.isFinite(x) || !Number.isFinite(y)) return;
            const view = this.layout;
            if (event.deltaMode === 1) { x *= 16; y *= 16; }
            else if (event.deltaMode === 2) { x *= view.width; y *= view.height; }
            if (event.shiftKey && x === 0) { x = y; y = 0; }
            this.pan(Math.max(-view.width, Math.min(x, view.width)),
                Math.max(-view.height, Math.min(y, view.height)));
            event.preventDefault();
        }
        _key(event) {
            if (!this.snapshot().pannable || event.ctrlKey || event.metaKey || event.altKey) return;
            const view = this.layout;
            const steps = {
                ArrowLeft: [-40, 0], ArrowRight: [40, 0], ArrowUp: [0, -40], ArrowDown: [0, 40],
                PageUp: [0, -view.height * 0.85], PageDown: [0, view.height * 0.85],
                Home: [-view.maxX, -view.maxY], End: [view.maxX, view.maxY],
            };
            const step = Object.hasOwn(steps, event.key) ? steps[event.key] : null;
            if (!step) return;
            this.pan(...step);
            event.preventDefault();
        }
        _pointerDown(event) {
            if (!this.snapshot().pannable || this.drag || event.button !== 0 || event.isPrimary === false
                || !Number.isFinite(event.clientX) || !Number.isFinite(event.clientY)) return;
            this.drag = { owner: this.owner, id: event.pointerId, x: event.clientX, y: event.clientY };
            try { this.canvas.setPointerCapture(event.pointerId); }
            catch (_) { this.drag = null; return; }
            if (!this._usable() || !this.drag || this.drag.owner !== this.owner) {
                this._releaseDrag(); return;
            }
            this.canvas.focus({ preventScroll: true });
            event.preventDefault();
            this.refresh();
        }
        _pointerMove(event) {
            const drag = this.drag;
            if (!drag || drag.id !== event.pointerId) return;
            if (!this._usable() || drag.owner !== this.owner || (event.buttons & 1) === 0
                || !Number.isFinite(event.clientX) || !Number.isFinite(event.clientY)) {
                this._releaseDrag(); return;
            }
            const x = drag.x - event.clientX, y = drag.y - event.clientY;
            drag.x = event.clientX; drag.y = event.clientY;
            this.pan(x, y);
            event.preventDefault();
        }
        _pointerEnd(event) {
            if (this.drag && this.drag.id === event.pointerId) {
                this._releaseDrag();
                this.refresh();
            }
        }
        _releaseDrag() {
            const drag = this.drag;
            this.drag = null;
            if (!drag) return;
            try { this.canvas.releasePointerCapture(drag.id); } catch (_) {}
            this.canvas.style.cursor = this.snapshot().pannable ? "grab" : "";
        }
        _cancelFullscreenEntry() {
            if (this.fullscreenPending?.action === "enter") this.fullscreenPending.retired = true;
        }
        toggleFullscreen() {
            if (!this._usable() || this.fullscreenPending || !this.snapshot().fullscreenAvailable) return false;
            if (this.document.fullscreenElement && this.document.fullscreenElement !== this.fullscreenSurface) return false;
            return this._fullscreen(this.document.fullscreenElement === this.fullscreenSurface ? "exit" : "enter");
        }
        _fullscreen(action, owner = this.owner) {
            if (this.fullscreenPending) return false;
            const operation = { owner, action };
            this.fullscreenPending = operation;
            if (owner === this.owner) this.fullscreenFailed = false;
            const settle = (failed) => {
                if (this.fullscreenPending !== operation) return;
                this.fullscreenPending = null;
                if (!this.closed && operation.owner === this.owner) this.fullscreenFailed = failed;
                if (action === "enter" && (this.closed || operation.retired || operation.owner !== this.owner)) {
                    this._exitRetiredFullscreen(operation.owner);
                }
                this.refresh();
            };
            try {
                const pending = action === "enter" ? this.fullscreenSurface.requestFullscreen() : this.document.exitFullscreen();
                Promise.resolve(pending).then(() => settle(false), () => settle(true));
            } catch (_) { settle(true); return false; }
            this.changed(this.snapshot());
            return true;
        }
        _exitRetiredFullscreen(owner = null) {
            if (!this.fullscreenPending && this.document.fullscreenElement === this.fullscreenSurface
                && typeof this.document.exitFullscreen === "function") this._fullscreen("exit", owner);
        }
        dispose() {
            if (this.closed) return;
            if (this.owner) this.end(this.owner);
            this.closed = true;
            this._releaseDrag();
            this.resize?.disconnect();
            this.mutation?.disconnect();
            if (this.ratioQuery) this.ratioQuery.removeEventListener("change", this.ratioChanged);
            this.ratioQuery = null;
            for (const [target, name, listener, options] of this.listeners) target.removeEventListener(name, listener, options);
            this.listeners = [];
            this.changed = () => {};
            this._exitRetiredFullscreen();
        }
    }

    class ConfirmedCursor {
        constructor(viewport, changed) {
            this.viewport = viewport;
            this.parent = viewport.parentElement;
            this.closed = false;
            this.disposed = false;
            this.key = null;
            this.layer = global.document.createElement("div");
            this.layer.className = "remote-cursor-layer";
            this.layer.setAttribute("aria-hidden", "true");
            this.layer.hidden = true;
            this.canvas = global.document.createElement("canvas");
            this.canvas.className = "remote-cursor";
            this.canvas.width = this.canvas.height = 1;
            this.context = this.canvas.getContext("2d", { alpha: true });
            if (!this.context || !this.parent) throw new Error("browser_canvas_unavailable");
            this.layer.appendChild(this.canvas);
            this.parent.appendChild(this.layer);
            this.changed = () => { if (!this.closed) changed(); };
            this.resize = null;
            try {
                this.resize = typeof global.ResizeObserver === "function" ? new global.ResizeObserver(this.changed) : null;
                if (this.resize) {
                    this.resize.observe(viewport);
                    this.resize.observe(this.parent);
                }
                global.addEventListener("resize", this.changed);
                viewport.addEventListener?.("frankenviewportchange", this.changed);
            } catch (error) {
                this.close();
                throw error;
            }
        }
        needsPixels(value) {
            return this.key !== `${value.revision}:${value.shapeId}`;
        }
        hide() { this.layer.hidden = true; }
        render(value, pixels) {
            if (this.closed) return false;
            if (!value) { this.hide(); return false; }
            const { width, height, hotspotX, hotspotY, x, y, displayWidth, displayHeight, scale1000 } = value;
            const integers = [width, height, hotspotX, hotspotY, x, y, displayWidth, displayHeight, scale1000];
            if (!integers.every(Number.isSafeInteger) || width < 1 || width > 256 || height < 1 || height > 256
                || hotspotX < 0 || hotspotX >= width || hotspotY < 0 || hotspotY >= height
                || x < 0 || y < 0 || x >= displayWidth || y >= displayHeight || scale1000 < 1 || scale1000 > 10000) {
                this.hide(); return false;
            }
            if (this.needsPixels(value)) {
                // Rust may have expired the sample between metadata and pixels.
                if (!(pixels instanceof Uint8Array) || pixels.byteLength !== width * height * 4) {
                    this.hide(); return false;
                }
                this.canvas.width = width;
                this.canvas.height = height;
                const image = this.context.createImageData(width, height);
                image.data.set(pixels);
                this.context.putImageData(image, 0, 0);
                this.key = `${value.revision}:${value.shapeId}`;
            }
            const viewport = this.viewport.getBoundingClientRect();
            const parent = this.parent.getBoundingClientRect();
            if (![viewport.width, viewport.height, viewport.left, viewport.top, parent.left, parent.top].every(Number.isFinite)
                || viewport.width <= 0 || viewport.height <= 0) {
                this.hide(); return false;
            }
            // The video canvas has no padding/border and draws the complete
            // selected native display. Its measured rectangle includes fitting
            // and browser zoom. Clip the cursor at that rectangle, not at the
            // wider letterboxed viewport container.
            const sx = viewport.width / displayWidth, sy = viewport.height / displayHeight;
            const scale = scale1000 / 1000;
            Object.assign(this.layer.style, {
                left: `${viewport.left - parent.left + this.parent.scrollLeft}px`,
                top: `${viewport.top - parent.top + this.parent.scrollTop}px`,
                width: `${viewport.width}px`, height: `${viewport.height}px`,
            });
            Object.assign(this.canvas.style, {
                left: `${(x - hotspotX * scale) * sx}px`,
                top: `${(y - hotspotY * scale) * sy}px`,
                width: `${width * scale * sx}px`, height: `${height * scale * sy}px`,
            });
            this.layer.hidden = false;
            return true;
        }
        close() {
            // Fence callbacks before native disposal, but retain cleanup custody
            // if a browser operation throws. A later close retries the exact
            // original resources until every release has completed.
            if (this.disposed) return;
            this.closed = true;
            this.hide();
            if (this.resize) this.resize.disconnect();
            global.removeEventListener("resize", this.changed);
            this.viewport.removeEventListener?.("frankenviewportchange", this.changed);
            this.canvas.width = this.canvas.height = 1;
            this.key = null;
            this.layer.remove();
            this.disposed = true;
        }
    }
    global.FrankenCursor = Object.freeze({ ConfirmedCursor, Viewport });
})(window);
