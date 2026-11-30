# Browser desktop media over dedicated WSS (v1)

This is the positively negotiated `browser-video-wss` version **1** capability
within WSS transport profile **3**, profile version **0**, application version
**0**. It extends [browser bootstrap](PROTOCOL_BROWSER_BOOTSTRAP.md), ordinary
[negotiation](PROTOCOL_NEGOTIATION.md), [decoder startup](PROTOCOL_DECODER.md)
and [media](PROTOCOL_MEDIA.md). Native profile-1 codecs remain unchanged.
Independent interoperability and live browser qualification remain open.

## Profile and authority

The implemented role is Observe. The required capability set is
`browser-video-wss` v1, `clock-correlation` v1 and `hevc-decoder-startup` v1.
The host must enforce the selected local approval policy before SessionOpened
or capture. A host without a browser approval backend refuses local approval;
it cannot silently turn that policy into unattended observation.

The base video profile has two physical TLS/WebSocket connections. Connection control carries
negotiation, observation challenges/renewals, clock exchange and cumulative
ReceiverPressure, and an optional confirmed remote cursor. A separately attached video socket carries configuration,
recovery and encoded video records under a full decoder binding. Each installed
tuple is immutable; the optional recovery extension below admits only its exact
next recovery generation on that same attached socket.
It does not invent separate QUIC stream IDs. Video retains TCP head-of-line
blocking; the diagnostic profile is `wss_degraded_tcp_hol_dedicated`.

All selected sockets require their actual original installed-Tailscale admissions and
the existing exact-Origin/Host/SNI checks. Auxiliary attachment must compare
the complete authenticated node/peer identity, original LocalAPI provenance,
daemon, admission profile, policy, permissions, exact local endpoint and peer
IP against the control owner. Only the remote ephemeral TCP port may differ.
Both leases must remain independently live. A match grants no new lifetime.

## Host-local approval

`browser-local-approval` version **1** is optional in the client offer. A host
whose original local policy requires consent marks it required in its offer.
Peers without that capability cannot open an approval-required desktop. An
optional capability alone does not require a prompt or enable approval on an
unattended host.

After verified node/origin/nonce admission and SelectedConfiguration, the host
sends exactly one canonical ApprovalRequired before waiting on its existing
native consent UI. Its request is the original remote-session ID; its role is
Observe; its deadline is nonzero host-monotonic time. The native prompt shows
the actual admitted device and negotiated effects. The prompt owns only a weak,
one-use decision capability. The original pending owner must consume a positive
decision after prompt cleanup before observation authority, discovery, capture,
SessionOpened or video tickets can be created.

Initial negotiation retains its original ten-second ceiling. A valid notice
received before that ceiling selects a total consent/startup ceiling of thirty
seconds from the **original** client attempt and host control start, respectively.
Receiving the notice never starts a new thirty-second timer. Nonce expiry still
bounds issuance and host consumption of the one-use ClientHello; consuming that
nonce does not turn it into a reusable credential. The client does not compare
the uncorrelated host timestamp with its local clock.

Repeated notices, changed requests, changed roles, or a SessionOpened naming a
different request are terminal. A required approval capability also requires
the original notice before SessionOpened. The client displays a waiting state
without media or input readiness. Denial and unanswered consent have distinct
refusals. Socket closure, hidden-page retirement, original admission loss, local
Stop, selected-session loss and policy change retire the pending capability;
late native answers cannot authorize a replacement. The host retains native
prompt cleanup independently of the cancelled socket.

## Initial display selection

The optional existing `display-selection` version **1** capability uses the
canonical reliable control-channel DisplayCatalog and SelectDisplay records.
After any required consent, SessionOpened and its queued BindingAccepted, the
host discovers one catalog from the original capture worker and publishes at
most eight displays. The catalog is bound to that control session and carries
opaque aliases, its original revision and each display's geometry generation.

The Rust client retains this one immutable catalog. A sole display is selected
automatically; multiple displays require an explicit initial UI choice. The
JavaScript API supplies only an index through an attempt-bound callback. Rust
resolves that row and emits the exact full-display selection; JavaScript cannot
construct a native display name, handle, revision, geometry or crop request.
The choice must actually enter the control socket before a corresponding media
binding is accepted. The binding must match the chosen display. Visible dimensions must be native
unless the explicit scaled-picture extension below was selected.

The host accepts exactly one selection from the original catalog and validates
the complete choice again through the same discovered worker before encoder
configuration. Renewal, clock, local revocation and socket closure continue
while the picker is open; topology changes are checked without capturing pixels.
The original startup ceiling still applies: ten seconds normally, or thirty
seconds total when a timely local-consent notice selected that budget. Catalog
arrival and user choice never start a new timer.

Empty catalogs, stale or foreign choices, crops, duplicate/replacement catalogs,
repeated selections and mismatched media bindings are terminal. The original
worker's cleanup remains retained if the wait is cancelled. No mid-session
switch or worker replacement is implied. Without the negotiated capability,
the host retains its existing local origin/first-display selection.

## Optional scaled picture

The existing `scaled-picture` version **1** capability can be selected on
this WSS profile together with `display-selection` v1. An installed host
advertises it only when its registered capture factory can produce the fitted
picture. The viewer advertises it only for an explicit local maximum picture
box selected before ClientHello. Native-size sessions preserve the existing
offer and SelectedConfiguration encoding.

SelectedConfiguration appends the existing canonical `Selection.picture`
width and height, each big-endian u32, after the selected capabilities. The
normal HostCapabilities intersection and SessionOpened echo bind this box to
the original negotiation. The browser accepts axes from 64 through its existing
maximum dimension; normal coded-pixel, access-unit and decoder budgets still
apply independently. Fractional, nonfinite, negative and wrapping JavaScript
values are rejected before conversion at the WASM boundary.

The approved catalog, SelectDisplay, media display handle, geometry generation
and cursor coordinates always describe the complete original display.
Both endpoints compute `Display::picture(selection.picture)`. This browser
stream has a private source and therefore requires exactly that resulting
visible width and height. Coded alignment padding may be larger, within the
existing limits. Arbitrary crops, a different canonical size, native fallback
above the box, and a box without the selected capabilities are refused before
native encoder/decoder admission.

The box never authorizes another display, changes local capture settings or
relaxes observation. It remains fixed through recovery and browser resize.
A new size requires a fresh connection. An unsupported requested size is
`browser_picture_unavailable`; malformed dimensions or mismatched configured
pictures are `browser_picture_invalid`. JavaScript receives original display
dimensions separately from visible picture dimensions and makes no wire or
admission decision.

## Video attachment

After SessionOpened and its control BindingAccepted, the host sends a video
StreamBinding on the control socket. Its payload is:

| Field | Encoding |
|---|---|
| Video binding ID | u32; nonzero and distinct from the control binding |
| Host boot, OS session, remote session | Three original 16-byte IDs |
| Display | Original 16-byte display handle |
| Geometry, codec configuration, recovery, viewport | Four original u64 generations |
| Role | u8, exactly 3 (video) |
| Direction | u8, exactly 1 (host-to-viewer application media) |

The complete descriptor is 102 payload bytes. Every parent identity must equal
the original control tuple; every media generation is explicit and nonzero.
The viewer accepts the descriptor with BindingAccepted: the header retains the
control binding and the four-byte payload names the video binding.

The host then sends ChannelTicket on control. Its payload repeats the complete
descriptor followed by:

| Field | Encoding |
|---|---|
| Ticket | 32 opaque, unpredictable bytes; never a URL or diagnostic |
| Deadline | u64 original host-monotonic microseconds |
| Outstanding-byte allowance | u64 |
| Outstanding-picture allowance | u32 |
| Credit epoch | u64, nonzero |

This is 162 payload bytes. ChannelAttach is the first binary application
message on the video socket and repeats the **entire exact grant** under the
video header binding. After checking both original admissions, the host
atomically consumes its role-specific ticket and returns ChannelAttached
with the same grant. An ID alone, changed limit, changed epoch, expired grant,
replay, wrong peer, or second attachment refuses. The current owner permits
one attachment only; replacement/reconnect is a new session.

## Decoder and media ownership

The attached video socket uses the canonical DecoderConfiguration,
DecoderConfigured, RecoveryAccessUnit and FirstFrameDecoded sequence. Ordinary
FrameProgress and encoded payload/recovery records retain their existing
schemas, source evidence, reference relationships and decoder binding. Each
binary WebSocket message contains exactly one bounded FRD0 record. Dispatch
validates the complete envelope, kind and logical channel before the specific
canonical decoder checks the original binding and state.

Host selection comes from its actual discovered display catalog. The real
capture worker, selected encoder and decoder configuration are retained by
the original desktop owner. Neither SessionOpened nor a configured decoder
proves a decoded or visibly presented frame. View-only readiness never creates
an input lease. Original source/clock evidence and display deadlines remain
required at output and final presentation.

## Recovery after an established decoder failure

The optional `browser-recovery-wss` version **1** capability permits recovery
within the original Observe session. It requires positive selection of
`browser-video-wss` v1, `clock-correlation` v1 and `hevc-decoder-startup` v1.
Without matching selection, decoder failure retains its existing terminal
behavior. This extension does not add control, reconnect a socket, replace the
capture worker, repeat local approval or consume another attachment ticket.

The viewer sends the existing canonical reliable `RecoveryRequest` on the
**original video socket**, bound to the entire failed decoder tuple. Its reason
is `ReferenceExpired`, `RecoveryExpired` or `DecodeFailed`; the optional
last-useful frame names successful decoding, never receipt or presentation.
The request is 131 complete bytes (the 24-byte FRD0 envelope, 96-byte decoder
binding and 11-byte version/reason/optional-frame suffix). The request has no
peer-selected replacement generation or resource allowance.

The host retains the same source, observation authority, display selection,
codec configuration, logical video channel and cumulative credit owner. Only
the recovery generation advances, by exactly one checked successor; exhaustion
terminates rather than wrapping. Host boot, OS session, remote session, display,
geometry, viewport, codec generation and compact binding ID remain unchanged.
The same exact HEVC declaration and `hvcC` must still apply. Changed parameter
sets or display configuration require a separately supported reconfiguration,
not this recovery path.

Any already-started picture/write completes under its original ownership and
deadline. The host then sends a canonical `DecoderConfiguration` with the exact
successor tuple on the same ordered media socket. This record is the chain
barrier. Decoder configuration, requests and acknowledgments carry the complete
tuple, but the existing progress, recovery-chunk and video-payload schemas carry
the compact media binding rather than a separate recovery counter. Their
generation follows the ordered barrier and original receiver ownership: the host
must finish every old media write before it, and the client must retire the old
receiver before admitting media that follows it. The client can discard bounded
obsolete pictures while awaiting that barrier but must retain and reconcile
their original receive and native-resource reservations. Unknown bindings,
unsolicited configurations, generation skips, old acknowledgments and another
socket cannot advance it.

The failed native decoder is closed and all its escaped output resources are
positively disposed before a successor decoder is admitted. Its local instance
identity also changes, so delayed callbacks cannot become output from the new
decoder even though the codec configuration is unchanged. The startup sequence
then runs again: `DecoderConfigured`, one complete verified IDR, and
`FirstFrameDecoded` for that exact recovery picture. Decoding and visible
presentation remain separate; no recovery milestone asserts input authority or
refreshes the age of old pixels.

There is one pending recovery, and the browser permits at most three recovery
attempts during one Observe session. Each endpoint keeps its own original
six-second absolute budget: the client's starts at the first local failure, and
the host's starts at first receipt of that request. These budgets include native
cleanup, outstanding writes, configuration, credit reconciliation, IDR delivery
and first-decode acknowledgment. Progress, duplicate requests and another
acknowledgment never restart either clock. Repeated failures also remain subject
to the original sender's bounded recovery admission policy; a failed recovery
does not silently create another attempt or observation session.

The original credit epoch, counts and byte ceilings survive recovery. A failed
picture's reservation is returned only after its actual receive/native resources
are released. The host waits for the old outstanding reservations to drain
before admitting the recovery IDR; it neither grants fresh credit nor treats a
closed decoder as receipt of unseen in-flight data. Control renewal and clock
exchange continue independently throughout the bounded recovery. Cursor output
is hidden while the view is not usable, and subsequent cursor observations must
belong to the successor view rather than reviving a failed-chain observation.

## Optional host playback audio

`browser-audio-wss` version **1** is an optional downlink extension selected
only for Observe sessions. Both peers must select the existing browser-video,
clock-correlation and HEVC startup capabilities. The host offers audio only
after an explicit local playback choice; the viewer offers it only after an
explicit choice before its original ClientHello. Any required local approval
discloses playback. Negotiation alone never launches capture, creates
observation authority or enables a microphone.

A third physical TLS/WebSocket connection at `/ws/audio-down` carries only
audio attachment, configuration, packet, stop and receiver-credit records.
It retains its own installed-Tailscale admission and the same exact Origin,
Host/SNI and full authenticated-peer comparison as video. Audio's independent
TCP stream isolates its backlog from video/control but remains subject to
head-of-line blocking. Native QUIC audio wire encoding remains unchanged.

### Audio attachment

The client retains the original connection's ten-second ceiling while waiting
for its first audio grant. Only the existing validated local-approval notice
can select the thirty-second ceiling from that same original connection start.
Video readiness does not disable this audio timer. Expiry retires audio only;
a late ticket cannot revive it. A timely grant then selects its own immutable
attachment/configuration deadline without refreshing either observation or
packet lifetime.

After the original video enters its running state, the host may send one
ChannelTicket on control with this complete payload:

| Field | Encoding |
|---|---|
| Original control binding ID | u32 |
| Original host boot, OS session, remote session | Three 16-byte IDs |
| Audio binding ID | u32; nonzero and distinct from control and video |
| Role and direction | u8 7 (AudioDown); u8 1, host to viewer |
| One-use ticket | 32 opaque bytes |
| Attachment deadline | u64 host-monotonic microseconds |
| Outstanding byte allowance | u64 |
| Outstanding packet allowance | u32; one through four |
| Credit epoch | u64; nonzero |

The payload is 118 bytes; the complete FRD0 record is 142 bytes.
ChannelTicket uses the original control header binding. ChannelAttach, the
first audio socket record, and ChannelAttached repeat the exact entire grant
under the audio header binding. The role uses the canonical AudioDown
assignment. Tickets are unpredictable, role/peer/session-bound, short-lived
and consumed once. Changed parent identities, a video binding reused for
audio, changed limits, replay or an expired grant cannot attach. Audio has no
replacement socket or renewed ticket within this connection.

The host creates demand on its existing supervised AudioSource only after
consuming that ticket. Its original worker-retirement receipt survives socket
cancellation. Audio source failure stops audio; it does not create a new source
or revoke otherwise live video observation.

### Configuration, packet age and output

AudioConfiguration, AudioConfigured and AudioStop retain the canonical
downlink schemas. The initial profile accepts 48 kHz mono/stereo Opus with
10 ms or 20 ms packets, at most 960 decoded frames per channel and 1,275
encoded bytes. The installed host emits stereo 20 ms packets. One exact
configuration generation is supported per attachment. A changed source or
output device retires this audio lane; a fresh explicit connection is needed.

A positive AudioConfigured must actually enter the original audio socket
before the client admits packets. The host also waits for its matching
acknowledgment and sends only audio captured afterward.

Each positively negotiated browser AudioPacket is one outer FRD0 AudioPacket
record containing `captured_host_us:u64`, `playout_deadline_us:u64`, and
one complete canonical AudioPacket record under the same audio binding.
Its total record ceiling is 2,048 bytes. The nested packet retains its original
direction, generation, increasing sequence, sample position, duration and Opus
payload. The host-clock fields are separate from the sample timeline.
The capture anchor is the original supervised capture request, not a claimed
physical device timestamp. The end-of-output deadline must be later than that
anchor and at most 140,000 microseconds after it.

The receiver converts that deadline through its existing conservative clock
correlation and retains the chosen local bound. Receipt, decoding, later clock
refinement and scheduling cannot renew a packet. Rust checks both that bound
and the confirmed observation before decoding and immediately before native
output, including the **entire** scheduled output horizon. Native preparation
cannot reuse an earlier permission. The JavaScript boundary limits that horizon
to 100 ms and validates the actual decoded rate, channels, frame count and
finite PCM before scheduling. Expired output is discarded, never queued for
catch-up. The profile makes no synchronized-A/V or physical audibility claim.

### Original resource credit and retirement

Every admitted packet reserves 72,544 bytes and one slot. The byte charge
covers four stereo float-PCM copies, bounded encoded/JSON/JavaScript
representations and bookkeeping. The maximum is four packets and 290,176
bytes, additionally bounded by the selected protocol limits. Native decoder
work, escaped AudioData, copied PCM and scheduled sources retain their original
reservation. Decode completion alone does not release it.

Cumulative ReceiverPressure travels on the original audio socket with its
original control parent, audio binding, AudioDown role and credit epoch.
Released bytes must equal released packets multiplied by the fixed charge;
queued bytes and items must agree in the same way. Over-release, foreign
epochs and mismatched byte/count receipts are terminal for audio. Credit
starvation retains only the production source's existing count/byte/age-bounded
ring; it cannot accumulate another sender backlog.

Explicit mute, audio failure, disconnect, hidden-page retirement and original
observation expiry stop new native output. An observed suspension/interruption
of an already running output context stops its scheduled sources and retires
that graph; an application resume cannot replay its old PCM. Local AudioContext creation happens
only in the user's explicit Connect gesture; it does not imply a microphone
permission request. Reconnect cannot replace a decoder, output graph or socket
whose original disposal remains incomplete. A positive native graph close is
required even after node-level start/stop failures. Late native callbacks
dispose only their original resources and never acquire fresh authority.

## Confirmed remote cursor

The optional `browser-cursor-wss` version **1** capability requires the selected
`display-selection` v1 catalog and Observe role. Absence preserves the existing
view-only profile. Both peers must advertise and select it; declaring these
records alone does not enable runtime forwarding. This capability is distinct from native
`remote-cursor` v1; native cursor position encoding remains unchanged.

After the host accepts the original FirstFrameDecoded acknowledgment, it may
sample the confirmed pointer from the **same admitted capture source** at most
twenty times per second. The sample time is host-monotonic microseconds taken
before the native read. Coordinates are already relative to the captured
display in original display pixels; global desktop origin is not subtracted
again. A moving query retains the last confirmed position and its original
sample time. Unsupported observation stops this lane, and outside or
unrepresentable pointers hide the last known target without guessing a new
location.

Shapes, positions and consumption acknowledgments use the original physical
control WSS connection. Their FRD0 header binding is the original **control**
binding. Logical channels remain MediaConfig for CursorShape, Video for
CursorPosition, and Control for CursorAcknowledged:

| Record | Payload | Complete bytes |
|---|---|---:|
| CursorShape, `0x0038` | Existing canonical shape ID, dimensions, hotspot, scale, flags and checked RGBA8 bytes | At most 65,536 and the negotiated control limit |
| Browser CursorPosition, `0x0039` | Media binding ID; complete decoder view tuple; original sample time; canonical position fields | 161 |
| CursorAcknowledged, `0x003a` | Media binding ID; complete decoder view tuple; consumed position sequence | 132 |

The view prefix contains a u32 media binding ID, the original host boot,
OS-session, remote-session and display IDs (four 16-byte values), then geometry,
codec configuration, recovery and viewport generations (four u64 values).
The position appends a u64 original host sample followed by native cursor
position fields: shape ID u32, x and y signed 32-bit values, geometry u64,
sequence u64 and flags u8. The sequence and sample time must be nonzero, and
the position geometry must equal the full original view. The acknowledgment
appends only the exact consumed u64 sequence. Fixed integers use the existing
big-endian FRD0 representation. Native v1 position records cannot parse as
browser timed positions, or vice versa.

The host reuses the bounded native cursor shape map and per-viewer cache
mirror: sixteen shapes and 1 MiB of RGBA bytes in each cache. An image that
exceeds this viewer's complete-record allowance selects the existing reserved
fallback shape instead of allocating or transmitting an oversized record.
Visibility, host-composited and pointer-lock flags retain their canonical
meaning; only the viewer designated by those flags draws the overlay.

There is at most **one** original update awaiting browser consumption. While
that update owns the socket, newer pointer observations replace only a single
unsent target. The client acknowledges only a structurally valid position for
the exact original view, including valid positions already too old to draw.
The acknowledgment is not a frame, receiver-credit, presentation, source
freshness or input-authority receipt. Duplicate or foreign acknowledgments
refuse. An early acknowledgment cannot release a write that has not finished.

The control writer drains pending authority, clock and ordinary control records
before taking cursor work. Both a required shape and its position share an
absolute write deadline of original sample time plus 250 ms; obtaining a writer
turn does not renew it. An unwritten expired update consumes its sequence but
creates no delivered-shape receipt. Once any WSS record starts, the existing
write custody retains cleanup through completion or terminal failure; a
partially written record is never discarded so another record can overtake it.
An unanswered update disables cursor forwarding for that original view after
two seconds from its original sample. A late acknowledgment may retire that
original receipt but cannot restart forwarding.

The browser correlates the original host sample through its existing clock
owner. Conservative age must be below 1.5 seconds and the original view must
still be fresh, visible and focused before an overlay is exposed. Later clock
samples, repeated sequence-bearing copies, redraws and resize callbacks cannot
extend an observation's original deadline or revive a retired sample. Expiry,
focus or visibility loss, stale view, session retirement and replacement hide
the overlay. A new observation must carry a strictly newer host sample.

Rendering is an independent bounded cursor canvas, clipped to the visible
video rectangle and scaled from original display pixels. It does not retain
VideoFrames, repaint desktop pixels, assert a native presentation witness or
grant remote input control. Physical cursor visibility and live platform
qualification remain separate evidence requirements.

## Receive credit and bounds

The video record ceiling is 65,536 bytes. Outstanding compressed-resource
credit is at most 2,097,152 bytes and four pictures, additionally bounded by
the negotiated protocol limits and the host's configured ceilings.

Before the first payload fragment, the host sends canonical FrameProgress and
charges the complete picture as `3 * encoded_access_unit_bytes + 4096`. The
maximum encoded access unit is therefore 697,685 bytes. The overlapping copies
and bookkeeping reserve account for receive, WASM conversion and WebCodecs input ownership;
a host whose selected whole-picture bound cannot fit its granted credit must
refuse before starting capture. A partial write does not refund the charge.

The receiver retains that original reservation through reassembly, queued
decode, original callbacks and escaped native frame ownership. Queue pruning
and resource closure reconcile the same reservation even when no later packet
arrives. Cumulative ReceiverPressure returns bytes and picture counts only
after those resources are released, under the original channel and credit
epoch. Writability, outbound bufferedAmount, receipt, decode and presentation
are not interchangeable credit receipts.

Expired authority and obsolete generations prevent further writes, decoder
admission or freshness claims. Source retirement is retained independently of
either socket future; a closed transport is not evidence of worker exit.

