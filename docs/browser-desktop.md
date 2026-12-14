# Browser desktop over HTTPS/WSS

Linux and macOS hosts have an opt-in, view-only browser desktop. The host serves the local web application and its compiled Rust/WASM connection owner over its Tailscale HTTPS origin. Linux captures the selected X11 display; macOS uses its existing ScreenCaptureKit/VideoToolbox worker. Both retain the original supervised capture and observation owners.

This is the explicitly degraded WSS profile. Session control and video use separate TCP connections; explicitly selected playback audio has its own third connection. Configuration, recovery and encoded pictures share the video connection, so video remains subject to TCP head-of-line blocking. The profile does not advertise WebTransport or datagrams.

## Build and start

Linux and macOS release archives built from this revision embed the browser
client. A full `install.sh --from-source` build follows the same recipe, including when
`--host` is selected. Client-only installs do not build the browser package or
need its Node.js/generator tools. Existing published archives are unchanged;
rebuild or use a release containing this change.

For a direct Linux or macOS source build, use Node.js 18 or later and a new output path:

```sh
node scripts/build-browser-host.cjs --install-tools /absolute/new/browser-bundle
```

This runs the existing generated-WASM test suites before building the release
`frd` with its matching bundle. `--install-tools` permits building only the exact
`wasm-bindgen` CLI pinned in `Cargo.lock`, cached below `CARGO_TARGET_DIR`; it does
not replace a global generator. Omit it to require an already available matching
generator. The installer's `--no-deps` likewise forbids installing that tool.
A package, generator or test failure stops the host build; it never silently
falls back to a browser-disabled host. Hosting remains explicitly enabled with
`--browser-port` and the existing Tailscale/session permissions.

The lower-level two-command build remains available:

Build the browser package with the repository's pinned nightly (`nightly-2026-08-31`) and the matching `wasm-bindgen` generator (`0.2.128`). The existing `scripts/build-web.cjs` recipe generates the self-hosted bundle. Its `fr_web.js` and `fr_web_bg.wasm` must come from the same build. The connection ABI is **10**. The local media-probe ABI is **1**.

Use a new output directory; the build recipe preserves existing bundles. It builds the actual WASM module and runs the generated-WASM integration suites:

```sh
node scripts/build-web.cjs /absolute/new/browser-bundle
FR_WEB_ASSET_DIR=/absolute/new/browser-bundle cargo build --locked -p frd
```

The second command embeds the generated pair. On macOS, add `--features macos-host` to that Cargo command; the single-command recipe above selects it automatically. Keep `FR_WEB_ASSET_DIR` set when building the native helpers, which can rebuild `frd` as a dependency. A build without the pair refuses `--browser-port` before listening or capturing. Build a matching ABI-10 pair for this shell. The loader rejects incompatible packages before bootstrap.

### Linux host

Install the existing capture worker, logind monitor and observation indicator beside `frd`, or name their absolute paths. The Linux native build needs the existing `linux-displays`, `linux-session-monitor` and `linux-input` platform features. The installed Tailscale daemon must have HTTPS certificate issuance available, and the TCP port must be permitted by the configured ingress helper or protected directly with the required host capability.

An example foreground run, adjusted to the actual login session, display and installed paths:

```sh
frd run \
  --browser-port 8444 \
  --approval none \
  --sharing own-user \
  --logind-session 3 \
  --display :0 \
  --worker /absolute/path/fr-media-worker \
  --session-monitor /absolute/path/fr-session-monitor \
  --observation-indicator /absolute/path/fr-observation-indicator \
  --encoder auto
```

The host prints the certified HTTPS URL. Open that URL from an admitted tailnet machine and use the page's explicit connection action. The browser must pass the existing HEVC/WebCodecs qualification checks. The example's hardware-auto selection probes real backends; it does not silently switch to software. An operator can explicitly select the existing CPU developer profile with `--encoder software`.

### macOS host

Install the native process family with the [Mac host installer](macos-host.md#install-the-command-line-host). Full source installations and the checkout installer build the same tested browser package before the native helpers. The checkout installer needs Node.js 18 or later. With the helpers installed beside `frd`, run from the graphical user's login session:

```sh
frd run --browser-port 8444 --approval local --sharing own-user \
  --encoder videotoolbox
```

The companion app's `mobile/macos-host/build.sh --from-source` packaging path
also builds this bundle into its `Contents/Helpers/frd` before signing the app
and DMG. It requires Node.js 18 or later and the existing trusted arm64 Opus
archive. Its source fingerprint includes the browser inputs and build recipes.
The app's ordinary Start Sharing action continues to choose native QUIC;
browser hosting remains an explicit command-line or LaunchAgent selection.

The native capture worker still needs Screen Recording permission. The host resolves the actual `fr-session-monitor` and `fr-observation-indicator` beside its executable; explicit absolute helper paths remain supported. Missing helpers refuse startup. Omit Linux's `--display`, `--logind-session` and audio sink options. The Mac capture worker provides the display catalog and the browser uses the same display picker described below.

The browser listener uses the native Mac host's [address-family protection](macos-host.md#address-families), including actual Tailscale tunnel discovery and repeated kernel checks. An address family with unsafe ingress is omitted; uncertain evidence or no protected family refuses startup. If only IPv6 is protected, the certified hostname must resolve to the listening IPv6 address from the browser. An IPv4-only DNS answer cannot reach that listener; using a raw IP HTTPS URL does not satisfy the required certificate name and SNI. The host never relaxes ingress to work around this condition.

The original Mac monitor covers the console session, logout, sleep and display sleep. **Graphical screen-lock detection remains unqualified**, as described in [Mac session monitoring](macos-host.md). Browser hosting does not add lock evidence. Actual Mac/Chrome/Safari capture, consent, playback and tailnet behavior still require native qualification.

### Consent and listener selection

To require consent for each browser connection, select `--approval local`
instead. The same explicitly selected `--observation-indicator` executable
provides a separate, one-use native consent dialog while the original Stop
Sharing window remains alive. The dialog names the actual admitted device and
view-only scope. A positive decision is consumed only after that prompt's
native worker has finished cleanup; source discovery and capture then begin.
Missing UI or session prerequisites refuse the request without changing the
saved approval policy.

The browser displays **Waiting for approval on the host**. A single original
consent request must arrive within the initial ten-second negotiation budget.
It selects a thirty-second total startup budget measured from the original
connection attempt, including consent and media startup. Progress and repeated
messages do not restart that time. Disconnecting or hiding the page retires the
request; a later click on its old native dialog cannot approve another session.
Older browser packages lacking the negotiated `browser-local-approval` v1
capability receive an explicit capability refusal when consent is required.

`--browser-port` selects a browser-only listener. Do not combine it with native `--port`. The existing native listener remains the default when the browser flag is absent. `--once` ends the run after its first accepted desktop, including failed desktop startup. Ordinary asset and bootstrap requests do not consume that desktop lifetime.

For a managed graphical user service, use the installer's own
`frd install --user --browser-port PORT` selection before the `--` separator.
It retains the original session and indicator choices and checks TCP port use.
See [browser service installation](browser-service.md) for a complete preview
command and startup prerequisites.

## Choose the display to view

After any required local consent, a host negotiating `display-selection` v1
sends its approved display catalog. The browser selects a sole display
automatically. With multiple displays, choose the button for the screen you
want; the picker shows each screen's pixel dimensions and desktop position.
Only the chosen full display is configured for video.

The picker uses the original connection's startup time. It must complete within
the ordinary ten-second startup ceiling, or the thirty-second total ceiling
when local consent is required. A delayed choice does not prolong that time.
If the attempt expires, reconnect to make a new choice and receive fresh consent
when required. The client keeps servicing observation renewal while choosing.

Display selection remains in Rust. Old picker callbacks cannot select a display
on another attempt, and a changed display topology ends the original selection.
To choose another screen after viewing starts, disconnect and reconnect. A host
without the optional display-selection extension uses its existing default
display behavior; it does not expose a picker.

## Choose transmitted video size

Before connecting, choose **Native resolution**, **Up to 1920 × 1080**, or
**Up to 1280 × 720**. Native resolution is the default. A smaller picture can
make a large desktop easier to decode and send over a constrained connection,
at the cost of fine detail. The whole selected display remains visible.

Both hosts fit the encoded picture inside the selected box using the existing
capture worker and canonical aspect-ratio rule. They never enlarge a smaller
display. Linux capture and source-damage checks still cover the full monitor,
with scaling during the existing BGRA-to-YUV conversion. macOS keeps the full
display selection and applies the requested size through ScreenCaptureKit. The choice does not
change the host's configured frame rate, bitrate, encoder backend or consent.

The request belongs to the original connection and is fixed before the hello.
A host without the negotiated sizing and display-selection capabilities refuses
the request with guidance to choose Native resolution or update the host.
Resizing the browser only changes local presentation. Disconnect and reconnect
to choose another transmitted size.

The page reports both the received video dimensions and the original full
display dimensions. When those differ, **Picture pixels** shows each received
video pixel at one browser device pixel; choosing it cannot restore detail
omitted by host scaling. The cursor still uses the original full display's
coordinates and the measured video rectangle.

## Fit, actual pixels and fullscreen

The view toolbar becomes available after the original Rust connection owner
enters the viewing state. **Fit** shows the whole selected display with its
aspect ratio preserved and does not enlarge a smaller desktop beyond its
received browser-device-pixel size. **Actual pixels** (or **Picture pixels**
for a reduced picture) maps each decoded video pixel to one browser device
pixel at the current device pixel ratio. Browser
pinch zoom remains a separate, local browser operation. Choose **2×** or **4×**
to magnify each received picture pixel to a square of two or four device
pixels per side. The viewer keeps your inspected position when switching
scales, and the confirmed cursor follows the magnified image. You can pan
at either magnification. A new connection starts in Fit.

When the desktop is larger than the available view, drag the image, scroll, or
focus the image and use the arrow keys to pan. Shift+scroll pans horizontally;
Page Up/Down move vertically, and Home/End reach the image bounds. Panning
stays inside the selected display. Ctrl/Cmd+scroll and browser-reserved
shortcuts retain their browser behavior. Fit and Actual pixels only change
the local CSS presentation; they do not resize the decoded bitmap, recapture
the host, request a different video stream or grant remote input.

Resizing the window or moving it between screens preserves the inspected
source position where possible and cancels an in-progress drag using the old
mapping. A new decoded display size or a new connection starts centered.
The confirmed cursor follows the same fitted or panned video rectangle and
must still pass the existing Rust freshness checks.

**Fullscreen** expands the common video, confirmed-cursor and view-toolbar
surface. The toolbar remains available to change scale or exit fullscreen.
The browser may refuse fullscreen; viewing can continue in the window.
Disconnecting retires the original fullscreen request, including a request
that completes late. Repeated clicks cannot accumulate native requests, and
an old request cannot authorize fullscreen for a replacement connection.

## Play host audio

Host playback is an optional, separately negotiated part of the same approved
viewing session. Add `--audio` to the host command, then select **Play host
audio when connecting** before pressing **Connect**. Both choices default to
off. On Linux, the host's existing `--audio-server SOCKET` and `--audio-sink NAME`
options select the PulseAudio/PipeWire playback monitor; the capture scope is
the selected sink's complete playback, not only the viewed application. On
macOS, `--audio` uses the installed ScreenCaptureKit/Opus audio worker and
captures application/system playback, which is not confined to the selected
display or visible windows. Linux audio-server and sink selectors are refused
on Mac. See [Mac audio setup](macos-host.md) for worker and Opus prerequisites.

The Connect gesture opens the browser's local output context. Actual host
capture starts only after the approved desktop is running and the browser
consumes its one-use audio ticket. The host uses its existing supervised Opus
worker at 48 kHz, stereo, 20 ms. Local consent includes playback when selected.
A host without its local audio option never advertises playback, and a browser
request cannot enable it globally.

A selected host must supply the audio ticket within the original ten-second
connection startup ceiling, or the same thirty-second ceiling used for local
consent. If it does not, audio stops with a startup refusal while an already
running desktop continues. Later progress cannot restart this timer.

Audio uses a third dedicated HTTPS/WSS connection at `/ws/audio-down`.
Configuration must be acknowledged before packets are admitted. Rust retains
the original observation and capture-derived deadline through native decoding
and the entire scheduled output. The four-packet credit window covers encoded
data, boundary copies, decoded PCM and scheduled sources; credit returns only
when the original resources are released. Stale packets are discarded rather
than played as a backlog. This profile does not promise synchronized A/V or
remove TCP head-of-line blocking within the audio socket.

**Volume** and **Mute** adjust the browser's local output, including already
scheduled audio. While muted, changing the volume sets the level for unmute.
The page remembers both choices across connections until reload. They apply
only when the viewer selects host audio and the host offers it. Volume, Mute,
Stop audio and Disconnect are also available in fullscreen.

**Stop audio** retires playback while desktop viewing continues. An unavailable
monitor, unsupported Opus decoder, malformed audio record, failed audio
socket or observed output-context interruption also stops that lane. Re-enabling requires a new explicit connection.
Disconnect, hiding the page, observation expiry and host Stop sharing fence
both media paths. Reconnect waits for the original decoder, output graph and
all sockets to finish cleanup; merely requesting close does not free them.

This is playback only. Browser microphone capture and remote input remain
unavailable. The separate **Play test tone** action exercises a local sample and
does not prove that host audio reached the browser. Actual browser speakers,
device changes and live tailnet audio still require qualification.

## Adaptive capture

Add `--adaptive-capture` to the host command to use the same deterministic
capture-pacing controller as native viewing. `--quality auto|text|motion`
selects the host-local preference and requires that explicit opt-in. The
browser cannot raise the configured frame-rate or bitrate ceiling.

The original source slows its verification captures after repeated real
unchanged-screen observations, up to a 200 ms interval at normal frame rates.
A source configured below 5 fps keeps its original slower ceiling. New native
change evidence wakes capture conservatively. Skipped codec output, socket
activity and returned receiver credit never count as an unchanged screen.

Actual source work, pending video writes and exhausted receiver resources
remain separate pacing inputs. The host samples the original operation while
it waits; it does not restart capture, recreate a partial WebSocket write or
extend a picture's deadline. A small-picture pipeline can retain its four
negotiated slots; capture does not wait for a maximum-sized picture's worth of
credit before every small update. Each actual picture still reserves its full
byte charge before transmission.

For a backend with the existing rate-capture transaction, the same option also
lowers the encoder bitrate after sustained blocked video writes. On the current
Linux browser host this applies to explicitly selected software encoding and
NVENC; VAAPI retains cadence adaptation. Auto and Motion require 100 ms of
continuous observed sender pressure, while Text gives cadence 250 ms to respond
first. The shared controller keeps its original bitrate ceiling, bounded floor
and two-second dwell between actual changes.

Each target travels on the original capture request. A requested rate is not
reported as applied until the worker confirms it with the required IDR. An
unchanged screen may defer the same target, and a native capture that installs a
setting without producing output does not establish source freshness or an
applied output rate. No second encoder or replacement capture deadline is used.

This WSS path has no qualified delivery-rate measurement. Successful local
writes, free receiver credit and idle therefore never trigger a bitrate
increase. A slow path that blocks only on receiver credit is not classified as
sender pressure: decoder and resource delays remain separate. A new explicit
connection starts from the host's configured ceiling again.

Reference recovery retains the source's cadence, applied rate and any pending
conservative cut justified by the same original writer, while clearing old
measurements. Native readback and IDR requirements still apply to deferred
changes. Control/renewal and cursor traffic keep their existing independent
ownership. The option is experimental; live browser/GPU, idle CPU and
constrained-network performance qualification remain required.

## Authority and lifecycle

Every actual TCP socket is checked against installed Tailscale membership using its real local and remote endpoints. It retains its original admission and refreshes before that proof expires. An expired or failed admission is terminal; the server cannot acquire a new proof to rescue the old desktop.

HTTPS uses the existing verified, atomically rotated certificate owner, with a separate TLS 1.3 / HTTP/1.1 configuration. The handshake requires the installed node's canonical SNI. Certificate rotation does not extend a handshake's previously selected certificate. No reusable unchecked TLS acceptor or private key is exported.

The existing exact-Origin, Host/SNI, Fetch Metadata and bounded HTTP/WebSocket checks remain in front of application authentication. A navigation GET serves static content. A verified same-origin POST can issue a one-use bootstrap nonce, and the control socket must consume it in its bounded first application message. The video socket additionally needs its one-use role ticket and a live admission matching the control socket's complete authenticated peer identity. Matching only an IP address or a session label is insufficient.

The active desktop keeps the original observation owner, selected catalog/source, negotiated decoder binding and worker retirement receipt. Browser visibility/lifecycle invalidation closes that session. Leaving or suspending the selected login, losing the observation indicator, a saved-policy revision, credential failure, or local Stop sharing also ends the run/session through the same original authority. Linux also monitors the selected logind session's lock state; macOS retains its documented console-and-sleep monitoring scope and unqualified graphical-lock boundary. A received host refusal ends automatic recovery. If the transport disappears without a close frame, the browser can only observe the interruption. Any new connection must pass all host checks again.

The browser independently enforces the confirmed host observation deadline
through conservative clock correlation. Sending a challenge response is not
confirmation of renewal: the next host challenge confirms only the preceding
offer. Clock traffic, recovery and native decoder progress cannot extend that
confirmed lifetime. Expiry reports `browser_observation_expired`; a hidden page
also ends its WSS observation and must reconnect explicitly after cleanup.
Before each canvas draw, the original Rust owner rechecks observation, callback
identity, recovery and the existing newest-frame presentation policy. A queued
animation cannot use an earlier output callback's permission after expiry.

Capture cleanup is retained outside both socket futures. Shutdown fences authority and closes the original sockets, then explicitly retires the original worker and removes the protected listener's rules. A failed cleanup remains an error; it is not reported as a successful stop or used to authorize a replacement source.

The browser also retains its original control, video and selected audio WebSockets until each
reports native `CLOSED` state. Requesting `close()`, an error event, or elapsed
time does not release that socket's capacity. Reconnecting during this interval
returns `browser_transport_cleanup_incomplete`; wait for closure before trying
again. This bounds the page to one original set of at most three sockets, including sockets that
were still connecting when stopped. Decoder and cursor disposal are independent:
confirmed decoder cleanup can free its Rust owner while transport cleanup is
pending, and confirmed socket closure cannot bypass outstanding media cleanup.
Late callbacks acknowledge only their own original resources.

Local video and tone tests share the viewer's browser media resources. Finish
or cancel the current test before connecting. After disconnecting, the page
enables the tests and Connect when disposal completes. If disposal needs
another attempt, **Retry viewer cleanup** retries the original resources.

When the original observation ends, the browser also clears its original
desktop canvas before waiting for native socket or decoder cleanup. This
applies to explicit disconnect and terminal host/lifecycle/refusal paths.
Clearing the bitmap preserves its dimensions and is independent of decoder,
frame and socket disposal receipts. If native clearing fails, the canvas is
hidden and its cleanup owner remains retained; reconnect cannot reuse it until
clearing is positively completed. A late callback from an old connection
cannot clear a replacement connection's display.

## Video bounds

The negotiated `browser-video-wss` version 1 capability defines this layout. The video lane admits canonical records no larger than 64 KiB. Its outstanding budget is at most 2 MiB and four pictures. Before the first fragment, the host charges the entire access unit plus the shared bounded bookkeeping reserve; the charge is `3 * encoded_bytes + 4096`, limiting a single encoded access unit to 697,685 bytes. The charge covers the overlapping compressed copies during receive, WASM conversion and WebCodecs submission.

The Rust receiver uses the existing shared `ReceivePipeline` and the same `BrowserSessionCore` HEVC pipeline. It retains each picture's full reservation while reassembly, queued data, decoder callbacks or native frames still own resources. Cumulative credit returns follow actual resource release. Socket writability and a low outbound `bufferedAmount` do not grant the host receive credit.

## Reconnecting after a network interruption

After the browser has shown a current desktop, an abnormal close of its control
or video WebSocket can start automatic reconnection. The page shows **Waiting
to reconnect…**. Choose **Cancel reconnect** while waiting or **Disconnect**
during a new attempt to stop it. Hiding or leaving the page also cancels it.

Each attempt waits for the old sockets, decoder, audio graph and canvas to
finish cleanup. While the browser reports that it is offline, it waits within
the same deadline without spending an attempt. It then requests a new bootstrap and view-only session with
the original video size. A host that requires local approval prompts again.
A host with multiple displays offers a fresh choice. Playback audio stays off
until you explicitly connect with audio again.

The browser allows five attempts within 60 seconds of the first confirmed
interruption. Backoff starts at 250 ms and doubles up to two seconds. An
explicitly busy host can be retried during that period. Ten seconds of
continuous fresh viewing restores the retry budget. A brief connection,
an authorization refusal, or a socket error without a confirmed abnormal
close cannot start a new budget. When attempts run out or the episode times
out, choose **Connect** to start again.

## Recovering an established video stream

When both peers select `browser-recovery-wss` v1, an established viewing
session can recover from an expired reference, bounded reference-capacity
failure, or a reclaimed/failed browser decoder. The original observation,
chosen display, capture worker, control and video sockets, media binding ID,
and cumulative credit epoch remain in place. Only the recovery generation
advances, by exactly one. Recovery does not reconnect, obtain new consent,
change the selected display, or grant remote control.

The browser immediately fences the failed decoder and marks the view
unverified. The host finishes its original whole-picture writes and sends the
unchanged decoder configuration under the exact successor generation on the
same ordered video connection. Before constructing a replacement decoder,
the browser must positively close the original native decoder and every
retained output frame. A failed native close keeps the original resource
charges and blocks replacement; requesting cleanup is not sufficient.

The host waits for both the successor configuration acknowledgment and the
release of every old byte/frame reservation. Its original source then supplies
a verified IDR through the existing bounded recovery coalescer. Ordinary
publication resumes only after the exact successor picture decodes. Decoding
alone does not make the displayed view current; the normal presentation and
source-freshness checks still apply. Cursor output pauses during recovery;
an authentic delayed cursor update is acknowledged under its original binding
without being displayed.

Each recovery has a six-second budget, including disposal, configuration and
first decode. The browser starts its budget at the first local failure; the
host starts its independent budget when it receives the first request.
Duplicate callbacks, requests and progress cannot extend either deadline.
The browser permits at most three recovery attempts during one Observe
session. An expired recovery or repeated decoder failure closes that session
with a typed refusal; a new explicit connection is required afterward.

Recovery is optional. Peers that did not select it retain the existing terminal
failure behavior. Malformed records, changed codec/geometry, expired authority,
failed initial startup, and the original host capture/write deadlines remain
terminal. In particular, this extension does not promise to repair a TCP
head-of-line stall or a capture that has already exceeded its original bound.

## Current scope and evidence

The implemented profile is **one active, view-only Linux- or macOS-hosted desktop**, with
optional device-attributed local approval and explicit host playback audio.
Remote input, clipboard, microphone, file transfer, browser channel replacement, shared multi-viewer
hosting, and HTTP/3 WebTransport are not provided by this profile. Requested
incompatible host flags receive explicit refusals before startup. Other host
operating systems and macOS builds without `macos-host` are refused by the browser entry point.

The macOS integration reuses the original native capture, audio, consent and
Stop Sharing workers and the native ingress planner. Added portable policy and
protected-family tests exercise platform selection and refusal boundaries;
the existing macOS host workflow includes the newly enabled browser suites.
Installer and build-orchestration fixtures do not establish a native SDK
build or live browser session. The local full Cargo check for this integration
was interrupted by executor disconnection before any product result. The new
Rust suites remain unexecuted locally.

The ABI-8 sizing and playback release passed **159 source/loader tests under Node**,
including 20 playback cases, six audio-transport cases and six new picture/DOM
cases. Eight new audio wire tests pass in an exact-source component build with
the pinned compiler. Hosted checks compiled the native fr-web library on the
audio integration; a host test-fixture lifetime error found there is corrected.
All 47 wire library tests and five display-selection integration tests pass
with the pinned compiler in the component harness. The actual locked Cargo
fr-web wasm32 check and workspace formatting pass. The ABI-8 release package passed 279 generated-WASM/browser tests. Native handles in component fixtures
are simulated; these results do not establish live video or audio output. See
[current integration evidence](../IMPLEMENTATION_STATUS.md) for the exact
verification scope.

The earlier compiled release-WASM qualification on 2026-11-28 used the exact
pinned package and matching generated glue and passed **166 package tests**,
including desktop handshake, real HEVC admission,
delayed decode/presentation, original resource credit, local approval,
display selection, confirmed cursors and 13 recovery regressions. Recovery
coverage includes positive original disposal, late callbacks, deadline expiry,
unchanged cumulative credit, three lifetime attempts, legacy peers, delayed
cursor acknowledgments and a synchronous native decode exception through the
production WSS client. All 621 build/test inputs remained unchanged during the
final package run. Strict WASM-library Clippy passes with warnings denied.
The wire suite passes 375 tests, and strict all-target wire and media Clippy
also pass. Native WebCodecs handles and browser I/O in the package tests are
explicitly simulated; these results do not establish real browser/OS/GPU,
physical consent UI or live tailnet qualification.

The 2026-11-30 browser JavaScript changes add bounded socket disposal,
Fit/Actual pixels with local pan and shared fullscreen, retryable cursor
cleanup, and terminal desktop-bitmap disposal. All **101 affected source tests**
pass in an explicitly adapted V8 runner, including 42 new cases. The original
socket slice also passed its then-current 71-test suite under actual Node.
The adapted runner simulates Node/DOM/native boundaries; it does not establish
real browser behavior. The generated-WASM package has not been rebuilt or
rerun for these later JavaScript changes because the executor became
unavailable. Chrome/Safari pixel mapping, native fullscreen, canvas disposal
and live socket timing remain separate qualification work.

The new real TLS/admission tests and host session regressions remain unexecuted: native compilation was killed inside the pinned Asupersync dependency before project diagnostics, including a single-threaded metadata-only attempt. Chrome/Safari rows and a real second-machine tailnet session remain unqualified until their actual runs and evidence are recorded.
