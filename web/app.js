"use strict";
// DOM projection of the shared Rust/WASM owner. Transport or decoder callbacks
// cannot manufacture observation, source freshness, or an input grant.
(function (global) {
    const element = (id) => document.getElementById(id);
    const elConnection = element("connection-state");
    const elTransport = element("transport-badge");
    const elAuthority = element("authority-badge");
    const elFreshness = element("freshness-badge");
    const elBanner = element("degradation-banner");
    const elCanvas = element("viewport");
    const elOverlay = element("refusal-overlay");
    const btnConnect = element("btn-connect");
    const btnReqControl = element("btn-request-control");
    const btnRelControl = element("btn-release-control");
    const btnFullscreen = element("btn-fullscreen");
    const btnFit = element("btn-fit");
    const btnPixels = element("btn-pixels");
    const scaleButtons = [
        [btnFit, "fit"], [btnPixels, "pixels"],
        [element("btn-zoom2"), "zoom2"], [element("btn-zoom4"), "zoom4"],
    ];
    const viewNotice = element("view-notice");
    let viewState = { ready: false, mode: "fit" };
    const btnDisconnect = element("btn-disconnect");
    const wantAudio = element("enable-host-audio");
    const volume = element("audio-volume");
    const muteAudio = element("btn-mute-audio");
    let volumePercent = 100, muted = false;
    let setGain = null;
    const stopAudio = element("btn-stop-audio");
    const hostAudioStatus = element("host-audio-status");
    const videoSize = element("video-size");
    const videoSizeStatus = element("video-size-status");
    let picture = null;
    const elDisplayPicker = element("display-picker");
    const elDisplayOptions = element("display-options");
    let connectionAttempt = null;
    let displayProjection = null;
    let client = null;
    // One explicit Connect owns all of its fresh, observation-only attempts.
    let connectionIntent = null;
    let viewing = false;
    const viewport = new global.FrankenCursor.Viewport(elCanvas, (state) => {
        viewState = state;
        viewButtons();
    }, element("viewport-wrap"));
    const btnProbe = element("btn-probe");
    const btnCancelProbe = element("btn-cancel-probe");
    const probeStatus = element("probe-status");
    const probe = global.FrankenHevcProbe
        ? new global.FrankenHevcProbe.Probe(element("probe-canvas"), showProbe)
        : null;

    const btnAudioProbe = element("btn-audio-probe");
    const audioStatus = element("audio-probe-status");
    const audioProbe = global.FrankenOpusProbe ? new global.FrankenOpusProbe((result) => {
        audioStatus.classList.remove("hidden");
        audioStatus.textContent = {
            running: "Testing local Opus decoding and playback…",
            closing: "Closing the local audio test…",
            passed: "Decoded six Opus packets and played the 120 ms tone through the browser audio graph.",
            unavailable: "This test requires a secure context, WebCodecs audio decoding and Web Audio.",
            failed: "The browser could not decode or play the test tone.",
            invalid_output: "The decoder returned unexpected audio for the test tone.",
            timeout: "The audio test exceeded its three-second deadline.",
            cancelled: "The local audio test was cancelled.",
            cleanup_failed: "The browser could not confirm audio cleanup.",
        }[result];
        btnAudioProbe.textContent = result === "cleanup_failed" ? "Retry audio cleanup"
            : result === "running" ? "Cancel audio test" : "Play test tone";
        buttons();
        if (result === "closing") btnAudioProbe.disabled = true;
    }) : null;
    btnAudioProbe.addEventListener("click", () => {
        if (!audioProbe || viewerBusy() || document.hidden || probe?.busy) return;
        if (audioProbe.busy) audioProbe.cancel();
        else audioProbe.start();
    });

    function showProbe(state) {
        const stages = {
            loading: "Loading the local Rust decoder owner…",
            configuration: "Checking this HEVC configuration…",
            single_idr: "Decoding and drawing the first picture…",
            idle: "Checking that the decoder can remain idle…",
            after_idle: "Decoding a continuation after idle…",
            burst: "Checking the final picture of a burst…",
            last_picture: "Checking a delayed final picture…",
            reset_idr: "Checking a fresh decoder after reset…",
            reset_continuation: "Checking continuation after reset…",
        };
        const failures = {
            browser_https_required: "Open the host's HTTPS address to run the test.",
            browser_client_unavailable: "Install the matching browser WASM package on this host.",
            browser_client_version_mismatch: "Reload after installing the matching browser files.",
            webcodecs_unavailable: "This browser has no WebCodecs video decoder.",
            no_supported_hevc_decoder: "This browser rejected the sample's HEVC configuration.",
            hevc_probe_failed: "This browser could not check the HEVC configuration.",
            hevc_decoder_configuration_failed: "The browser could not initialize its HEVC decoder.",
            browser_probe_hidden: "The test stopped when the page became hidden.",
            browser_probe_cancelled: "The local test was cancelled.",
            browser_probe_timeout: "The test exceeded its 12-second deadline.",
            browser_probe_frame_timeout: "The decoder did not draw and release a picture within two seconds.",
            browser_probe_canvas_unavailable: "The test canvas could not be drawn or read.",
            browser_probe_blank_canvas: "The decoder did not produce the expected visible test pattern.",
            browser_probe_pixels_unchanged: "The decoded picture did not update the test pattern.",
            browser_probe_replay_mismatch: "Resetting the decoder did not reproduce the same test pictures.",
            browser_probe_decode_failed: "The HEVC decode test failed.",
            browser_probe_sample_invalid: "The Rust media owner refused the packaged test sample.",
            browser_probe_cleanup_incomplete: "The browser has not confirmed decoder cleanup.",
            browser_probe_clock_invalid: "The browser clock changed during the test.",
        };
        const message = state.status === "running" ? stages[state.stage]
            : state.status === "passed"
                ? `The HEVC test passed with ${state.presented} canvas presentations and ${state.released} released frames.`
                : failures[state.code] || "The local video test could not complete.";
        probeStatus.textContent = message + (state.status !== "running" && state.busy
            ? " Decoder cleanup is pending; another test is blocked until it finishes." : "");
        btnCancelProbe.disabled = !state.busy;
        btnCancelProbe.textContent = state.status === "running" ? "Cancel test" : "Retry cleanup";
        buttons();
    }

    btnProbe.addEventListener("click", () => {
        if (viewerBusy() || document.hidden || !probe || probe.busy || audioProbe?.busy) return;
        element("probe-panel").classList.remove("hidden");
        probe.start();
    });
    btnCancelProbe.addEventListener("click", () => { if (probe) probe.cancel(); });

    function badge(el, text, style) {
        el.textContent = text;
        el.className = "badge " + style;
    }

    function viewerBusy() { return !!connectionIntent || !!client?.cleanupPending; }

    function buttons() {
        const occupied = viewerBusy();
        btnConnect.disabled = occupied || !!probe?.busy || !!audioProbe?.busy;
        wantAudio.disabled = !!connectionIntent;
        videoSize.disabled = !!connectionIntent;
        btnProbe.disabled = occupied || !probe || probe.busy || !!audioProbe?.busy;
        btnAudioProbe.disabled = occupied || !audioProbe || !!probe?.busy;
        btnDisconnect.disabled = !occupied;
        btnDisconnect.textContent = !connectionIntent && occupied ? "Retry viewer cleanup"
            : connectionIntent && !connectionAttempt ? "Cancel reconnect" : "Disconnect";
        // This host profile grants desktop observation only; input authority
        // is never inferred from decoder or transport readiness.
        btnReqControl.disabled = true;
        btnRelControl.disabled = true;
        viewButtons();
    }

    function selectedPicture() {
        if (videoSize.value === "1080p") return { width: 1920, height: 1080 };
        if (videoSize.value === "720p") return { width: 1280, height: 720 };
        if (videoSize.value !== "viewport") return null;

        // Measure the stage, which excludes the local controls and letterboxing
        // of the previous canvas. Pinch zoom is a local view transformation.
        const stage = element("viewport-stage").getBoundingClientRect();
        const width = Math.floor(stage.width * global.devicePixelRatio);
        const height = Math.floor(stage.height * global.devicePixelRatio);
        if (![width, height].every((axis) => Number.isSafeInteger(axis) && axis >= 64)) {
            throw new Error("Enlarge the desktop viewing area or choose a fixed video size.");
        }
        // The HEVC profile accepts at most 8192 on an axis and 16 Mi pixels.
        // This is a request box only. Rust fits and admits the actual picture.
        const boundedWidth = Math.min(width, 8192);
        const boundedHeight = Math.min(height, 8192);
        const scale = Math.min(1, Math.sqrt(16_777_216 / (boundedWidth * boundedHeight)));
        return { width: Math.floor(boundedWidth * scale), height: Math.floor(boundedHeight * scale) };
    }

    function pictureSize(snapshot) {
        picture = snapshot?.picture || null;
        const fitViewport = videoSize.value === "viewport";
        const requested = snapshot?.requested_picture || connectionIntent?.picture
            || (!fitViewport && selectedPicture());
        videoSizeStatus.textContent = picture
            ? `Video ${picture.width} × ${picture.height} · Full display ${picture.display_width} × ${picture.display_height}`
            : requested ? `Up to ${requested.width} × ${requested.height} ${connectionIntent ? "requested" : "selected"}.`
                : fitViewport ? "Video will fit the desktop viewing area measured at Connect."
                    : `Native resolution ${connectionIntent ? "requested" : "selected"}.`;
    }

    function viewButtons() {
        const scaled = picture && (picture.width !== picture.display_width || picture.height !== picture.display_height);
        btnPixels.textContent = scaled ? "Picture pixels" : "Actual pixels";
        for (const [button, mode] of scaleButtons) {
            button.disabled = !viewState.ready;
            button.setAttribute("aria-pressed", String(viewState.mode === mode));
        }
        btnFullscreen.disabled = !viewState.ready || !viewState.fullscreenAvailable || viewState.fullscreenPending;
        btnFullscreen.textContent = viewState.fullscreen ? "Exit fullscreen" : "Fullscreen";
        viewNotice.textContent = viewState.fullscreenFailed
            ? "Fullscreen was not accepted. You can continue in this window."
            : !viewState.ready ? "Connect to view the desktop."
                : viewState.mode === "zoom2" || viewState.mode === "zoom4"
                    ? "Magnifying received picture pixels." + (viewState.pannable ? " Drag, scroll, or use arrow keys to pan." : "")
                : viewState.pannable ? "Drag, scroll, or use arrow keys to pan. Ctrl/Cmd+wheel stays with your browser."
                    : viewState.mode === "pixels" ? scaled
                        ? "One video pixel per screen pixel. Connect with Native resolution for the full desktop detail."
                        : "Native resolution; browser pinch zoom still applies."
                        : `Fit to window. Choose ${scaled ? "Picture pixels" : "Actual pixels"} to inspect the received detail.`;
    }

    function clearRefusal() {
        elOverlay.classList.add("hidden");
    }

    function showRefusal(error) {
        element("refusal-title").textContent = "Session Refused";
        element("refusal-detail").textContent = error.message;
        elOverlay.classList.remove("hidden");
    }

    function clearDisplayPicker() {
        displayProjection = null;
        elDisplayOptions.replaceChildren();
        elDisplayPicker.classList.add("hidden");
    }

    function projectDisplays(snapshot, actions) {
        const catalog = snapshot.display_catalog;
        if (snapshot.state_label !== "awaiting_display" || !catalog || !actions) {
            if (displayProjection) clearDisplayPicker();
            return;
        }
        if (displayProjection && displayProjection.attempt === connectionAttempt
            && displayProjection.revision === catalog.revision) return;
        const original = connectionAttempt;
        const projection = { attempt: original, revision: catalog.revision };
        displayProjection = projection;
        elDisplayOptions.replaceChildren();
        for (const display of catalog.displays) {
            const button = document.createElement("button");
            button.type = "button";
            button.textContent = `View display ${display.index + 1} — ${display.width} × ${display.height} at (${display.x}, ${display.y})`;
            button.addEventListener("click", () => {
                if (connectionAttempt !== original || displayProjection !== projection) return;
                button.disabled = true;
                actions.selectDisplay(display.index);
            });
            elDisplayOptions.append(button);
        }
        elDisplayPicker.classList.remove("hidden");
    }

    function sameDimensions(a, b) {
        return a?.width === b?.width && a?.height === b?.height;
    }

    function project(snapshot, actions) {
        const original = connectionAttempt;
        if (!original) return;
        const labels = {
            bootstrapping: original.serial ? "Reconnecting…" : "Connecting...",
            awaiting_transport: "Connecting secure transport...",
            awaiting_host: "Awaiting session authorization",
            awaiting_approval: "Waiting for approval on the host…",
            awaiting_display: "Choose a display to view",
            awaiting_media: "Preparing desktop video...",
            viewing: "Viewing desktop",
            refused: "Refused",
            closed: "Disconnected",
            disconnected: "Disconnected",
        };
        // Packet and timer callbacks still reach Rust's authority, cursor and
        // media owners. Only project changes that affect this page's controls.
        const previous = original.snapshot;
        original.snapshot = snapshot;
        const pictureChanged = !previous || !sameDimensions(previous.picture, snapshot.picture)
            || previous.picture?.display_width !== snapshot.picture?.display_width
            || previous.picture?.display_height !== snapshot.picture?.display_height;
        if (pictureChanged || !sameDimensions(previous?.requested_picture, snapshot.requested_picture)) {
            pictureSize(snapshot);
        }
        const nowViewing = snapshot.state_label === "viewing";
        const intent = original.intent;
        const confirmed = nowViewing && snapshot.view_fresh === true;
        if (confirmed && !intent.policy) intent.policy = actions.createReconnect();
        if (intent.policy) {
            const now = global.performance.now();
            const accepted = confirmed ? intent.policy.viewing(original.serial, now)
                : intent.policy.unverified(original.serial, now);
            if (!accepted) {
                recoveryStopped(intent.policy.poll(false, now));
                return;
            }
            if (intent.timer !== null && confirmed && intent.policy.retries() === 0) {
                global.clearInterval(intent.timer);
                intent.timer = null;
            }
        }
        const layoutChanged = viewing !== nowViewing || pictureChanged;
        viewing = nowViewing;
        if (!previous || previous.state_label !== snapshot.state_label) {
            badge(elConnection, labels[snapshot.state_label] || "Awaiting session authorization",
                viewing ? "badge-ok" : "badge-neutral");
        }
        if (!previous || previous.view_fresh !== snapshot.view_fresh) {
            badge(elFreshness, snapshot.view_fresh ? "View: Current" : "View: Unverified",
                snapshot.view_fresh ? "badge-ok" : "badge-neutral");
        }
        if (!previous) {
            badge(elTransport, "Transport: WSS (Degraded)", "badge-warn");
            badge(elAuthority, "Role: View-Only", "badge-neutral");
            elBanner.textContent =
                "View-only desktop over WSS. Video shares one TCP media connection; control and authorization use a separate connection.";
            elBanner.classList.remove("hidden");
        }
        projectDisplays(snapshot, actions);
        // Layout can synchronously recheck the cursor and end observation.
        // Let the terminal projection be the last writer in that case.
        if (layoutChanged) viewport.update(original, viewing);
    }

    client = new global.FrankenWss.FrankenWssClient({
        onState: project,
        onCleanupComplete: buttons,
        onAudioState: (state, changeGain) => {
            const messages = {
                browser_audio_unavailable: "This browser has no supported Opus playback path.",
                browser_audio_not_offered: "Host audio is disabled. Enable audio on the host before connecting.",
                browser_audio_gesture_required: "The browser did not allow audio playback.",
                browser_audio_decoder_unsupported: "This browser cannot decode the host's Opus audio.",
                browser_audio_user_stopped: "Host audio stopped. Connect again to enable it for a new session.",
                browser_audio_cleanup_incomplete: "Audio cleanup is pending. Reconnect stays blocked until it completes.",
            };
            const message = !state.requested ? "Host audio is off."
                : state.refusal_code ? messages[state.refusal_code] || "Host audio stopped (" + state.refusal_code + "). Desktop viewing can continue."
                    : state.state_label === "ready" || state.state_label === "playing" || state.state_label === "streaming"
                        ? "Host audio is enabled."
                        : "Preparing host audio…";
            if (hostAudioStatus.textContent !== message) hostAudioStatus.textContent = message;
            const disabled = !state.requested || state.state_label === "stopped" || state.state_label === "disabled";
            if (stopAudio.disabled !== disabled) stopAudio.disabled = disabled;
            setGain = !disabled && state.selected ? changeGain : null;
            if (volume.disabled !== !setGain) volume.disabled = muteAudio.disabled = !setGain;
        },
        onClosed: (reason, lostAtMs) => transportEnded(reason, null, lostAtMs),
        onRefused: (error) => transportEnded(error.code, error),
    }, { canvas: elCanvas });

    function retireAttempt(reason, label) {
        const original = connectionAttempt;
        connectionAttempt = null;
        if (original) {
            original.snapshot = null;
            viewport.end(original);
        }
        viewing = false;
        pictureSize();
        setGain = null;
        volume.disabled = muteAudio.disabled = stopAudio.disabled = true;
        hostAudioStatus.textContent = "Host audio is off.";
        client.disconnect(reason);
        clearRefusal();
        clearDisplayPicker();
        badge(elConnection, label || "Disconnected", "badge-neutral");
        badge(elAuthority, "Role: View-Only", "badge-neutral");
        badge(elFreshness, "View: Unverified", "badge-neutral");
        buttons();
    }

    function closeConnection(reason, label) {
        const intent = connectionIntent;
        connectionIntent = null;
        if (intent) {
            if (intent.timer !== null) global.clearInterval(intent.timer);
            if (intent.policy) {
                intent.policy.cancel();
                intent.policy.free();
            }
        }
        retireAttempt(reason, label);
    }

    function recoveryStopped(state) {
        const label = {
            expired: "Reconnect timed out",
            exhausted: "Reconnect attempts exhausted",
            invalid_clock: "Reconnect stopped after a clock change",
        }[state];
        closeConnection("reconnect_stopped", label || "Disconnected");
    }

    function pollReconnect(intent) {
        if (connectionIntent !== intent) return;
        if (document.hidden) { closeConnection("hidden"); return; }
        // An offline hint can postpone a new request. The fixed deadline and
        // the original disposal requirement still apply on every timer turn.
        const ready = !client.cleanupPending && global.navigator?.onLine !== false;
        const state = intent.policy.poll(ready, global.performance.now());
        if (state === "retry") {
            startAttempt(intent, false);
        } else if (state !== "active" && state !== "waiting") {
            recoveryStopped(state);
        }
    }

    function transportEnded(reason, error, lostAtMs) {
        const attempt = connectionAttempt;
        if (!attempt) return;
        const intent = attempt.intent;
        const cause = !error && reason === "browser_transport_lost" && Number.isFinite(lostAtMs) ? "abnormal_close"
            : reason === "browser_session_busy" && error?.bootstrapBusy === true ? "host_busy" : null;
        if (cause && intent.policy && !document.hidden) {
            const now = global.performance.now();
            if (intent.policy.loss(attempt.serial, cause, lostAtMs ?? now)) {
                retireAttempt(reason, "Waiting to reconnect…");
                if (intent.timer === null) {
                    intent.timer = global.setInterval(() => pollReconnect(intent), 100);
                }
                pollReconnect(intent);
                return;
            }
            const state = intent.policy.poll(false, now);
            if (["expired", "exhausted", "invalid_clock"].includes(state)) {
                recoveryStopped(state);
                return;
            }
        }
        closeConnection(reason, error ? "Refused" : undefined);
        if (error) showRefusal(error);
    }

    async function startAttempt(intent, audio) {
        const attempt = { intent, serial: intent.policy?.serial() ?? 0 };
        connectionAttempt = attempt;
        viewport.begin(attempt);
        clearRefusal();
        badge(elConnection, attempt.serial ? "Reconnecting…" : "Connecting...", "badge-neutral");
        buttons();
        try {
            await client.connect("observer", {
                audio, audioGain: muted ? 0 : volumePercent / 100, picture: intent.picture,
            });
        } catch (error) {
            if (connectionAttempt !== attempt) return;
            transportEnded(error.code, error);
        }
    }

    btnConnect.addEventListener("click", () => {
        if (viewerBusy() || document.hidden || probe?.busy || audioProbe?.busy) return;
        let requestedPicture;
        try { requestedPicture = selectedPicture(); }
        catch (error) {
            videoSizeStatus.textContent = error.message;
            return;
        }
        connectionIntent = { picture: requestedPicture, policy: null, timer: null };
        return startAttempt(connectionIntent, wantAudio.checked);
    });

    btnDisconnect.addEventListener("click", () => {
        if (connectionIntent) closeConnection("user_requested");
        else if (client.cleanupPending) client.retryCleanup();
    });
    stopAudio.addEventListener("click", () => client.stopAudio());
    muteAudio.addEventListener("click", () => {
        if (setGain?.(muted ? volumePercent / 100 : 0)) {
            muted = !muted;
            muteAudio.setAttribute("aria-pressed", String(muted));
        }
    });
    volume.addEventListener("input", () => {
        const percent = Number(volume.value);
        if (Number.isInteger(percent) && percent >= 0 && percent <= 100
            && setGain?.(muted ? 0 : percent / 100)) {
            volumePercent = percent;
            volume.setAttribute("aria-valuetext", percent + " percent");
        } else volume.value = String(volumePercent);
    });
    videoSize.addEventListener("change", () => { if (!connectionIntent) pictureSize(); });
    for (const [button, mode] of scaleButtons) {
        button.addEventListener("click", () => viewport.setMode(mode));
    }
    btnFullscreen.addEventListener("click", () => viewport.toggleFullscreen());

    client.lifecycle(document.hidden ? "hidden" : "visible");
    if (typeof document.hasFocus === "function") {
        client.lifecycle(document.hasFocus() ? "focus_gained" : "focus_lost");
    }
    document.addEventListener("visibilitychange", () => {
        client.lifecycle(document.hidden ? "hidden" : "visible");
        if (document.hidden && probe) probe.cancel();
        if (document.hidden) {
            audioProbe?.cancel();
            if (connectionIntent) closeConnection("hidden");
        }
    });
    global.addEventListener("blur", () => client.lifecycle("focus_lost"));
    global.addEventListener("focus", () => client.lifecycle("focus_gained"));
    global.addEventListener("pagehide", () => {
        if (probe) probe.cancel();
        audioProbe?.cancel();
        client.lifecycle("pagehide");
        closeConnection("pagehide");
    });
    global.addEventListener("pageshow", (event) => {
        if (!event.persisted) return;
        if (probe) probe.cancel();
        audioProbe?.cancel();
        client.lifecycle("bfcache_restore");
        closeConnection("bfcache_restore");
        client.lifecycle(document.hidden ? "hidden" : "visible");
        if (typeof document.hasFocus === "function") {
            client.lifecycle(document.hasFocus() ? "focus_gained" : "focus_lost");
        }
    });
    clearDisplayPicker();
    buttons();
})(window);
