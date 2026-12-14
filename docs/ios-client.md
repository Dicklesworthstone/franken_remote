# iOS client

The FrankenRemote iPhone and iPad app (`mobile/ios/FrankenRemote`) views and
controls a FrankenRemote host over the user's tailnet. Its Rust core is
`crates/fr-mobile-ffi`: frd's own reconnecting viewer stack, a named dialer in
`fr-tailnet`, VideoToolbox decode behind fr-media's HEVC guard, and a
hand-written C ABI (`include/fr_mobile.h`, ADR 0003). The SwiftUI app draws
with Metal and turns touches and keys into the host's granted input.

This note records the decisions that differ from the desktop clients and why.

## Tailscale is the network, the name and the host's authority

The owner's direction (2026-11-09): "the whole thing should be built around
tailscale as providing the auth, the list of available machines, etc."

On macOS and Linux the clients read Tailscale's LocalAPI: they resolve a peer,
check its identity and list machines there. iOS gives other apps none of that.
Tailscale's iOS app is a Network Extension; its LocalAPI lives inside the
extension, and there is no shared container, socket or URL scheme another app
can query. What another app does get from it:

- **Reachability.** Packets to tailnet addresses (100.64.0.0/10,
  fd7a:115c:a1e0::/48) go through Tailscale's tunnel.
- **Names.** With MagicDNS on, the system resolver answers
  `<machine>.<tailnet>.ts.net` with the machine's tailnet addresses.

The app is built on exactly those two, plus checks of its own:

1. The user names a machine by its full MagicDNS name. `HostName::parse`
   accepts exactly four labels, `<machine>.<tailnet>.ts.net` (ASCII letters,
   digits and inner hyphens; stored lowercase). An IP literal, a short name, any
   other suffix, a trailing dot or a wildcard is refused before anything
   resolves.
2. Without an explicit listening address, the session resolves the name on a bounded resolver thread (at most two at
   once, five seconds). Every address must be a tailnet address; a name that
   resolves anywhere else ends the session (`FR_END_OUTSIDE_TAILNET`), so
   MagicDNS being off can never send the app to a public address with that
   name. No address at all is `FR_END_NAME_UNRESOLVED` (usually: Tailscale is
   not connected on the phone).
3. The host is authenticated by TLS: its Tailscale-issued Let's Encrypt
   certificate must be valid for exactly that name, chaining to ISRG Root X1 or
   X2. The two roots are embedded in the app; rustls cannot use the iOS trust
   store. The repository keeps no certificate files (`.gitignore`), so
   `fr-mobile-ffi/build.rs` copies them from the build Mac's
   `SystemRootCertificates` keychain, selected by their pinned SHA-256
   fingerprints, and the tests check the embedded bytes again.
   A certificate for another name, or one chaining to any other root, is
   refused (`FR_END_TLS_REFUSED`).
4. The first successful connection records a pin for the name and its sorted
   tailnet addresses (`fr-pin-v1 <name> <address>...`). A connection can use a
   previously pinned address or add an address from a family the pin does not
   yet contain, after authentication. A different address in a pinned family
   is an identity conflict. A machine re-created in Tailscale can get new
   addresses. Use **Forget the saved address pin** to replace its old pin.
5. The host authorizes the phone. frd reads its own LocalAPI: it resolves the
   phone's tailnet address to a node and user (whois) and applies its host
   policy (own-user sharing, approval, capability limits). Tailscale is the
   authority for who the phone is; frd's policy decides what it may do.

**Sharing and opening a machine.** In Machines, touch and hold a saved row and
choose **Share machine link**. A link such as `fr://studio.tail1234.ts.net:9443`
contains the full MagicDNS name and service port. The iPhone and iPad app accepts
`fr://` and `frs://` and uses the same certificate-checked connection for both.
Omitting the port selects 8443. A Mac can add `?via=` followed by a listening
Tailscale address. The receiving app displays
the address and uses it to reach the named machine after the user accepts.
TLS still verifies the full machine name, and the host checks the peer through
Tailscale. A link cannot replace a previously pinned address. Credentials, IP
literals as hostnames, paths, unrecognized query parameters and fragments are refused.
The recipient reviews the machine and can open its **Connection details**, then chooses
**Save and view only** for a new machine or **View only** for a saved one.
FrankenRemote tries the link’s port and address and saves them when viewing
begins. A failed connection leaves any existing entry intact.
Opening a link during a connection leaves the current session in place.
If a terminal or messaging app displays the link as plain text, copy the output
of `fr hosts link ALIAS` into **Add a machine**. When the link includes a
Tailscale address, tap **Review machine**. **Connection details** shows the
advertised port and each IPv4 or IPv6 address. Tap **Save and view only** or
**View only** to try the permitted routes, or **Dismiss** to leave Machines
unchanged. When the host advertises both families, the authenticated connection
chooses the address that is saved. For a name and port without a routed link,
**Save** creates or updates a bookmark for later use.

**Scanning a Mac’s setup code.** The Mac displays the animation when its host
is ready. On the phone, tap **Scan setup code**, allow camera access and point
the camera at the Mac. The scanner verifies that the frames match, then
FrankenRemote opens a view-only connection and saves the machine when viewing
begins. If the Mac can listen over both Tailscale address families, the code
includes both routes. FrankenRemote prefers IPv6 and tries IPv4 after a
transport failure. It saves the address that answered with the named TLS
certificate. The camera runs locally while the scanner is open and the app is
in the foreground. After an unreachable connection, **Scan setup code** opens
the scanner again from the error screen. Sending a machine link provides an
alternative to scanning, including for older Mac host builds.

**Manual setup.** In **Add a machine**, enter the full `.ts.net` name. Use
the host’s actual listening port, either in the Port field or as `name:port`.
If the name alone cannot reach the host, enter its listening address under
**Connection details**. The address selects the route, and the named TLS
certificate identifies the machine.

**The machine list.** Tailscale offers no way for another iOS app to list the
tailnet's machines, so a FrankenRemote host lists them instead. A host started
with `frd run --directory` answers an admitted viewer with itself and that
viewer's own untagged machines, from its own Tailscale LocalAPI
(PROTOCOL_DIRECTORY.md). The app asks its most recently used saved machines in
turn (at most three, `TailnetDirectory` behind the `HostDirectory` seam in
`Core/HostStore.swift`) and shows the first successful listing under
"Machines on your tailnet". The last verified list stays visible if you
delete a saved machine, relaunch the app, or temporarily lose the directory
source. The app shows when it last received the list and only shows online
indicators with a current answer. A new refusal or connection failure appears
alongside the last listing.
The app never fetches while a session is starting or open. frd serves one
connection at a time and listens again only after a short cooldown, so a
session to the machine being asked waits for that fetch and its 400 ms
cooldown before it dials. This avoids the handshake stalls seen when the two
connections overlapped (bead fr-w4yu).

A listed machine opens directly: its entry carries a pin of exactly the
addresses the host listed (`fr-pin-v1 <name> <addresses>`), and the session
(`FrConfig.direct`) dials those addresses without the resolver, IPv6 first.
MagicDNS may answer only one family while frd serves only the other (a Mac
with IPv4 forwarding serves only IPv6); the listing has both. TLS still
verifies the certificate for exactly the listed name, and that machine's own
frd still admits the phone by WhoIs and policy. The machine's port is the
app's default port (frd's 8443 unless changed in Settings). A listed machine
the user already saved opens with its saved
port, pin and addressing mode. The core pins only
names in the answering host's own tailnet, and marks only that host as
serving; a pin a session observes that keeps every saved address and adds a
new address family replaces the saved one, any other change does not.

`fr_directory_fetch(config, context, done)` runs one fetch on its own thread
(at most four at once) and calls `done` exactly once with a JSON document:
`{"status":"ok","via","truncated","machines":[{"name","node_id","os","online",
"serving","ipv4","ipv6","pin"}]}`, `{"status":"refused","via","reason"}` with
the refusal's stable name (`directory_disabled`, `directory_unavailable`,
`required_capability` from an older host...), or `{"status":"failed","via",
"end","detail"}` with an `FR_END_*` code. Debug builds accept
`-FRDirectory <machine.tailnet.ts.net>`: save that machine if new, fetch, and
print a content-free summary (counts only).

### The named dialer (`fr-tailnet::named`)

`NamedClient::new(name, roots, timeout)` and `dial(cx, port, pin)` dial IPv6
first, then one IPv4 address, with the same QUIC profile as the
LocalAPI-verified desktop dial (`fr-tailnet/src/profile.rs`, shared by both).
frd's `native_connection::Client::named` runs frd's existing reconnecting
supervisor over it (`run_named_control_capable`, `run_named_observing`); the
observed pin is read back with `Client::pin_watch`. The desktop paths are
unchanged.

### Asupersync on iOS

Before becc05376, Asupersync gated its kqueue reactor to macOS and the BSDs.
On iOS the runtime fell back to timer-paced polling, re-polling every socket
each millisecond. Measured on the iOS simulator: 500 UDP round trips took
1.72 s that way and 21.5 ms with kqueue. While parked for 1 s on one receive,
the process spent 41.5-42.4 ms of CPU before the fix and 0.64-0.86 ms after.
becc05376 (in the workspace pin) adds `target_os = "ios"` beside
`target_os = "macos"` in the reactor's platform lists, so the iOS build uses
the pinned revision as is. `FR_CARGO_CONFIG` (for
`mobile/ios/scripts/build-rust.sh`) stays available for a local `[patch]`.

## The C ABI

`include/fr_mobile.h` is the whole interface; `src/abi_check.c` compiles it
with `-Werror` for every Apple target and static-asserts each struct's layout
against the Rust side (also asserted in `ffi/tests.rs`).

- Sessions are generation-checked 64-bit handles (ADR 0003). A handle used
  after `fr_session_free`, a double free or an invented value returns
  `FR_STALE`; it never reaches freed memory. At most four sessions exist at
  once (`FR_BUSY`).
- Every call is non-blocking and safe from any thread. The session runs on its
  own thread (a current-thread Asupersync runtime with the platform reactor);
  freeing a session starts its orderly close and returns at once.
- Events (`FrEvent`: state, pin available, video geometry, ended, overflow)
  are content-free and sit in a bounded queue of 64. When the app falls
  behind, the oldest non-terminal events go first and one overflow marker says
  so; the end event is never dropped.
- Pictures cross by reference: `fr_session_copy_frame` returns a +1
  IOSurface-backed NV12 `CVPixelBuffer` (no pixel copies).
- `fr_session_frame_display` supplies the approved original display for a
  retained frame's live connection attempt. The app uses that lookup and the
  frame's own picture dimensions for mapping; lossy VIDEO events remain
  notifications. `fr_session_frame_cursor` also requires the frame's sequence
  to follow the cursor's decoder reset. Both additions preserve the existing
  `FrFrameInfo` and `FrCursor` layouts and write nothing on refusal.
- Nothing in the core logs. Error detail (`fr_session_copy_detail`) is the
  typed failure's name only: no names, addresses, pixels, keys or text.

## Video

frd's worker drives an in-process presenter: fr-media's `HevcGuard` admits the
decoder record (the same admitted subset as the macOS viewer), every unit is
checked against the frozen parameter sets and its reference chain, and only
then reaches VideoToolbox (`src/vt_decode.c`, system frameworks only). A
refused record never reaches VideoToolbox; a decode failure closes that
decoder and recovery comes from a new IDR.

In **Settings → Remote video → Preferred resolution**, choose **Device size**
(the default), **1080p**, or **720p**. The app measures the connecting window
in physical pixels, including its current orientation and iPad split-view size.
1080p limits the requested box to 1920 × 1080 in landscape or 1080 × 1920 in
portrait. 720p uses 1280 × 720 or 720 × 1280. Both choices also fit the window.

The app sends this box in `FrConfig.picture_width` and `picture_height`.
A host with `scaled-picture` fits the selected display's aspect inside the box
before encoding. For example, a 5120 × 2880 desktop can arrive as 1280 × 720
on a landscape iPhone. A host serving an existing shared stream may keep that
stream's size, and a host without scaling sends its native picture. **Show
session statistics** displays the received stream size and the original display
size when they differ. Rotation and local zoom update the presentation.
Resuming or switching displays keeps the original request. A new connection
from the picker uses the current window and preference.

The app's Metal view requests the display's maximum refresh rate under nominal
conditions (up to 120 Hz on ProMotion iPhones). Low Power Mode limits the
request to 30 Hz. At fair, serious and critical thermal states, it requests
at most 60, 30 and 15 Hz respectively. When conditions improve, the view
updates its request automatically. These are local presentation targets;
actual cadence depends on iOS and the display. The view draws only when a
new picture, the geometry or the cursor changed. It
draws at the panel's own density (`UIScreen.nativeScale`), with the picture's
origin on the device pixel grid. Colour is BT.709 with the stream's range. To
stay crisp:

- at an integer number of device pixels per picture pixel ("Actual pixels"
  in the view menu, or a pinch that ends near it) luma is sampled nearest, so
  text is pixel-exact. An untouched view rests there instead of at fit when
  that is at most 15% smaller (a 1080p host on a landscape iPhone is one
  device pixel per picture pixel, not 1.09); "Actual pixels" may zoom below
  fit when the device has more pixels than the picture (an iPad);
- when the picture is shrunk to fit (a 5K desktop on a phone), each screen
  pixel averages up to 4×4 picture samples instead of aliasing small text;
- fractional magnification is bilinear.

Control depends on proof that the user can see the host: the app reports a
frame as drawn only from the drawable's presented handler (`presentedTime >
0`), and frd counts it only while the view is visible in the active app. The
simulator's Metal has no presentation feedback, so simulator builds report a
frame when the GPU completes the command buffer that presents it (the
nearest evidence there; device builds never use it).

### Scaled picture, touch and cursor geometry

The original display supplies the image aspect and cursor coordinate space.
The encoded picture supplies the texture samples and the input area's size.
`PictureMapper` fits the original display into that area using the shared Rust
viewport's integer dimensions and centered offsets, then applies local zoom,
pan and safe-area placement. Metal draws the complete texture into that same
image rectangle. Direct touches in the internal bars are refused; trackpad
movement stays inside the image.

For example, a 5120-by-2880 display encoded as 1582-by-888 has an input image
rectangle starting at x=2 with width 1578. Drawing across all 1582 columns
would make visible edge clicks fall outside the shared input viewport.
The mapper retains those offsets explicitly. Host cursor positions, shape
dimensions and hotspots start in original display pixels and scale through
that same rectangle before drawing or seeding the trackpad pointer.

Each mapping belongs to a live retained frame owner. An identical-size
reconnect still retires its predecessor's gestures, pointer and queued typing.
A decoder reset within one attempt cannot place its new cursor on an earlier
picture: the scoped cursor accessor requires a later publication sequence.
Cursor metadata is checked again after copying shape bytes so a concurrent
shape update cannot pair one revision's geometry with another revision's data.

The added Rust/C and Swift regressions cover geometry, ownership and refusal
policy. They are source-reviewed changes, not a live device result. The
`macos-session` Rust suite and the Xcode builds/tests below still require
execution after the 2026-11-16 changes. The dedicated
[iOS client workflow](../.github/workflows/ios-client.yml) now targets the
Apple session and shipping Simulator app; its results remain required.

## Approved display selection

The app opens a host with `fr_session_start_with_display` and
`FR_DISPLAY_CHOOSE`. A catalog containing one approved display opens it
directly. With several displays, a native sheet lists every approved row
(at most eight), with pixel resolution, desktop position, scale and
rotation. This runs before the first frame: the session screen polls startup
even when Metal has no picture or the picker covers its surface. Host
approval, catalog validation and the original startup deadlines continue
while the user chooses; opening a picker grants no input authority.
The remote surface remains hidden through the sheet's actual dismissal,
so a frame behind the picker cannot count as observed. As with any hidden
view, this retires a queued control-on-connect request; after choosing from
multiple displays the user takes control with a fresh **Control** action.

The C bridge copies a complete catalog using one nonzero, never-reused local
request token. The original host aliases, geometry generations and catalog
remain in Rust's existing bounded `DisplayRequest`. Row reads, selection
and cancellation must name that exact request. An incomplete copy is never
displayed, an accepted selection is consumed once, and a delayed tap or
sheet dismissal cannot act on a replacement attempt with identical rows.
Interactive dismissal and Cancel close the original still-pending startup.
The existing `FrConfig` layout and `fr_session_start` primary-display
behavior remain compatible with earlier callers.

**View options → Change display…** closes the current session first. The
app retains its original handle until `fr_session_reopen_status` confirms
that both its service and bounded cleanup succeeded; an ended UI event,
including `FR_END_OK` after a cancelled dial, is insufficient. A failed or
unconfirmed cleanup refuses the switch. The UI waits at most ten seconds
and, after successful cleanup, uses the same cancellation-bound 400 ms host
listener cooldown as the Windows viewer and directory handoff (fr-w4yu).
Disconnect, scene inactivity and backgrounding cancel the pending switch.

The replacement opens the original host name, port, dial mode and observed
address pin, even if its saved-machine row changed meanwhile. It obtains a
fresh approved catalog and starts observing. A control-capable session
stays capable of a fresh **Control** action, but the automatic control-on-
connect preference does not carry into a display switch. Queued typing,
held keys, sticky modifiers, gestures, inertia and the old picture mapping
are retired with their original owner; even an identically sized display
starts with a new mapping. This changes one selected full display by opening
a new session; it does not add simultaneous multi-display streams or an
in-place protocol switch.

Evidence: portable Rust selection tests cover one/many displays, original
request identity, token exhaustion, catalog changes and consumed choices.
C/Rust layout and prototype assertions cover the new bridge. Swift tests
cover bounded complete catalog copies, cleanup/cooldown/refusal sequencing,
original pinned destinations and gesture owner replacement. Apple SDK
builds, XCTest execution and live iPhone/iPad display switching still need
native qualification; source policy is not hardware evidence.

## Send a selected file to the host

A control-capable session now offers **View options → Choose upload copy…**
while it is viewing, before control is requested. Before that action the menu
explains that choosing creates a local copy, up to **256 MiB**, and may download
the file from its provider. The system document picker selects one regular
file; folders, packages, symbolic links and unknown metadata are refused. The
picker can cover the desktop, so the app marks the remote view hidden
throughout its actual presentation and dismissal. It never keeps an obscured
controlling session alive or claims that frames behind the picker were seen.

Selection asks the OS to make an upload snapshot on the one preparation worker
and pins that snapshot's native descriptor. This local copy and any provider
download happen before Send; no file bytes are sent to the remote host. After
the picker closes and a fresh picture is visible, choose
**Control**, wait for the host grant and file channel, then press **Send once**
in the small transfer panel. The host must separately enable receiving files
through its existing `frd run --files DIR` configuration. A host that declines
the optional file capability still permits ordinary viewing and control.

Choosing is disabled while control is pending or granted. If already controlling,
use **In control → Give back control and keep viewing**. This fences the original
input, waits for successful service and cleanup plus the existing host-listener
cooldown, then opens a fresh observing session to the same original pinned host.
It clears automatic control intent even when **Ask for control on connect** is
enabled. A multi-display host may ask for a fresh approved display choice.
Backgrounding, disconnect, expiry or failed original cleanup prevents that
replacement. Selected files, earlier Send actions and input never carry into it.

The local choice has the native owner's original two-minute budget and exact
connection-attempt token. Provider preparation, picker time and waiting for a
grant all consume that same budget. A changed connection, close, background
transition or discarded choice cannot adopt a later token. A provider callback
that returns after cancellation is collected only for its original selection;
it cannot replace a newer choice or send automatically. Only one preparation
task exists per session, including a cancelled task still waiting on its file
provider.

**Send once** is a separate explicit action after selection. It samples the
current granted input view and original native deadline, consumes the prepared
descriptor even if refused, and never queues a retry with a renewed ticket.
The current session cannot replay a chosen file after reconnect or display
switch. Files are uploaded through the existing bounded ATP lane and original
disk worker. Swift does not hash or buffer contents; the OS prepares the
disclosed local copy, and native content reads require the later granted Send.
Source validation, host quotas, safe staging and atomic publication remain in
the existing Rust file implementation. The host's receiving quota can be lower
than the iOS copy limit. A published file is not opened automatically.

The transfer panel distinguishes bytes **queued** from the host's actual
publication receipt. It also preserves host refusal, interrupted or uncertain
publication, unconfirmed durability and failed local cleanup. **Pause** and
**Resume** affect only that original batch's pacing and do not extend its
deadline. **Cancel** stops the current upload without deliberately ending the
desktop; it cannot retract a file the host already published. Every command
retains the batch whose state the user saw. Earlier receipts remain in the
native owner's bounded history, and the panel summarizes received and other
outcomes independently of the current transfer.

### Document-provider access and cleanup

The picker obtains open-in-place access without creating persistent bookmarks.
On the preparation worker, an ordinary coordinated read keeps the original
file protected while its type and known size are checked. A nested
`NSFileCoordinator.ReadingOptions.forUploading` read then creates the OS-owned
snapshot. Both the original and snapshot must be regular non-package files,
at most 256 MiB, with the same byte count and exact basename. A provider that
renames the snapshot is refused instead of publishing a temporary filename.

The native bridge opens the snapshot descriptor inside its accessor. Apple
explicitly permits later upload from that descriptor after the OS unlinks the
snapshot when the accessor returns. No coordination claim remains open while
the user requests control or the network transfer runs; the original document
can be edited without changing this selected upload copy. The app does not
implement its own temporary-file copying or deletion. Ordinary coordination
may itself download a provider placeholder before size preflight, so the copy
limit does not promise a limit on provider download traffic.

The original security-scoped URL remains retained for every accepted upload
until the native session reports that all of its original file sources have
actually been released. A terminal event or a cleanup deadline is insufficient
proof.

Closing the UI hands the original session handle and its bounded access owners
to a cleanup task. That task frees the handle and balances document access only
after the source-release witness. A stuck cleanup retains its original slot
under the existing four-session bound; it does not recycle permissions or
create unlimited replacement workers. Discarded, refused and expired choices
release their own access after preparation returns and their unsent descriptor
is discarded. Nothing from a selected URL, local filename or file contents is
written into diagnostic JSON.

Source regression coverage includes original selection tokens, bounded status
decoding, one-use picker callbacks, publication versus queue progress,
independent cleanup outcomes, and local-copy type, size and name boundaries.
The executor became unavailable during this implementation; Apple SDK
compilation, XCTest execution and live
iPhone/iPad transfers with local, iCloud and third-party providers remain
unverified. In particular, real picker dismissal, provider cancellation,
background cleanup and host publication require native qualification.

Apple API contracts:
[document-picker access](https://developer.apple.com/documentation/uikit/uidocumentpickerviewcontroller),
[balanced security-scoped access](https://developer.apple.com/documentation/foundation/url/startaccessingsecurityscopedresource()),
[coordinated reads](https://developer.apple.com/documentation/foundation/nsfilecoordinator/coordinate(readingitemat:options:error:byaccessor:)),
and [upload snapshots and descriptor lifetime](https://developer.apple.com/documentation/foundation/nsfilecoordinator/readingoptions/foruploading).

## Receive selected host files

The machine list's **Connect and receive files…** action asks for local
permission for that one control-capable connection. It prepares a private
per-session directory beneath the app's Documents/Received folder, with a
256 MiB file limit and a 1 GiB cumulative session limit. Repeated names use
the existing native keep-both conflict policy. A normal connection has no
receive permission. Read-only viewing cannot receive files, and a configured
receiver still waits for the current input grant and the host's positive
`file-download` negotiation. The host chooses what to send; the phone cannot
browse arbitrary host paths. Nothing received is opened or executed.

Filesystem preparation runs on one bounded Swift background worker.
`fr_download_destination_prepare` reserves one of four native preparation
slots **before** validating and pinning the directory. Its local token is
one-use and never reused. The foreground app checks that its original choice
is still current, then calls `fr_session_start_with_files`; every attempted
start consumes the token, including invalid arguments or a failed start.
That entry point performs no filesystem I/O and uses the existing
`Config.download`/`Download` owner, ATP framing and bounded disk worker.
The C registry admits the session before spawning its native thread, so a
capacity refusal cannot leave a running receiver with no retainable handle.
The existing `FrConfig` layout and start functions are unchanged. A cancelled
preparation, background transition, reconnect, control-to-view transition
or display replacement never replays receive consent into another session.

The session shows separate staged-byte progress, original atomic-publication
receipts, directory durability and cleanup. Reaching 100% staged is not a
saved-file receipt. **Stop receiving** cancels only the original download
direction; viewing and control continue, and prior publication receipts stay
visible. A missing host capability, size limit, integrity failure and uncertain
publication have distinct states. Status documents contain no names, paths or
file contents and are bounded to 32 KiB and 64 results.

The local **Received files** sheet opens from the machine list, or from the
finished session once its receive cleanup is confirmed. Files from active or
uncollected original receivers remain excluded. The app retains the native
session handle and destination through actual disk cleanup, even after its
screen is dismissed. A failed cleanup is not converted into a clean close by
a later cancel or UI dismissal; subsequent connection attempts wait for the
original receiver's positive cleanup witness. Old committed receipts remain
available separately from that result.

The file list is local, bounded and explicit about truncation. It excludes
staging names, symlinks, directories and packages. Selecting a row rechecks
its app-owned parent, file type, device/inode identity, modification metadata
and size before opening the native system share sheet. That is a check at
handoff; later URL access belongs to the OS share sheet, not an immutable
export snapshot. The user chooses where to copy or share it; the app does not
automatically preview it. After process restart, no previous native disk
worker survives, so completed regular names from an interrupted session can
also appear; private staging still does not. That filesystem listing is not
a substitute for the original transfer receipt or a durability claim.

The privacy manifest declares
`C617.1` for the receive catalog's metadata reads inside the app container,
alongside `3B52.1` for explicitly selected upload documents, using
[Apple's file-timestamp reasons](https://developer.apple.com/documentation/bundleresources/app-privacy-configuration/nsprivacyaccessedapitypes/nsprivacyaccessedapitype).

Source verification covers one-use destination ownership, reservation and
descriptor bounds, cancellation and stale-token rejection, staged versus
published results, preserved receipts after cleanup failure, and bounded
status projection. The iOS test target additionally exercises status parsing,
malformed receipt rejection, export policy and an actual replaced-path/symlink
case. Actual Apple C ABI compilation, XCTest, native share-sheet interaction,
device lock/data-protection behavior and a live host-to-iPhone transfer still
require the Apple SDK and device qualification; Linux policy tests do not
establish those results.

## Text clipboard

Turn on **Share clipboard text for one connection** below Machines before
opening a control-capable session. The choice starts off and expires on the
next connection attempt or when the app leaves the foreground. Normal control
works without reading clipboard text. Sharing starts only after the host grants control,
both peers negotiate clipboard support and the original lane completes its
readiness exchange. A view-only connection never requests it. A host that lacks
or declines this optional capability leaves ordinary viewing and control
available; the clipboard bar reports the refusal.

The active SwiftUI app keeps a **Text clipboard sharing on** bar and **Turn off**
button visible even when its input toolbar fades. The bar services its original
owner every 50 ms. An actual hide, app deactivation, an expired 300 ms presence
check, or Turn off retires that owner permanently. A late callback cannot renew
it. Opening a received-files sheet or the Give back control dialog fences
sharing before presenting the modal. The native gate also refuses uncertain
foreground/key-window state. Display switching starts a fresh observing session
with clipboard sharing off, and an automatic retry cannot recreate a configured
clipboard owner. Direct application/scene deactivation notifications fence the
original handle synchronously, without waiting for a SwiftUI render or relying
on the local elapsed-time clock to include device sleep.
Opening another controlling session is a new local action. Disabling sharing
does not clear or restore either device's clipboard.

The native implementation is in `fr-mobile-ffi/src/ios_clipboard.rs` and
`ios_clipboard.m`. It supplies real UIKit operations to the existing bounded
native clipboard synchronizer; text does not pass through Swift, the C status
ABI, logs or diagnostic events. One original clipboard worker owns each
synchronous main-queue call and all of its borrowed buffers until the call
actually returns. Closing the session fences authority first and retains that
worker until its native call and cleanup finish. There is no detached UIKit
block that can publish after cleanup has been reported complete.

Before each content read or publication, the main-queue adapter checks the
active application, the visible local privacy control and the original
session/view/lease/switch generations. Publication checks the same immutable
host-clock item deadline immediately before `setItems`. Incoming content stays
under the protocol's 1 MiB validated UTF-8 limit and is published as text only;
it never invokes an application paste or opens a file or URL. Native reads copy
at most 1 MiB into a Rust buffer, which is cleared on drop. UIKit owns its
returned NSString and operating-system clipboard copies; the app does not claim
to erase those objects.

UIKit metadata, including `hasStrings` and pasteboard types, is sampled without
requesting text. The original worker reads the Sendable pasteboard's string
outside the UI queue between synchronous foreground and revision checks.
This keeps the interface responsive while waiting for iOS's cross-app
paste permission. Denial is a native refusal, never a successful empty copy or
a bypass of the operating-system prompt. Publications set
`UIPasteboardOptionLocalOnly`, preventing this app's received text from being
offered through Universal Clipboard. See Apple's
[UIPasteboard overview](https://developer.apple.com/documentation/uikit/uipasteboard),
[hasStrings](https://developer.apple.com/documentation/uikit/uipasteboard/hasstrings)
and [UIPasteControl permission behavior](https://developer.apple.com/documentation/uikit/uipastecontrol).

Apple documents that
[`changeCount`](https://developer.apple.com/documentation/uikit/uipasteboard/changecount)
advances at the end of a run-loop turn. Each publication therefore includes a
fresh private representation marker owned by that original session. Rust
records a new publication revision immediately and retains its source stamp
when the native count advances later with that exact marker still present.
This prevents the deferred notification from echoing received text back to the
host. A genuine local copy without the marker gets a new revision even when
its text happens to match an earlier copy. Counter regression, missing
publication provenance and revision exhaustion retire the owner. No text hash
or content comparison is used to guess provenance.

The C ABI adds `fr_session_start_with_clipboard` and content-free
status/presence/stop functions. Existing start entry points preserve their
clipboard-free behavior. Status separates native startup from submitted,
uncertain and refused publication receipts; an uncertain earlier publication
remains visible after sharing stops. A status read never grants permission.

The portable Rust tests exercise deferred native change counts, repeated
publications, local revisions, missing markers, counter exhaustion, actual UI
presence, expiry, clock regression and terminal Off. Swift tests cover the
content-free state displayed by the bar. UIKit compilation, Swift/XCTest and a
physical iOS-to-host copy in both directions still require the Apple build and
two-machine environment; portable policy tests do not qualify those paths.

## Input

The app requests keys, absolute pointer, buttons, line scroll, optional
precise logical scroll and committed Unicode text. It never synthesizes
repeat; a held key stays held until released. The original connection offer
advertises precise scroll and committed text independently. The requested
operations are then intersected with the host's negotiated profile before
the control request: a host without text support keeps physical-key control,
and a text call returns `FR_UNSUPPORTED`. Hosts without precise scroll retain
the separate line-scroll gesture producer described below.

- Positions use the encoded-picture-sized input area. The app undoes its
  local zoom, pan, rotation and safe-area placement (`PictureMapper`) and
  keeps the original display's integer image rectangle within that area.
  Points in its letterbox bars or outside it are refused (`FR_OUTSIDE`).
  A drag that leaves the image releases at its last point inside.
- Scrolling sends whole 16.16 lines, at most 16 per axis in one event.
  Fractional carry retains its earliest input deadline and clears when it
  expires or other input intervenes. Oversized whole actions are refused;
  they do not become a backlog for later gestures.
- Hardware keyboards send HID usages one-for-one (`UIKey.keyCode` are page-7
  usages). Single ASCII characters and shortcut keys use the US-layout
  physical-key path, including sticky modifiers. A callback with multiple
  ASCII characters uses the whole-text path when the host grants that
  capability and no sticky shortcut modifier is active, so ordinary paste
  and dictation do not become a long series of physical key presses.
- A callback containing Unicode or another character without a physical-key
  mapping submits the **entire completed value once**, synchronously through
  `fr_session_text`. Mixed ASCII/Unicode values are never split into a key
  prefix and a text suffix. The limit is 4,096 UTF-8 bytes; an empty, oversized
  or embedded-NUL value is refused whole.
- Unicode never enters the app's typing queue. Pending ASCII keys, hardware
  keys held down or active sticky modifiers refuse the new value before any
  prefix or modifier side effect. An unsupported, busy or unavailable host
  produces a content-free notice, and the value is discarded. A later frame,
  readiness change or reconnect cannot replay it; the user must enter new
  input explicitly.
- Physical strokes that wait for capacity retain one opaque Rust capture
  taken before the original callback is classified or mapped. Every retry
  keeps its original source, complete view generations, suspension history,
  stroke index and exclusive input deadline. That deadline is at most the
  existing 100 ms native-event budget, shortened by the original checked
  input bound and time spent waiting to capture. A busy stroke has queued
  no modifier or key effects. Rust reserves capacity for its complete
  modifier/key/release sequence and releases only modifiers it pressed.
  An expired stroke, changed context or newer input overtaking a waiting
  callback ends the original control source; dependent keys are discarded
  and the normal host-held-state cleanup runs. A delayed shortcut cannot run
  after an intervening pointer or hardware-key action.
  A later capture or ticket cannot give the old callback a new lifetime.
- The physical queue holds at most 4,096 strokes; an oversized callback
  refuses as a whole before a prefix is queued. Rust also bounds outstanding
  callback captures to 64. Closing the keyboard, losing focus, replacing the
  session or ending control clears retained callbacks. A host without text
  capability retains physical ASCII input with these same limits; a long
  paste that cannot fit its original deadline is refused rather than typed
  after a stall. Whole-text refusal never falls back to physical keys.
- The Rust committed-text capture retains one original timestamp and source/view context
  through its existing bounded queue. A changed or unready context refuses
  the whole capture while keeping physical-key control available. Acceptance
  into that queue is not a guarantee of atomic OS insertion: native delivery
  can still fail or report a partial effect, and those outcomes are never
  replayed automatically.
- The view uses the default keyboard with `UIKeyInput`. This handles complete
  committed callbacks from supported keyboards or paste; it does not add a
  `UITextInput` composition or preedit implementation. While the keyboard is
  up, the picture stays above it.
  The extra-keys bar has Esc, Tab, sticky Ctrl/Opt/Cmd/Shift (tap: next key;
  tap again: locked; again: off), arrows, forward delete, Home/End, Page
  Up/Down and F1–F12.

### External mouse and trackpad

On iPad, an external mouse or trackpad controls the host with absolute
coordinates while control is granted. The finger **Trackpad / Direct touch**
setting does not change the physical pointer's behavior.

| External input | Host input |
| --- | --- |
| Hover over the picture | Absolute pointer motion |
| Primary click and drag | Immediate primary-button press, motion and release |
| Secondary click / trackpad secondary click | Secondary-button press and release |
| Middle click | Middle-button press and release |
| Wheel or two-finger trackpad scroll | Horizontal and vertical scrolling at the original pointer position |
| Hardware keyboard plus pointer | Existing HID key/modifier path alongside physical pointer input |

`RemoteSurfaceView` routes `UITouch.TouchType.indirectPointer` to the bounded
`ExternalPointer` translator. Those contacts never enter the finger tap,
long-press or pinch state machine. Hover uses `UIHoverGestureRecognizer`;
native scroll uses a `UIPanGestureRecognizer` with
`allowedScrollTypesMask = .all` and no allowed touch types, preserving raw
finger handling. The app explicitly opts into
`UIApplicationSupportsIndirectInputEvents`. These are the UIKit APIs described
in Apple's [trackpad and mouse input session](https://developer.apple.com/videos/play/wwdc2020/10094/)
and [native scroll documentation](https://developer.apple.com/documentation/uikit/uipangesturerecognizer/allowedscrolltypesmask).

A drag retains its original picture mapping and at most three physical button
contacts, each with its own immutable begin time. A scroll retains its original
begin time, picture anchor, negotiated line/precise unit and speed setting.
A delayed predecessor callback cannot release a newer contact (including a
reused secondary identifier in a chord) or clear a newer scroll accumulator. Native cumulative translation contributes only its new
delta; picture resolution, local zoom and display density do not scale it.
UIKit has already applied the device's natural-scroll preference. The app adds
no second momentum producer and never retries a refused delta or converts a
refused precise gesture to lines. Hover during a drag or scroll sends no
competing pointer event, so it cannot erase a fractional scroll remainder.

Every native callback checks the copied frame's current original owner.
New motion/button/scroll input refuses samples before a new mapping,
out-of-order samples and callbacks at least 250 ms old. Release-only
cancellation still cleans up the original contact's confirmed holds;
Rust's existing source, view, capability and submission-deadline checks
apply independently.
A new decoded frame with unchanged geometry does not interrupt a drag.
Leaving the picture releases only confirmed held buttons at the last valid
coordinate. Focus loss, a finger taking over or a local viewport change ends
the current gesture. A cancelled held sequence stays suppressed until all
buttons are up, including a fresh button-free hover; a secondary click cannot
recreate a primary press that was held during cancellation.
When a source or presentation is retired, the translator
discards its state without sending an old release into the replacement;
the original Rust owner performs host-held-state cleanup. Hardware-key
admission also checks the current presentation at callback time.

The added `ExternalPointerTests` cover mapping edges, button chords, duplicate
callbacks, cancellation, refusal, native scroll units, stale samples and
presentation replacement through a recording sink. At implementation time,
the new Swift tests and UIKit integration have not yet been executed; their
results belong to the [iOS client workflow](../.github/workflows/ios-client.yml).
A physical iPad mouse/trackpad session against a host remains unqualified,
including native event-delivery cadence, wheel/trackpad feel and observed
host application effects.

### Touch

Without control, touches move only the view: drag pans a zoomed picture, pinch
zooms at the fingers, double tap toggles zoom.

| With control | Trackpad (default) | Direct touch |
| --- | --- | --- |
| One finger moves | the pointer, relatively, with acceleration | drags from where it touched |
| Tap (until the hold) | left click at the pointer | left click where touched |
| Two-finger tap | right click at the pointer | right click at the fingers |
| Touch and hold (0.5 s) | then drag: a left-button drag | right click |
| Two fingers move | scroll (natural direction, momentum) | scroll at the fingers |
| Pinch | zoom the view at the fingers | zoom the view at the fingers |

Slow trackpad motion follows the finger exactly as drawn (so zooming in gives
finer control); faster strokes travel up to 2.6× further on a smooth curve.
When zoomed, the view pans to keep the trackpad pointer in view, and a direct
drag held near an edge pans that way. The trackpad pointer starts at the
host's cursor when the host sends its cursor separately (else mid-view).
While a finger is down, and for a second after it last moved the pointer,
the host's cursor shape is drawn at the pointer this device sent, so it
moves with the finger rather than a network round trip later. Otherwise the
cursor is drawn where the host reports it, and the pointer follows the
host's cursor (a host-side move is kept by the next drag). Two fingers
moving together scroll; a pinch, even with one finger still, zooms.

The two-finger gesture now chooses precise logical scrolling when the host
has actually granted `native-input-pixel-scroll` v1. Finger travel stays in
UIKit logical points, with the user's scroll-speed setting; picture size,
Retina density and local zoom never multiply the distance. Hosts without that
grant use the existing separate line-step gesture producer. The mode is fixed
before the first delta and stays fixed through momentum: a refused precise
event is discarded, never retried or converted to lines. Both modes stop the
gesture on refusal. A display callback delayed more than 100 ms discards old
momentum instead of resuming it after the stall.

The additive C calls are `fr_session_supports_pixel_scroll` and
`fr_session_scroll_pixels`; the existing line-scroll call and structure layouts
are unchanged. Rust quantizes precise distances to signed 16.16 and retains at
most one sub-quantum fraction per axis. Fractions keep the oldest contributing
capture time and the earliest exclusive deadline, including time spent waiting
for the native grant lock. Mode changes, other input, expiry, source retirement
and view replacement discard this state. Enqueue validates the original
uninterrupted input context under the same queue lock; a suspend/resume with
identical numerical view generations cannot rebind the old action. The existing
host ticket and submission-time authority checks remain in force.

This slice tracks `fr-p3-ios-app-rh8.1`. Portable Rust regressions exercise the
real quantizer and event queue; Apple session/C ABI and Swift regressions cover
negotiation, legacy lines, scale independence, momentum, refusal and replacement.
Simulator execution and real-device scroll feel require the Apple validation
lane; this source change does not establish native touch or host-injection
qualification.

The shared mobile core advertises this precise producer only on iOS. Portable
tests exercise the production profile helpers, actual wire intersections and
upload/download combinations. The macOS host tests additionally compare the iOS
profile against the real host offer; those native tests remain unexecuted here.
The production macOS AppKit viewer uses
its separate `fr-native` scroll producer and negotiation; the Windows producer
continues to request line scrolling only.

## Lifecycle

- The session is visible only while its view is on screen in the active app.
  Losing that (control centre, app switcher, a covering sheet) ends control
  at once, which ends the session (frd's rule for a native producer): the
  app shows "Control ended" (`FR_END_CONTROL_STOPPED`, also used when frd
  refused input or the host's picture changed size), never "the host ended
  the session". A control request still pending when the view hid ends the
  same way: a grant never attaches after the view comes back. While in
  control, edge swipes need a second swipe (deferred system gestures), and a
  session on screen keeps the device awake. A view-only session survives a
  hide.
- Opening a desktop requires an active app. Opening Control Center or another foreground surface cancels a queued connection, including waits for directory lookup or earlier file cleanup. Return to the picker and select the machine again.
- Backgrounding, loss of connectivity and changes in active network interface
  types close the original session. The picker offers **Resume viewing** when
  online. Resume keeps the original destination and pin, waits for successful
  original cleanup and opens a fresh authenticated observation. Control-capable
  sessions require a new Control tap even with **Ask for control on connect**
  enabled. The original receive-folder choice and clipboard permission expire.
- The picker collects the closed service in the background. After a failed
  close, choose the machine explicitly to start fresh admission. A picker
  connection waits for the original service to finish and for any file receiver
  to confirm cleanup, including after dismissing the resume offer.
- The ended-session card's **Retry viewing** action uses the same destination
  and opens observation first. Automatic control and clipboard preferences
  apply to a new picker connection. Request control explicitly after a retry.
- Rotation and safe-area changes keep the zoom and the centred picture point.

## Building and testing

```sh
# Rust core: macOS host tests run the same decode, session and ABI code.
cargo test -p fr-mobile-ffi --features macos-session
cargo clippy -p fr-mobile-ffi --features session --target aarch64-apple-ios-sim --lib -- -D warnings
cargo clippy -p fr-mobile-ffi --features session --target aarch64-apple-ios --lib -- -D warnings

# App (the project's "Build Rust core" phase runs mobile/ios/scripts/build-rust.sh).
cd mobile/ios/FrankenRemote
xcodebuild -project FrankenRemote.xcodeproj -scheme FrankenRemote \
  -destination 'platform=iOS Simulator,name=iPhone 17 Pro' test
xcodebuild -project FrankenRemote.xcodeproj -scheme FrankenRemote \
  -destination 'generic/platform=iOS' CODE_SIGNING_ALLOWED=NO build
```

Requirements: Xcode with the iOS SDK, the workspace's Rust toolchain with the
`aarch64-apple-ios` and `aarch64-apple-ios-sim` targets.
Device installs need the user's own signing team.

The unit tests (`cargo test`, `xcodebuild test`) cover the decoder, the ABI,
name and pin rules, the touch state machines, picture mapping and keyboard
mapping. They do not show that the app works against a host: that needs a
live session.

Captured typing adds production-policy regressions for whole-stroke modifier
ownership, bounded callback custody, unchanged busy retries and consumed
indices; the source-queue cases cover every view generation, same-view
suspend/resume, unchanged deadlines and key input without Unicode negotiation.
Swift tests cover original capture reuse, callback bounds, refusal and session
replacement, plus the negotiated whole-text paste choice. The source/ABI and
Swift suites require their normal workspace and Apple builds; standalone Rust
policy execution does not qualify a live iOS keyboard or host insertion.

Debug builds accept launch arguments for simulator runs without UI
automation: `-FRConnect <machine>.<tailnet>.ts.net [-FRPort N] [-FRControl]
[-FRStatsLog]`. Launch with `xcrun simctl launch --console-pty` so the
once-a-second `fr-stats` lines are not held in a pipe buffer.

### Live check status (2026-11-09)

The simulator and a view-only `frd run` on the same Mac cannot form a
session, for two independent reasons:

- MagicDNS on this tailnet answers A records only (no AAAA for any machine),
  and a macOS frd host with `net.inet.ip.forwarding=1` serves only its
  tailnet IPv6 address (it cannot keep outside IPv4 packets away from the
  port). The named dialer therefore reaches nothing: the session ended
  `Connection(Tailnet(HandshakeTimeout))` after three attempts and frd saw no
  packet. A phone on the same tailnet would hit the same wall with such a
  host; Linux hosts serve IPv4.
- The simulator shares the Mac's network stack, so even over IPv6 the
  connection would come from the host's own tailnet address, which frd
  refuses (`ConnectionAddresses`: local and peer may not be equal).

A live check needs the app on a second machine, or a host that serves IPv4.

### Live session (2026-11-10)

The simulator on mac-studio against a Linux host that serves IPv4
(`thinkstation2`: frd at a678fc10, private Xvfb 1920x1080 with moving
content, NVENC HEVC, the host's default 30 fps limit and 8 Mbit/s),
view-only, launched with `-FRConnect thinkstation2.<tailnet>.ts.net
-FRStatsLog`:

- first view 2.27 s after launch, including name resolution, QUIC/TLS and
  the first IDR;
- 26-28 fps sustained against the host's 30 fps limit, every picture drawn
  (`drawn_frame` within two of `presented`) over 30 s;
- decode 2.1-3.3 ms per picture (VideoToolbox, simulator);
- text sharp at 0.63x fit down to 11 px; 9 px still legible.

The first run found a bug: the app stayed on "Opening the screen…" over a
moving picture. A picture counted as seen only if the Metal pass had drawn
it by the time frd's callback received it, which never happens; it now stays
pending until the app reports it drawn.
The host directory (above) now gives the app every listed machine's
addresses, so a machine reached through a listing is no longer limited by
MagicDNS; a machine saved by name alone still is. The directory itself was
fetched live through `fr_directory_fetch` (19 machines from mac-studio's
`frd run --directory`, run from a second Mac), but not yet from the app's
own screen.

## Explicit host-audio playback

Settings → Remote audio → **Play host audio** enables playback for the next
ordinary connection. The default is off, and host setup-code verification
never requests audio. The host must independently enable playback and approve
the same observation; audio does not enable control or microphone forwarding.
The session shows the original output's status, mute, volume and **Off**.
Off permanently stops sound for that connection while viewing continues.

The app uses the existing native AudioDown transport, bounded jitter buffer,
Opus packet-loss concealment, drift correction and output worker. iOS output
uses AVAudioSession and Audio Queue. Readiness requires an advancing native
sample clock. The actual route rate, I/O duration and output latency determine
scheduling; preferred settings are requests, not device evidence. Mono/stereo
10/20 ms frames retain the existing three buffers and 40 ms queue budget.
Routes that cannot fit within that budget are refused; Bluetooth and AirPlay
routes are not qualified by this implementation.

Route changes, interruptions and media-service resets retire the original
output. Hiding after the first audio attempt, backgrounding, closing and Off
also set a permanent session fence without waiting for the session executor.
Initial display selection preserves the explicit playback choice before any
audio attempt starts. Reconnect and display
replacement retain original queue/decoder/thread cleanup before opening a
successor. The app keeps the original registry handle while native audio
completion remains unconfirmed, even when there are no file resources.

`mobile/ios/scripts/build-opus.sh` provisions Opus 1.6.1 from its pinned,
SHA-256-checked Xiph source into a target-specific cached static archive.
Set `FR_IOS_OPUS_SOURCE` to an offline copy of that exact archive if needed.
The build uses iOS 17 SDK targets and disables neural codec enhancements;
the ordinary Opus decoder and packet-loss concealment remain available.
Neither Cargo build scripts nor the running app download a codec. The app
bundles upstream attribution. Unlike desktop's isolated decoder process,
iOS decoding is native code on the bounded worker and is not a process sandbox.

Source evidence includes eight portable native route/latency/budget tests,
exact-source playback/volume/cleanup tests, and five input-profile tests covering
all 16 combinations of playback, clipboard, file directions and precise scrolling.
C ABI layout checks and pinned formatting also passed. The new Swift playback tests cover opt-in,
setup exclusion, truthful current-generation state, stop/cleanup and volume
bounds. Apple SDK/app compilation, XCTest execution and real device playback,
interruption, background and route qualification remain separate gates.

## Not done yet

- Control from the app in a live session (touch to pointer, keys) and a
  60 fps host; the live session above is view-only, in the simulator.
- Reaching an IPv6-only host by name alone when MagicDNS provides only IPv4.
  Use its setup code, machine link or explicit listening address.
- Device qualification of negotiated precise scrolling, a full native
  text-composition interface, and live device qualification of the
  committed-Unicode callback path. The callback and
  negotiation regressions establish source policy, not native OS insertion.
- Physical-device qualification of the external mouse/trackpad and audio paths
  above. Approved display selection, cleanup-confirmed
  switching and native text clipboard integration are implemented above;
  Apple-build and native device clipboard qualification remain outstanding.
- Release signing, App Store entitlements and a device-tested build.
