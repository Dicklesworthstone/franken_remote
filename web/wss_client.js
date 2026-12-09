"use strict";
// Browser I/O only. The actual Rust/WASM adapter owns bootstrap validation,
// canonical wire bytes, startup deadlines, refusal parsing and session state.
// Socket readiness never grants observation, media readiness or input authority.
(function (global) {
    // Package I/O must also settle before a Rust adapter exists. This watchdog
    // never replaces or extends the Rust handshake deadline from startedMs.
    const CLIENT_LOAD_TIMEOUT_MS = 15000;
    // WebSocket error carries no close code. Fence the session immediately,
    // then allow its original native close event one second to identify loss.
    const CLOSE_RECEIPT_TIMEOUT_MS = 1000;

    function failure(value, fallback) {
        const code = typeof value === "string" && /^[a-z][a-z0-9_]{1,79}$/.test(value)
            ? value
            : value && typeof value.code === "string" && /^[a-z][a-z0-9_]{1,79}$/.test(value.code)
                ? value.code : fallback;
        const descriptions = {
            browser_https_required: "Browser sessions require same-origin HTTPS.",
            browser_session_unavailable: "This host cannot provide a browser desktop session yet.",
            browser_client_unavailable: "The host browser client package is unavailable.",
            browser_client_load_timeout: "The browser client package did not finish loading. Reload to try again.",
            browser_client_version_mismatch: "The browser client files do not match. Reload after updating the host.",
            browser_connection_cancelled: "Connection attempt was cancelled.",
            browser_transport_lost: "The network connection to the host was interrupted.",
            browser_transport_closed: "The host closed the browser connection.",
            browser_transport_cleanup_incomplete: "The previous browser connection is still closing. Wait for it to close before connecting again.",
            browser_transport_failed: "The browser transport could not connect.",
            browser_observation_expired: "The host did not confirm continued viewing before its original deadline. Connect again to request a fresh session.",
            browser_approval_expired: "The host did not approve this connection before its original deadline. Connect again to make a new request.",
            host_local_approval_denied: "The host declined this viewing request.",
            host_approval_expired: "The viewing request expired before local approval completed.",
            browser_display_selection_expired: "Display selection did not finish before the connection's original deadline. Connect again to choose a display.",
            browser_display_selection_invalid: "The display selection no longer matches this session. Connect again to choose from a fresh display list.",
            browser_picture_unavailable: "This host cannot send the requested video size. Choose Native resolution or update the host, then connect again.",
            browser_picture_invalid: "The requested video size is invalid. Choose a listed size before connecting.",
            browser_no_displays: "The approved host session has no displays available to share.",
            browser_bootstrap_http_error: "The host refused browser session bootstrap.",
            browser_bootstrap_too_large: "The host bootstrap response exceeded the browser limit.",
            browser_bootstrap_unreadable: "The host bootstrap response could not be read.",
            browser_control_too_large: "The host control record exceeded the browser limit.",
            browser_media_record_invalid: "The desktop media stream was refused. Reconnect to start a fresh session.",
            browser_audio_cleanup_incomplete: "The previous audio output is still closing. Wait for its native cleanup before connecting again.",
            browser_media_cleanup_incomplete: "The browser has not confirmed decoder cleanup. Reload this page before reconnecting.",
            browser_recovery_expired: "The desktop could not recover its video before the recovery deadline. Connect again.",
            browser_recovery_limit: "The browser decoder has failed repeatedly. Connect again after checking HEVC support.",
            browser_video_too_large: "The host media record exceeded the negotiated limit.",
            browser_transport_congested: "The browser control connection could not remain responsive.",
            browser_canvas_unavailable: "The desktop canvas is unavailable.",
            browser_canvas_cleanup_incomplete: "The browser has not cleared the previous desktop. Reload this page before reconnecting.",
        };
        const error = new Error(descriptions[code] || "Browser session refused (" + code + ").");
        error.code = code;
        return error;
    }

    function cancelled() {
        return failure("browser_connection_cancelled");
    }

    class FrankenWssClient {
        constructor(callbacks, options) {
            this.callbacks = callbacks || {};
            const config = options || {};
            this.createAdapter = config.createAdapter || ((signal) => global.FrankenRust.createAdapter(signal));
            this.nowMs = config.nowMs || (() => global.performance.now());
            this.controlSocket = null;
            this.videoSocket = null;
            this.audioSocket = null;
            this.retiredAttempt = null;
            this.pendingClose = null;
            this.canvas = config.canvas || null;
            this.cursorAvailable = typeof config.createCursor === "function" || Boolean(global.FrankenCursor);
            this.createCursor = config.createCursor || ((canvas, changed) =>
                global.FrankenCursor ? new global.FrankenCursor.ConfirmedCursor(canvas, changed) : null);
            this.createPlayer = config.createPlayer || ((canvas, callbacks, media) =>
                new global.FrankenHevc.WebCodecsHevcPlayer(canvas, callbacks, media, { nowMs: this.nowMs }));
            this.createAudio = config.createAudio || ((callbacks) => global.FrankenAudio
                ? new global.FrankenAudio.Playback(callbacks, { nowMs: this.nowMs }) : null);
            this.closed = true;
            this.connectionAttempt = null;
            this.visible = true;
            this.focused = true;
        }

        get cleanupPending() { return this.retiredAttempt !== null; }

        retryCleanup() { this._cleanupAttempt(this.retiredAttempt, true); }

        _owns(attempt) {
            return attempt !== null && this.connectionAttempt === attempt && !this.closed;
        }

        // Native imports and response readers may settle after abort. Settle the
        // caller promptly, and check ownership again before using late results.
        _wait(attempt, operation) {
            return new Promise((resolve, reject) => {
                const signal = attempt.abort.signal;
                const aborted = () => reject(cancelled());
                if (signal.aborted) {
                    reject(cancelled());
                    Promise.resolve(operation).catch(() => {});
                    return;
                }
                signal.addEventListener("abort", aborted, { once: true });
                Promise.resolve(operation).then((value) => {
                    signal.removeEventListener("abort", aborted);
                    if (this._owns(attempt)) resolve(value);
                    else reject(cancelled());
                }, (error) => {
                    signal.removeEventListener("abort", aborted);
                    reject(this._owns(attempt) ? error : cancelled());
                });
            });
        }

        _state(attempt) {
            if (!this._owns(attempt) || !attempt.binding) return;
            const snapshot = JSON.parse(attempt.binding.core.snapshot());
            if (typeof this.callbacks.onState === "function") {
                // Every action closes over this original transport owner. A
                // detached old picker must never target a replacement adapter.
                this.callbacks.onState(snapshot, {
                    selectDisplay: (index) => this._selectDisplay(attempt, index),
                    createReconnect: () => this._owns(attempt)
                        ? attempt.binding?.createReconnect?.() ?? null : null,
                });
            }
            // A terminal Rust snapshot still belongs in the page, but its
            // retired token cannot authorize another cursor read. Otherwise
            // cancellation from that read masks the original host refusal.
            if (snapshot.attempt === attempt.token) this._paintCursor(attempt);
            this._audioState(attempt);
        }

        _paintCursor(attempt) {
            if (!this._owns(attempt) || !attempt.binding || !this.canvas || attempt.cursorUnavailable || !this.cursorAvailable) return;
            const core = attempt.binding.core;
            let value, pixels = null;
            try {
                value = JSON.parse(core.cursorSnapshot(attempt.token, this.nowMs()));
                if (!attempt.cursor && !value) return;
                if (value && (!attempt.cursor || attempt.cursor.needsPixels(value))) {
                    pixels = core.cursorPixels(attempt.token, value.revision, this.nowMs());
                }
            } catch (error) {
                // ResizeObserver is also an entry point. A retired/expired
                // Rust owner must close its transport and original overlay.
                this._end(attempt, failure(error, "browser_media_record_invalid"), true);
                return;
            }
            try {
                if (!attempt.cursor) attempt.cursor = this.createCursor(this.canvas, () => this._paintCursor(attempt));
                if (!attempt.cursor) return;
                attempt.cursor.render(value, pixels);
            } catch (_) {
                // A local overlay failure cannot grant authority or interrupt
                // observation. Its original DOM owner is retired immediately.
                if (attempt.cursor) attempt.cursor.close();
                attempt.cursor = null;
                attempt.cursorUnavailable = true;
            }
        }

        _selectDisplay(attempt, index) {
            if (!this._owns(attempt) || !attempt.binding) return false;
            try {
                attempt.binding.core.selectDisplay(attempt.token, index, this.nowMs());
                this._pump(attempt);
                this._state(attempt);
                return this._owns(attempt);
            } catch (error) {
                this._end(attempt, failure(error, "browser_display_selection_invalid"), true);
                return false;
            }
        }

        async _bootstrapBody(response, attempt) {
            const maximum = attempt.binding.maxBootstrapBytes;
            const length = response.headers && response.headers.get("content-length");
            if (length !== null && length !== undefined
                && (!/^[0-9]+$/.test(length) || Number(length) > maximum)) {
                throw failure("browser_bootstrap_too_large");
            }
            if (!response.body || typeof response.body.getReader !== "function") {
                throw failure("browser_bootstrap_unreadable");
            }
            const reader = response.body.getReader();
            attempt.reader = reader;
            const output = new Uint8Array(maximum);
            let used = 0;
            try {
                while (true) {
                    const chunk = await this._wait(attempt, reader.read());
                    if (chunk.done) break;
                    if (!(chunk.value instanceof Uint8Array) || chunk.value.byteLength > maximum - used) {
                        throw failure("browser_bootstrap_too_large");
                    }
                    output.set(chunk.value, used);
                    used += chunk.value.byteLength;
                }
                return new TextDecoder("utf-8", { fatal: true }).decode(output.subarray(0, used));
            } finally {
                if (attempt.reader === reader) attempt.reader = null;
                try { Promise.resolve(reader.cancel()).catch(() => {}); } catch (_) {}
                try { reader.releaseLock(); } catch (_) {}
            }
        }

        async connect(role, preferences) {
            this.disconnect();
            if (this.retiredAttempt) {
                throw failure(this.retiredAttempt.sockets.size
                    ? "browser_transport_cleanup_incomplete"
                    : !this.retiredAttempt.canvasCleared ? "browser_canvas_cleanup_incomplete"
                        : this.retiredAttempt.audio && !this.retiredAttempt.audio.closed
                            ? "browser_audio_cleanup_incomplete" : "browser_media_cleanup_incomplete");
            }
            const attempt = {
                abort: new global.AbortController(),
                binding: null,
                token: null,
                reader: null,
                timer: null,
                loadingTimer: null,
                rejectOpen: null,
                failure: null,
                startedMs: this.nowMs(),
                player: null, configuring: false, pumping: false, cleaning: false, videoStarted: false,
                cursor: null, cursorUnavailable: false,
                sockets: new Set(), retiring: false,
                canvas: this.canvas, canvasCleared: !this.canvas,
                canvasHidden: false, canvasVisibility: "",
                audio: null, audioRequested: preferences?.audio === true,
                audioFailure: null, audioStarted: false, audioStopped: false,
                audioSocket: null, audioPumping: false,
                // Snapshot the user choice before package/bootstrap awaits.
                // Rust validates and freezes it into this original negotiation.
                picture: preferences?.picture == null ? null : {
                    width: preferences.picture.width, height: preferences.picture.height,
                },
            };
            this.connectionAttempt = attempt;
            this.closed = false;
            try {
                if (global.location.protocol !== "https:") throw failure("browser_https_required");
                if (attempt.audioRequested) this._startAudio(attempt, preferences?.audioGain);
                attempt.loadingTimer = global.setTimeout(() => {
                    this._end(attempt, failure("browser_client_load_timeout"), true);
                }, CLIENT_LOAD_TIMEOUT_MS);
                const binding = await this._wait(attempt, Promise.resolve().then(() => this.createAdapter(attempt.abort.signal)).then((loaded) => {
                    if (!this._owns(attempt)) {
                        loaded.core.free();
                        throw cancelled();
                    }
                    attempt.binding = loaded;
                    return loaded;
                }));
                global.clearTimeout(attempt.loadingTimer);
                attempt.loadingTimer = null;
                attempt.token = binding.core.begin(role || "observer", attempt.startedMs);
                if (attempt.picture) {
                    binding.core.requestPicture(attempt.token, attempt.picture.width,
                        attempt.picture.height, this.nowMs());
                }
                if (attempt.audioRequested) {
                    binding.core.requestAudio(attempt.token, !attempt.audioFailure, this.nowMs());
                    if (attempt.audio) this._bindAudio(attempt);
                }
                binding.core.lifecycle(attempt.token, this.visible ? "visible" : "hidden", this.nowMs());
                binding.core.lifecycle(attempt.token, this.focused ? "focus_gained" : "focus_lost", this.nowMs());
                this._state(attempt);
                if (!this._owns(attempt)) throw cancelled();
                attempt.timer = global.setInterval(() => {
                    if (!this._owns(attempt)) return;
                    try {
                        binding.core.tick(attempt.token, this.nowMs());
                        this._pump(attempt);
                        this._state(attempt);
                    } catch (error) {
                        this._end(attempt, failure(error, "browser_handshake_expired"), true);
                    }
                }, 100);
                const response = await this._wait(attempt, global.fetch("/api/session/bootstrap", {
                    method: "POST",
                    credentials: "same-origin",
                    cache: "no-store",
                    signal: attempt.abort.signal,
                    headers: { "Content-Type": "application/json" },
                    body: binding.core.bootstrapRequest(attempt.token),
                }));
                if (!response.ok) throw failure("browser_bootstrap_http_error");
                const body = await this._bootstrapBody(response, attempt);
                if (!this._owns(attempt)) throw cancelled();
                try {
                    binding.core.acceptBootstrap(attempt.token, body, this.nowMs());
                } catch (reason) {
                    if (reason !== "browser_session_busy") throw reason;
                    const error = failure("browser_session_busy");
                    error.bootstrapBusy = true;
                    attempt.failure = error;
                    throw error;
                }
                this._state(attempt);
                await this._openControl(attempt);
            } catch (error) {
                const current = this._owns(attempt);
                if (current) this.disconnect();
                if (current && error === attempt.failure) throw error;
                throw current ? failure(error, "browser_bootstrap_unreadable") : attempt.failure || cancelled();
            }
        }

        _openControl(attempt) {
            if (!this._owns(attempt)) return Promise.reject(cancelled());
            return new Promise((resolve, reject) => {
                const socket = this._trackSocket(attempt,
                    new global.WebSocket("wss://" + global.location.host + "/ws/control"));
                socket.binaryType = "arraybuffer";
                this.controlSocket = socket;
                let settled = false;
                const ownsSocket = () => this._owns(attempt) && this.controlSocket === socket;
                attempt.rejectOpen = (error) => {
                    if (settled) return;
                    settled = true;
                    reject(error);
                };
                socket.onopen = () => {
                    if (!ownsSocket()) return;
                    try {
                        const hello = attempt.binding.core.clientHello(attempt.token, this.nowMs());
                        this._send(socket, hello);
                        this._state(attempt);
                    } catch (error) {
                        this._end(attempt, failure(error, "browser_handshake_failed"), true);
                        return;
                    }
                    if (!ownsSocket()) return;
                    settled = true;
                    attempt.rejectOpen = null;
                    resolve();
                };
                socket.onmessage = (event) => {
                    if (!ownsSocket()) return;
                    if (!(event.data instanceof ArrayBuffer)
                        || event.data.byteLength > attempt.binding.maxControlRecordBytes) {
                        this._end(attempt, failure("browser_control_too_large"), true);
                        return;
                    }
                    try {
                        const reason = attempt.binding.core.receiveControl(
                            attempt.token, new Uint8Array(event.data), this.nowMs()
                        );
                        this._state(attempt);
                        if (reason) this._end(attempt, failure(reason, "browser_host_refused"), true);
                        else this._pump(attempt);
                    } catch (error) {
                        this._end(attempt, failure(error, "browser_control_invalid"), true);
                    }
                };
                socket.onerror = () => {
                    if (ownsSocket()) this._socketError(attempt, socket);
                };
            });
        }

        _trackSocket(attempt, socket) {
            // One control, one video and an explicitly selected audio handle.
            // Retirement keeps their original, independent native custody.
            attempt.sockets.add(socket);
            socket.onclose = (event) => this._socketClosed(attempt, socket, event);
            return socket;
        }

        _socketError(attempt, socket) {
            if (!this._owns(attempt)) return;
            const pending = {
                attempt, socket, errorAtMs: this.nowMs(), timer: null, rejectOpen: attempt.rejectOpen,
            };
            attempt.rejectOpen = null;
            this.pendingClose = pending;
            pending.timer = global.setTimeout(() => {
                this._finishClose(pending, "browser_transport_failed");
            }, CLOSE_RECEIPT_TIMEOUT_MS);
            this._retireAttempt();
        }

        _finishClose(pending, code, closedAtMs) {
            if (this.pendingClose !== pending) return;
            this.pendingClose = null;
            global.clearTimeout(pending.timer);
            const error = failure(code || "browser_connection_cancelled");
            pending.attempt.failure = error;
            pending.rejectOpen?.(error);
            // A terminal close event may reenter through native cleanup. Only
            // the first receipt is allowed to resolve this original cause.
            try {
                if (code) this.callbacks.onClosed?.(code, closedAtMs);
            } finally {
                this._cleanupAttempt(pending.attempt);
            }
        }

        _socketClosed(attempt, socket, event) {
            // Neither onerror, close() returning, nor CLOSING proves disposal.
            // A duplicate old callback cannot affect a replacement's owner.
            const pending = this.pendingClose;
            const awaitingReceipt = pending?.attempt === attempt && pending.socket === socket;
            if (awaitingReceipt && !event) return;
            if (socket.readyState !== 3 || !attempt.sockets.delete(socket)) return;
            socket.onopen = socket.onmessage = socket.onerror = socket.onclose = null;
            const now = this.nowMs();
            const abnormal = event?.code === 1006 && event.isTrusted === true
                && Number.isFinite(now) && now >= attempt.startedMs;
            if (awaitingReceipt) {
                const elapsed = now - pending.errorAtMs;
                const lost = abnormal && pending.errorAtMs >= attempt.startedMs
                    && elapsed >= 0 && elapsed < CLOSE_RECEIPT_TIMEOUT_MS;
                this._finishClose(pending, lost ? "browser_transport_lost" : "browser_transport_failed", lost ? now : undefined);
            } else if (this._owns(attempt)) {
                if (attempt.audioSocket === socket) this._stopAudio(attempt, "browser_audio_transport_closed");
                else this._end(attempt, failure(abnormal ? "browser_transport_lost" : "browser_transport_closed"), false, abnormal ? now : undefined);
            } else this._cleanupAttempt(attempt);
        }

        _send(socket, bytes) {
            // This is only local transport admission, never receiver credit.
            // Cumulative credit comes exclusively from Rust after original
            // receive/native resource disposal.
            if (!socket || socket.readyState !== 1
                || !(bytes instanceof Uint8Array) || bytes.byteLength > 4096
                || Number(socket.bufferedAmount || 0) + bytes.byteLength > 32768) {
                throw failure("browser_transport_congested");
            }
            socket.send(bytes);
        }

        _pump(attempt) {
            if (!this._owns(attempt) || !attempt.binding || attempt.pumping) return;
            attempt.pumping = true;
            try {
                const core = attempt.binding.core;
                if (this.controlSocket && this.controlSocket.readyState === 1) {
                    for (let i = 0; i < 8 && this._owns(attempt); ++i) {
                        const bytes = core.takeControl(attempt.token, this.nowMs());
                        if (!bytes) break;
                        this._send(this.controlSocket, bytes);
                        core.controlQueued(attempt.token, this.nowMs());
                    }
                }
                if (!this._owns(attempt)) return;
                this._pumpAudio(attempt);
                if (core.needsVideo() && !attempt.videoStarted) this._openVideo(attempt);
                if (this.videoSocket && this.videoSocket.readyState === 1) {
                    for (let i = 0; i < 2 && this._owns(attempt); ++i) {
                        const bytes = core.takeVideoFeedback(attempt.token, this.nowMs());
                        if (!bytes) break;
                        this._send(this.videoSocket, bytes);
                    }
                }
                const mediaState = JSON.parse(core.desktopSnapshot());
                if ((mediaState.stage === "needs_recovery" || mediaState.stage === "awaiting_recovery")
                    && attempt.player && !attempt.configuring) {
                    const original = attempt.player;
                    // reset may reenter through original output-disposal receipts.
                    // An unfinished close remains charged; the original recovery
                    // deadline keeps running while later pump turns retry cleanup.
                    const clean = original.reset();
                    if (!this._owns(attempt) || attempt.player !== original) return;
                    if (!clean) return;
                    attempt.player = null;
                }
                if (core.configurationReady() && !attempt.configuring && !attempt.player) this._configurePlayer(attempt);
                if (this._owns(attempt) && attempt.player && attempt.player.configured && !attempt.configuring) {
                    const chunk = core.takeVideoChunk(attempt.token, this.nowMs());
                    if (chunk) {
                        const result = attempt.player.submitPreparedChunk(chunk);
                        if (!result.admitted) {
                            const stage = JSON.parse(core.desktopSnapshot()).stage;
                            // A synchronous native decode failure has already
                            // fenced its exact decoder through media.reclaim.
                            // Other admission failures remain terminal.
                            if (result.reason !== "decode_submit_failed"
                                || (stage !== "needs_recovery" && stage !== "awaiting_recovery")) {
                                throw failure(result.reason, "browser_media_record_invalid");
                            }
                        }
                    }
                }
            } catch (error) {
                // An output callback can expire Rust authority before this
                // pump reads its token. Preserve that original typed refusal;
                // positive frame/decoder disposal still runs during teardown.
                if (error === "browser_connection_cancelled") {
                    try {
                        const refusal = JSON.parse(attempt.binding.core.snapshot()).refusal_code;
                        if (typeof refusal === "string") error = refusal;
                    } catch (_) {}
                }
                this._end(attempt, failure(error, "browser_media_record_invalid"), true);
            } finally {
                attempt.pumping = false;
            }
        }


        _startAudio(attempt, initialGain) {
            const progress = () => {
                if (this._owns(attempt)) {
                    this._pumpAudio(attempt);
                    this._audioState(attempt);
                } else this._cleanupAttempt(attempt);
            };
            attempt.audio = this.createAudio({
                onProgress: progress,
                onError: (code) => this._stopAudio(attempt, code),
            });
            attempt.setGain = (level) => this._owns(attempt) && !attempt.audioStopped
                && !!attempt.audio?.setGain(level);
            if (!attempt.audio || !attempt.audio.start(initialGain)) {
                this._stopAudio(attempt, attempt.audioFailure || "browser_audio_unavailable");
            }
        }

        _bindAudio(attempt) {
            const core = attempt.binding.core;
            attempt.audio.bind({
                configured: (generation, accepted) => {
                    core.audioConfigured(attempt.token, generation, accepted, this.nowMs());
                    this._pumpAudio(attempt);
                },
                canPlay: (callback, horizon) => this._owns(attempt) && !attempt.audioStopped
                    && core.audioCanPlay(attempt.token, callback, this.nowMs(), horizon),
                released: (callback) => core.audioReleased(attempt.token, callback, this.nowMs()),
                disposed: () => core.audioDisposed(attempt.token, this.nowMs()),
            });
        }

        _audioState(attempt) {
            if (!this._owns(attempt) || typeof this.callbacks.onAudioState !== "function") return;
            let state = { requested: attempt.audioRequested, selected: false, state_label: "disabled" };
            if (attempt.binding && attempt.token !== null && attempt.audioRequested) {
                try { state = JSON.parse(attempt.binding.core.audioSnapshot(attempt.token, this.nowMs())); }
                catch (_) {}
            }
            if (attempt.audioFailure) state = { ...state, state_label: "stopped", refusal_code: attempt.audioFailure };
            this.callbacks.onAudioState(state, attempt.setGain);
        }

        _stopAudio(attempt, code) {
            if (!attempt) return;
            attempt.audioFailure ||= code || "browser_audio_stopped";
            const wasStopped = attempt.audioStopped;
            attempt.audioStopped = true;
            if (!wasStopped && attempt.binding && attempt.token !== null) {
                try { attempt.binding.core.stopAudio(attempt.token, this.nowMs()); } catch (_) {}
            }
            if (attempt.audio && !attempt.audio.closed) attempt.audio.close();
            const socket = attempt.audioSocket;
            if (socket) {
                socket.onopen = socket.onmessage = socket.onerror = null;
                try {
                    if (socket.readyState === 0 || socket.readyState === 1) socket.close(1000, "audio_retired");
                    this._socketClosed(attempt, socket);
                } catch (_) {}
            }
            this._audioState(attempt);
        }

        stopAudio() {
            if (this._owns(this.connectionAttempt)) this._stopAudio(this.connectionAttempt, "browser_audio_user_stopped");
        }

        _pumpAudio(attempt) {
            if (!this._owns(attempt) || !attempt.binding || attempt.token === null || !attempt.audioRequested
                || attempt.audioStopped || attempt.audioPumping) return;
            attempt.audioPumping = true;
            try {
                const core = attempt.binding.core;
                const state = JSON.parse(core.audioSnapshot(attempt.token, this.nowMs()));
                if (state.refusal_code || state.state_label === "stopped") {
                    this._stopAudio(attempt, state.refusal_code || "browser_audio_stopped");
                    return;
                }
                if (!attempt.audioStarted) {
                    const attach = core.takeAudioAttach(attempt.token, this.nowMs());
                    if (attach) this._openAudio(attempt, attach);
                }
                if (attempt.audioSocket?.readyState === 1) {
                    for (let i = 0; i < 4 && this._owns(attempt) && !attempt.audioStopped; i++) {
                        const bytes = core.takeAudioControl(attempt.token, this.nowMs());
                        if (!bytes) break;
                        this._send(attempt.audioSocket, bytes);
                        core.audioControlQueued(attempt.token, this.nowMs());
                    }
                }
                if (attempt.audio?.ready && !attempt.audio.configuring && !attempt.audio.configuration) {
                    const config = core.takeAudioConfiguration(attempt.token, this.nowMs());
                    if (config) attempt.audio.configure(JSON.parse(config));
                }
                if (attempt.audio?.configured) {
                    for (let i = 0; i < 4 && !attempt.audioStopped; i++) {
                        const packet = core.takeAudioPacket(attempt.token, this.nowMs());
                        if (!packet) break;
                        if (!attempt.audio.submit(JSON.parse(packet))) break;
                    }
                }
            } catch (error) {
                this._stopAudio(attempt, failure(error, "browser_audio_record_invalid").code);
            } finally { attempt.audioPumping = false; }
        }

        _openAudio(attempt, attach) {
            if (!this._owns(attempt) || attempt.audioStarted || attempt.audioStopped) return;
            attempt.audioStarted = true;
            const socket = this._trackSocket(attempt,
                new global.WebSocket("wss://" + global.location.host + "/ws/audio-down"));
            socket.binaryType = "arraybuffer";
            attempt.audioSocket = this.audioSocket = socket;
            const owns = () => this._owns(attempt) && attempt.audioSocket === socket && !attempt.audioStopped;
            socket.onopen = () => {
                if (!owns()) return;
                try {
                    // Rust consumed the original one-use attachment. A delayed
                    // native open cannot manufacture another deadline or ticket.
                    const state = JSON.parse(attempt.binding.core.audioSnapshot(attempt.token, this.nowMs()));
                    if (state.refusal_code) throw state.refusal_code;
                    this._send(socket, attach);
                } catch (error) { this._stopAudio(attempt, failure(error, "browser_audio_transport_failed").code); }
            };
            socket.onmessage = (event) => {
                if (!owns()) return;
                if (!(event.data instanceof ArrayBuffer)
                    || event.data.byteLength > attempt.binding.maxAudioRecordBytes) {
                    this._stopAudio(attempt, "browser_audio_record_too_large");
                    return;
                }
                try {
                    attempt.binding.core.receiveAudio(attempt.token, new Uint8Array(event.data), this.nowMs());
                    this._pumpAudio(attempt);
                    this._audioState(attempt);
                } catch (error) { this._stopAudio(attempt, failure(error, "browser_audio_record_invalid").code); }
            };
            socket.onerror = () => { if (owns()) this._stopAudio(attempt, "browser_audio_transport_failed"); };
        }

        _openVideo(attempt) {
            if (!this._owns(attempt) || attempt.videoStarted) return;
            attempt.videoStarted = true;
            const socket = this._trackSocket(attempt,
                new global.WebSocket("wss://" + global.location.host + "/ws/video"));
            socket.binaryType = "arraybuffer";
            this.videoSocket = socket;
            const owns = () => this._owns(attempt) && this.videoSocket === socket;
            socket.onopen = () => {
                if (!owns()) return;
                try {
                    const bytes = attempt.binding.core.videoAttach(attempt.token, this.nowMs());
                    this._send(socket, bytes);
                } catch (error) { this._end(attempt, failure(error, "browser_media_record_invalid"), true); }
            };
            socket.onmessage = (event) => {
                if (!owns()) return;
                if (!(event.data instanceof ArrayBuffer)
                    || event.data.byteLength > attempt.binding.maxVideoRecordBytes) {
                    this._end(attempt, failure("browser_video_too_large"), true);
                    return;
                }
                try {
                    attempt.binding.core.receiveVideo(attempt.token,
                        new Uint8Array(event.data), this.nowMs());
                    // The pump must positively retire the original decoder
                    // before a successor configuration can construct a player.
                    this._pump(attempt);
                    this._state(attempt);
                } catch (error) { this._end(attempt, failure(error, "browser_media_record_invalid"), true); }
            };
            socket.onerror = () => { if (owns()) this._socketError(attempt, socket); };
        }

        _configurePlayer(attempt) {
            if (!this._owns(attempt) || attempt.configuring || attempt.player || !attempt.canvas) {
                throw failure("browser_canvas_unavailable");
            }
            const core = attempt.binding.core;
            // The original Rust session is also the media owner. The local HEVC
            // probe's independent MediaAdapter is never used for remote frames.
            const media = {
                maxConfigurationBytes: () => attempt.binding.maxVideoRecordBytes,
                prepareConfiguration: () => core.prepareDesktopConfiguration(),
                decoderConfigured: (decoder) => core.desktopConfigured(decoder, this.nowMs()),
                output: (decoder, callback) => core.desktopOutput(decoder, callback, this.nowMs()),
                canPresent: (decoder, callback, now) => core.desktopCanPresent(decoder, callback, now),
                presented: (decoder, callback, now, visible) => core.desktopPresented(decoder, callback, now, visible),
                frameClosed: (decoder, callback) => core.desktopFrameClosed(decoder, callback, this.nowMs()),
                decoderClosed: (decoder) => core.desktopDecoderClosed(decoder),
                reclaim: (decoder) => core.desktopReclaim(decoder, this.nowMs()),
                retire: () => core.desktopRetire(),
                quarantine: () => core.desktopQuarantine(),
                snapshot: () => core.desktopSnapshot(),
            };
            const progress = () => {
                if (this._owns(attempt)) {
                    this._pump(attempt);
                    this._state(attempt);
                } else this._cleanupAttempt(attempt);
            };
            attempt.player = this.createPlayer(attempt.canvas, {
                onConfigured: progress,
                onFirstFrameDecoded: progress,
                onFramePresented: progress,
                onFrameClosed: progress,
                onDecoderReclaimed: (code) => {
                    if (!this._owns(attempt)) return;
                    const state = JSON.parse(core.desktopSnapshot());
                    if (state.stage === "needs_recovery" || state.stage === "awaiting_recovery") {
                        progress();
                    } else this._end(attempt, failure(code, "browser_media_record_invalid"), true);
                },
            }, media);
            attempt.player.setVisible(this.visible);
            const parameters = JSON.parse(core.configurationParameters());
            parameters.hvcc = Uint8Array.from(parameters.hvcc);
            attempt.configuring = true;
            // A native isConfigSupported promise cannot be aborted. Its actual
            // decoder owner stays retained until this original promise settles.
            const player = attempt.player;
            Promise.resolve().then(() => {
                if (!this._owns(attempt)) return { supported: false, cancelled: true };
                return player.configure(parameters);
            }).then((result) => {
                if (!this._owns(attempt)) return;
                if (!result.supported) {
                    this._end(attempt, failure(result.code, "browser_media_record_invalid"), true);
                }
            }, (error) => {
                if (this._owns(attempt)) this._end(attempt, failure(error, "browser_media_record_invalid"), true);
            }).finally(() => {
                attempt.configuring = false;
                if (this._owns(attempt)) {
                    this._pump(attempt);
                    this._state(attempt);
                } else this._cleanupAttempt(attempt);
            });
        }

        _clearCanvas(attempt) {
            if (!attempt || attempt.canvasCleared) return true;
            if (this.retiredAttempt !== attempt || this._owns(attempt)) return false;
            const canvas = attempt.canvas;
            try {
                // Reassigning the original width clears the complete backing
                // bitmap, including transformed/clipped or lost 2D contexts.
                // Keep geometry unchanged; this is no native-frame receipt.
                const width = canvas.width;
                if (!Number.isSafeInteger(width) || width < 0) throw new Error("invalid canvas");
                canvas.width = width;
                if (canvas.width !== width) throw new Error("canvas reset failed");
                if (attempt.canvasHidden) canvas.style.visibility = attempt.canvasVisibility;
                attempt.canvasHidden = false;
                attempt.canvasCleared = true;
                return true;
            } catch (_) {
                // Hide a failed reset and retain this original cleanup slot.
                // Neither a hide nor its failure proves bitmap disposal, even
                // if the decoder, sockets and WASM owner are already disposed.
                try {
                    if (!attempt.canvasHidden) {
                        attempt.canvasVisibility = canvas.style.visibility || "";
                        attempt.canvasHidden = true;
                    }
                    canvas.style.visibility = "hidden";
                } catch (_) {}
                return false;
            }
        }

        _cleanupAttempt(attempt, retryAudio) {
            if (!attempt || attempt.cleaning || attempt.retiring || this._owns(attempt)
                || this.retiredAttempt !== attempt) return;
            attempt.cleaning = true;
            try {
                this._clearCanvas(attempt);
                for (const socket of attempt.sockets) {
                    // Retire all data callbacks immediately; the sole remaining
                    // callback only acknowledges this exact native socket close.
                    socket.onopen = socket.onmessage = socket.onerror = null;
                    if (this.pendingClose?.socket === socket) continue;
                    try {
                        if (socket.readyState === 0 || socket.readyState === 1) {
                            socket.close(1000, "connection_retired");
                        }
                        this._socketClosed(attempt, socket);
                    } catch (_) {
                        // Unknown close outcome retains custody. A subsequent
                        // explicit attempt may retry; elapsed time never frees it.
                    }
                }
                if (attempt.cursor) {
                    try {
                        attempt.cursor.close();
                        attempt.cursor = null;
                    } catch (_) {}
                }
                if (attempt.audio && !attempt.audio.closed) attempt.audio.close(retryAudio);
                if (attempt.binding) {
                    try {
                        const nativeClosed = !attempt.player || attempt.player.reset();
                        const snapshot = JSON.parse(attempt.binding.core.desktopSnapshot());
                        if (nativeClosed && (!attempt.audio || attempt.audio.closed)
                            && !attempt.configuring && !snapshot.quarantined
                            && snapshot.retainedDecoders === 0 && snapshot.inflightFrames === 0) {
                            attempt.binding.core.free();
                            attempt.binding = null;
                            attempt.player = null;
                        }
                    } catch (_) {}
                }
            } finally { attempt.cleaning = false; }
            // Native decoder and transport disposal are independent receipts.
            // Free the WASM owner promptly, but never forget closing sockets.
            if (!attempt.binding && !attempt.cursor && !attempt.configuring
                && (!attempt.audio || attempt.audio.closed) && attempt.canvasCleared
                && attempt.sockets.size === 0 && this.retiredAttempt === attempt) {
                this.retiredAttempt = null;
                this.callbacks.onCleanupComplete?.();
            }
        }

        _end(attempt, error, refusal, lostAtMs) {
            if (!this._owns(attempt)) return;
            attempt.failure = error;
            if (attempt.rejectOpen) attempt.rejectOpen(error);
            this.disconnect();
            if (refusal && typeof this.callbacks.onRefused === "function") {
                this.callbacks.onRefused(error);
            } else if (typeof this.callbacks.onClosed === "function") {
                this.callbacks.onClosed(error.code, lostAtMs);
            }
        }

        lifecycle(event) {
            if (event === "hidden") this.visible = false;
            if (event === "visible") this.visible = true;
            if (event === "focus_lost") this.focused = false;
            if (event === "focus_gained") this.focused = true;
            const attempt = this.connectionAttempt;
            if (attempt && attempt.player) attempt.player.setVisible(this.visible);
            const terminal = event === "hidden" || event === "pagehide" || event === "bfcache_restore";
            if (terminal && this.pendingClose) this._finishClose(this.pendingClose, null);
            if (!this._owns(attempt)) return;
            if (!attempt.binding || attempt.token === null) {
                if (terminal) this._end(attempt, cancelled(), false);
                return;
            }
            try {
                attempt.binding.core.lifecycle(attempt.token, event, this.nowMs());
                this._state(attempt);
                if (terminal) this._end(attempt, cancelled(), false);
            } catch (error) {
                this._end(attempt, failure(error, "browser_lifecycle_closed"), false);
            }
        }

        disconnect() {
            if (this.pendingClose) this._finishClose(this.pendingClose, null);
            this._retireAttempt();
        }

        _retireAttempt() {
            const attempt = this.connectionAttempt;
            this.connectionAttempt = null;
            this.controlSocket = null;
            this.videoSocket = null;
            this.audioSocket = null;
            this.closed = true;
            if (!attempt) {
                this.retryCleanup();
                return;
            }
            // Publish the original cleanup owner before any native or abort
            // callback can reenter connect(). A fresh owner requires disposal
            // of this attempt's sockets, cursor and decoder, in any order.
            this.retiredAttempt = attempt;
            attempt.retiring = true;
            if (attempt.binding) {
                try {
                    if (attempt.token !== null) attempt.binding.core.disconnect(attempt.token);
                } catch (_) {}
            }
            if (attempt.audio) attempt.audio.close();
            // Stop pending presentation before touching the bitmap. Native
            // decoder disposal may remain pending independently of this clear.
            if (attempt.player) {
                try { attempt.player.setVisible(false); } catch (_) {}
            }
            this._clearCanvas(attempt);
            attempt.abort.abort();
            if (attempt.timer !== null) global.clearInterval(attempt.timer);
            if (attempt.loadingTimer !== null) global.clearTimeout(attempt.loadingTimer);
            if (attempt.rejectOpen) attempt.rejectOpen(cancelled());
            if (attempt.reader) {
                try { Promise.resolve(attempt.reader.cancel()).catch(() => {}); } catch (_) {}
            }
            attempt.retiring = false;
            this._cleanupAttempt(attempt);
        }
    }

    global.FrankenWss = { FrankenWssClient };
})(window);
