"use strict";
// Paint only the bounded, confirmed projection supplied by the original Rust
// session. This canvas never receives VideoFrames or emits presentation/input
// receipts. Its small backing store is independent of desktop resolution.
(function (global) {
    class ConfirmedCursor {
        constructor(viewport, changed) {
            this.viewport = viewport;
            this.parent = viewport.parentElement;
            this.closed = false;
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
            if (this.closed) return;
            this.closed = true;
            this.hide();
            if (this.resize) this.resize.disconnect();
            global.removeEventListener("resize", this.changed);
            this.canvas.width = this.canvas.height = 1;
            this.key = null;
            this.layer.remove();
        }
    }
    global.FrankenCursor = Object.freeze({ ConfirmedCursor });
})(window);
