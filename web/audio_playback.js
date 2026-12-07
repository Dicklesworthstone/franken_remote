"use strict";
// Rust owns admission, generations, deadlines and credit. This boundary owns
// the original WebCodecs decoder, AudioData and Web Audio graph disposal.
(function (global) {
    const RATE = 48000, MAX_PACKETS = 4, MAX_PAYLOAD = 1275;
    const MAX_HORIZON_MS = 100, STARTUP_MS = 3000;
    class Playback {
        constructor(callbacks, options) {
            this.callbacks = callbacks || {};
            this.nowMs = options?.nowMs || (() => global.performance.now());
            this.media = this.context = this.gainNode = this.decoder = this.configuration = null;
            this.pending = new Map();
            this.outputs = new Set();
            this.nextStart = 0;
            this.lastSampleEnd = null;
            this.ready = this.configuring = this.retired = this.closing = false;
            this.closed = this.disposed = this.cleanupFailed = this.started = false;
            this.failure = this.timer = null;
        }
        _progress() { this.callbacks.onProgress?.(); }
        _fail(code) {
            if (!this.failure) {
                this.failure = code;
                this.callbacks.onError?.(code);
            }
            this.close();
        }
        // One gain stage also controls PCM already scheduled on this graph.
        setGain(level) {
            if (this.retired || !this.gainNode || !Number.isFinite(level) || level < 0 || level > 1) return false;
            try {
                this.gainNode.gain.value = level;
                return true;
            } catch (_) {
                this._fail("browser_audio_output_failed");
                return false;
            }
        }
        // Synchronous in Connect's click, before module or network awaits.
        start(level = 1) {
            if (this.started || this.retired) return false;
            this.started = true;
            if (!global.isSecureContext || typeof global.AudioDecoder !== "function"
                || typeof global.AudioDecoder.isConfigSupported !== "function"
                || typeof global.EncodedAudioChunk !== "function"
                || typeof global.AudioContext !== "function") {
                this._fail("browser_audio_unavailable");
                return false;
            }
            this.startupUntil = this.nowMs() + STARTUP_MS;
            this.timer = global.setTimeout(() => this._fail("browser_audio_startup_expired"), STARTUP_MS);
            try {
                const context = new global.AudioContext({ sampleRate: RATE, latencyHint: "interactive" });
                this.context = context;
                this.gainNode = context.createGain();
                if (!this.setGain(level)) {
                    this._fail("browser_audio_output_failed");
                    return false;
                }
                this.gainNode.connect(context.destination);
                context.onstatechange = () => {
                    if (this.context !== context || this.retired || !this.ready) return;
                    // An interrupted graph can retain scheduled PCM. Retire it
                    // before an output/device resume could replay that old work.
                    if (context.state !== "running") this._fail("browser_audio_output_suspended");
                };
                const resumed = context.resume();
                Promise.resolve(resumed).then(() => {
                    if (this.retired) return;
                    if (this.nowMs() >= this.startupUntil || this.context.state !== "running") {
                        this._fail("browser_audio_startup_expired");
                        return;
                    }
                    global.clearTimeout(this.timer);
                    this.timer = null;
                    this.ready = true;
                    this._progress();
                }, () => this._fail("browser_audio_gesture_required"));
                return true;
            } catch (_) {
                this._fail("browser_audio_unavailable");
                return false;
            }
        }
        bind(media) {
            if (this.media || !media) throw new Error("browser_audio_owner_invalid");
            this.media = media;
            if (this.closed && !this.disposed) {
                media.disposed();
                this.disposed = true;
            } else if (this.retired) this.close();
        }
        configure(p) {
            if (this.retired || !this.ready || !this.media) return;
            if (this.configuring || this.configuration) {
                this._fail("browser_audio_reconfiguration_required");
                return;
            }
            if (!p || !/^[1-9][0-9]{0,19}$/.test(p.generation)
                || ![1, 2].includes(p.channels) || p.sampleRate !== RATE
                || ![10, 20].includes(p.frameDurationMs)
                || !Number.isInteger(p.jitterTargetMs) || p.jitterTargetMs <= 0
                || p.jitterTargetMs + p.frameDurationMs > MAX_HORIZON_MS) {
                this._fail("browser_audio_configuration_invalid");
                return;
            }
            this.configuration = { ...p };
            this.configuring = true;
            const config = { codec: "opus", sampleRate: RATE, numberOfChannels: p.channels };
            Promise.resolve().then(() => this.retired ? null
                : global.AudioDecoder.isConfigSupported(config)).then((supported) => {
                if (this.retired) return;
                if (!supported?.supported || this.context.state !== "running") {
                    try { this.media.configured(p.generation, false); }
                    finally { this._fail("browser_audio_decoder_unsupported"); }
                    return;
                }
                this.decoder = new global.AudioDecoder({
                    output: (frame) => this._output(frame),
                    error: () => this._fail("browser_audio_decoder_failed"),
                });
                this.decoder.configure(config);
                if (!this.retired) this.media.configured(p.generation, true);
            }).catch(() => this._fail("browser_audio_decoder_failed")).finally(() => {
                this.configuring = false;
                if (this.retired) this.close();
                this._progress();
            });
        }
        get configured() {
            return !this.retired && !this.configuring && this.decoder?.state === "configured";
        }
        submit(p) {
            if (!this.configured) return false;
            const config = this.configuration;
            if (!p || !Number.isSafeInteger(p.callback) || p.callback <= 0
                || !Number.isSafeInteger(p.timestampUs) || p.timestampUs < 0
                || typeof p.timestampSamples !== "string" || !/^(0|[1-9][0-9]{0,19})$/.test(p.timestampSamples)
                || BigInt(p.timestampSamples) > 0xffffffffffffffffn
                || p.durationUs !== config.frameDurationMs * 1000
                || p.generation !== config.generation
                || p.channels !== config.channels || p.sampleRate !== RATE
                || p.frames !== config.frameDurationMs * RATE / 1000
                || !Array.isArray(p.payload) || p.payload.length === 0 || p.payload.length > MAX_PAYLOAD
                || p.payload.some((byte) => !Number.isInteger(byte) || byte < 0 || byte > 255)
                || this.pending.size >= MAX_PACKETS || this.decoder.decodeQueueSize >= MAX_PACKETS
                || Array.from(this.pending.values()).some((entry) =>
                    entry.packet.callback === p.callback || entry.packet.timestampUs === p.timestampUs)) {
                this._fail("browser_audio_packet_invalid");
                return false;
            }
            const entry = { packet: p, sample: BigInt(p.timestampSamples), source: null, started: false, ended: false };
            this.pending.set(p.timestampUs, entry);
            try {
                const admitted = this.media.canPlay(p.callback, 0);
                if (this.retired) return false;
                if (!admitted) {
                    this._release(entry);
                    return true;
                }
                this.decoder.decode(new global.EncodedAudioChunk({
                    type: "key", timestamp: p.timestampUs, duration: p.durationUs,
                    data: Uint8Array.from(p.payload),
                }));
                return !this.retired;
            } catch (_) {
                this._fail("browser_audio_decoder_failed");
                return false;
            }
        }
        _startTime(sample, current) {
            // The host sample counter and device clock have unrelated origins.
            // Subtract as integers before converting a bounded gap to seconds.
            if (this.lastSampleEnd !== null) {
                const gap = sample - this.lastSampleEnd;
                if (gap < 0n) return null;
                if (current - this.nextStart < MAX_HORIZON_MS / 1000) {
                    // At most one horizon may have elapsed plus one still ahead.
                    if (gap > BigInt(2 * MAX_HORIZON_MS * RATE / 1000)) return null;
                    const start = this.nextStart + Number(gap) / RATE;
                    return start >= current ? start : null;
                }
            }
            // First sound or a drained timeline. Rebuffer once; final authority
            // still has to cover this packet's full original playback deadline.
            return current + this.configuration.jitterTargetMs / 1000;
        }
        _closeFrame(frame) {
            try {
                frame.close();
                this.outputs.delete(frame);
                return true;
            } catch (_) { return false; }
        }
        _output(frame) {
            // A late callback still owns its actual native AudioData.
            this.outputs.add(frame);
            let entry, buffer, playable = false, invalid = false;
            try {
                entry = this.pending.get(frame.timestamp);
                if (this.retired) return;
                if (!entry || entry.source) { invalid = true; return; }
                const p = entry.packet;
                if (frame.sampleRate !== p.sampleRate || frame.numberOfChannels !== p.channels
                    || frame.numberOfFrames !== p.frames) { invalid = true; return; }
                if (!this.media.canPlay(p.callback, 0) || this.retired) return;
                buffer = this.context.createBuffer(p.channels, p.frames, RATE);
                for (let channel = 0; channel < p.channels; channel++) {
                    const data = buffer.getChannelData(channel);
                    frame.copyTo(data, { planeIndex: channel, format: "f32-planar" });
                    if (!data.every(Number.isFinite)) {
                        invalid = true;
                        return;
                    }
                }
                playable = true;
            } catch (_) { invalid = true; }
            finally {
                if (!this._closeFrame(frame)) this._fail("browser_audio_cleanup_incomplete");
                else if (invalid) this._fail("browser_audio_output_invalid");
                else if (entry && !entry.source && !playable && !this.retired) this._release(entry);
            }
            if (!playable || this.retired) return;
            try {
                if (this.context.state !== "running") {
                    this._fail("browser_audio_output_suspended");
                    return;
                }
                const source = this.context.createBufferSource();
                entry.source = source;
                source.buffer = buffer;
                source.connect(this.gainNode);
                const current = this.context.currentTime;
                const start = this._startTime(entry.sample, current);
                const end = start === null ? null : start + entry.packet.durationUs / 1000000;
                // Compare the horizon in device time first. Subtracting a
                // full 100 ms slot can produce 100.00000000000009 ms.
                const horizon = end === null || end > current + MAX_HORIZON_MS / 1000
                    ? 0 : Math.min(MAX_HORIZON_MS, (end - current) * 1000);
                // Final authorization follows native preparation and covers the
                // complete scheduled duration, not just the call to start().
                const authorized = Number.isFinite(current) && Number.isFinite(horizon) && horizon > 0
                    && this.media.canPlay(entry.packet.callback, horizon);
                if (this.retired) return;
                if (!authorized) {
                    source.disconnect();
                    source.buffer = null;
                    entry.source = null;
                    this._release(entry);
                    return;
                }
                source.onended = () => this._ended(entry);
                source.start(start);
                entry.started = true;
                this.nextStart = end;
                this.lastSampleEnd = entry.sample + BigInt(entry.packet.frames);
            } catch (_) { this._fail("browser_audio_output_failed"); }
        }
        _ended(entry) {
            if (this.retired || this.pending.get(entry.packet.timestampUs) !== entry) return;
            entry.ended = true;
            try {
                entry.source.onended = null;
                entry.source.disconnect();
                entry.source.buffer = null;
                entry.source = null;
                this._release(entry);
            } catch (_) { this._fail("browser_audio_cleanup_incomplete"); }
        }
        _release(entry) {
            if (this.pending.get(entry.packet.timestampUs) !== entry || entry.source) return;
            try {
                this.media.released(entry.packet.callback);
                this.pending.delete(entry.packet.timestampUs);
                this._progress();
            } catch (_) { this._fail("browser_audio_owner_invalid"); }
        }
        // Native close receipts, including a pending probe and failed disposal,
        // stay with this original owner. Time is never a cleanup receipt.
        close(retry) {
            this.retired = true;
            this.ready = false;
            if (this.timer !== null) global.clearTimeout(this.timer);
            this.timer = null;
            if (this.closing || this.closed || (this.cleanupFailed && !retry)) return this.closed;
            this.cleanupFailed = false;
            this.closing = true;
            try {
                // Attempt each independent native release. A retained decoder or
                // AudioData must never keep already scheduled sound playing.
                if (this.decoder && this.decoder.state !== "closed") {
                    try { this.decoder.close(); } catch (_) { /* still owned until closed */ }
                }
                for (const frame of this.outputs) {
                    this._closeFrame(frame);
                }
                for (const entry of this.pending.values()) {
                    if (entry.source) {
                        entry.source.onended = null;
                        // A failed start is still owned by this graph. A node
                        // failure must not prevent closing the whole context;
                        // its positive close is the final native receipt.
                        try { if (entry.started && !entry.ended) entry.source.stop(); } catch (_) {}
                        try { entry.source.disconnect(); } catch (_) {}
                    }
                }
                const operation = this.context && this.context.state !== "closed"
                    ? this.context.close() : Promise.resolve();
                Promise.resolve(operation).then(() => {
                    if (this.context && this.context.state !== "closed") throw new Error("audio graph retained");
                    if (this.outputs.size || (this.decoder && this.decoder.state !== "closed"))
                        throw new Error("audio decoder or data retained");
                    if (this.configuring) return;
                    if (this.media && !this.disposed) {
                        this.media.disposed();
                        this.disposed = true;
                    }
                    this.pending.clear();
                    if (this.context) this.context.onstatechange = null;
                    this.decoder = this.context = this.gainNode = null;
                    this.closed = true;
                }).catch(() => {
                    this.cleanupFailed = true;
                    this.failure ||= "browser_audio_cleanup_incomplete";
                }).finally(() => {
                    this.closing = false;
                    // Probe completion can race this close receipt. Neither
                    // continuation may leave the already-closed graph waiting
                    // for a later user action to acknowledge its disposal.
                    if (!this.closed && !this.cleanupFailed && !this.configuring
                        && (!this.context || this.context.state === "closed")) this.close();
                    this._progress();
                });
            } catch (_) {
                this.closing = false;
                this.cleanupFailed = true;
                this.failure ||= "browser_audio_cleanup_incomplete";
                this._progress();
            }
            return this.closed;
        }
    }
    global.FrankenAudio = Object.freeze({ Playback });
})(window);
