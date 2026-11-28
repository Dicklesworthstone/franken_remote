# Native file sending

The shipped native workflow supports explicit uploads and downloads. Uploads use
`fr connect --control --send PATH`, `--file-drop` or `--file-commands` with `frd run --files DIR`; downloads use
`frd run --once --send PATH` with `fr connect --control --receive DIR`.
See [NATIVE_FILE_DOWNLOAD.md](NATIVE_FILE_DOWNLOAD.md) for the download workflow.
The sections below describe the original upload API and its later integrations.

`fr_files::sender::Sender` exclusively borrows or consumes the original completed
`FilesChannel`; its parent continues to own and drive the existing QUIC
connection. `begin` accepts a locally selected `std::fs::File` and a portable
basename, never a peer-supplied source path. Hashing, metadata checks, seeks and
reads happen on a dedicated disk thread using one outstanding command/result.
No file-sized buffer or new async runtime is created.

Native upload and download senders also retain the original control authority
and local file permission in every source worker. Those checks run during
hashing, before and after bounded payload reads, and while a worker waits for
its next command. A stalled session loop therefore cannot leave a selected
source reading until the much longer transfer deadline after control or file
permission has ended. The worker stops independently; the original sender
still owns its result and must confirm thread cleanup.

The controller has separate one-use upload and download authority projections.
Each follows the same accepted grant, authenticated clock and lifecycle, but
revoking one direction leaves the other direction and clipboard alone. Later
explicit selections on the same lane inherit its original authority; they cannot
renew it. Folder jobs additionally retain their own stop flag. These checks
do not interrupt a blocked kernel read, restore an expired grant, or retry an
uncertain publication. Low-level caller-supervised sender constructors remain
available for non-native integrations; native session paths use the authorized
constructors before starting any disk work.

The added regression sources cover independent duplex handoffs, original-owner
expiry and revocation, bounded real descriptor reads, unattended worker exit,
and revocation inside an otherwise permissive caller callback. They use virtual
clock and explicit controller fixtures plus real file workers and UDP/TLS where
applicable. Execution of these new tests is blocked by loss of the build
environment; source review and earlier baseline results do not qualify this
change. Native desktop and live-tailnet qualification remain separate.

The source is hashed with the pinned upstream ATP streaming machinery and offered
once. The sender validates the host's exact size, requested graph root and
full-object profile before reading transfer chunks. It applies both its local
rate cap and the host's byte-rate/chunk limits, charges per-record overhead, and
retains one prepared record under backpressure with its original deadline.
Uploads and downloads may admit up to eight records and 128 KiB of serialized
file records in one flight, subject to the connection's actual available bulk
credit and existing recovery reserve. A later source chunk can therefore join
the existing native bulk flight without waiting for the previous chunk's ACK.
The source still has only one outstanding disk command/result; service admits
at most one record per turn, and the original one-chunk rate bucket is unchanged.

Every admitted offer, data chunk and completion record retains its original
absolute deadline. Neither a later admission, partial acknowledgement, pause
toggle nor starting another selected file releases its accounting. The checked
count of retained application records on the original lane retires only fully
acknowledged prefix records, so their slots can be refilled while later records
remain in flight.
This reconciliation precedes local record-expiry checks: delayed owner service
cannot expire an already acknowledged record. Every unacknowledged record keeps
its original deadline and serialized-byte charge. A full flight starts no
further source read, and transport backpressure retains the same single prepared
packet. This does not add resume, retry or a new ATP profile.

Completing an attachment requires staging its last setup record, not waiting
for its acknowledgement. Transport captures that original setup prefix once
when it promotes the authenticated route. Its full bytes, record count and
original delivery deadlines remain charged in transport, but it consumes no
file payload permits. This lets host download senders start with an empty
application flight even while their original `Attached` record remains in
native custody. Its acknowledgement never releases a later file permit.

If a retained reliable file record expires between settled native I/O operations,
the transport resets only its original completed file pair. It releases that
pair's unsent/retransmission work and retained storage, preserves its spent
identities, and leaves desktop input, video and the opposite file direction
running. The peer receives the same typed send-expiry cause. Expiry while a
native operation owns uncertain protected output remains connection-terminal;
the file owner cannot claim that stream reset withdrew those packets.

Source results distinguish `interrupted_send_expired` from a receive timeout or
generic cancellation. A receiving endpoint reports `send_expired` when its own
reply or its peer's send expired. Neither code means that publication was rolled
back: earlier publication receipts remain, and a sent completion request without
proof remains `publication_unknown`. No selection is automatically replayed.

The same selected descriptor is used throughout; source metadata and a second
streaming hash are checked before emitting ObjectComplete. Completion is only
prepared after all previously admitted content has positively drained, and still
requires the recipient's verified publication proof. Files whose reported size
disagrees with readable bytes refuse, rather than silently truncate.

Call `service` before and after each ordinary connection I/O turn. The parent
supplies its real session authorization callback and independently services
control renewal and media. Results distinguish host-reported durable publication,
host-reported publication with unknown durability, host refusal, interruption
before any publication request, and unknown publication after completion was
admitted. Neither bytes queued nor native acknowledgement is publication proof.
Success additionally requires a consistent ATP ReceiveReceipt for the exact
transfer and size. No failure or uncertain effect automatically resubmits a file.
After collecting a successful result and source cleanup, another file uses the
same channel and a strictly increasing ID; the host's cumulative quotas remain.

`cancel` retires only the file pair and requests source shutdown. Continue polling
cleanup/result, including after cancellation. Call it before abandoning an active
sender; Drop requests local shutdown only, not remote cleanup. A stuck kernel
read is not claimed killed. The caller must retain/supervise this owner through
teardown rather than spawning replacements behind an unfinished worker.

The native integration harness runs both real sender and receiver over UDP/TLS
with actual selected descriptors and real filesystem publication. It exercises
multiple 120,007-byte files, an empty file, replaced source paths, changed content,
hostile acceptance, contradictory proofs, missing proof after real publication,
no-overwrite conflicts, and queued record expiry without destroying control.
The flight regressions withhold both native drives while eight real source
chunks queue, verify that further producer turns and pause toggles cannot grow
the flight, then resume real UDP/TLS/ATP receipt and check durable exact bytes.
They also hold a verified source EOF behind undrained content and cancel a full
flight before completion. Prefix regressions acknowledge only part of a real
flight, refill it without another native drive, and service an already drained
flight after its former local record deadline. Pure ledger tests cover
independent byte/count bounds, impossible accounting increases, integer overflow
and immutable deadlines, including out-of-order deadlines.
These are correctness checks, not a measured WAN throughput claim.
These use explicit admission/controller fixtures, not live Tailscale or native
file-picker authority. Running host/viewer optional-channel setup is described below; user-facing
file and directory selection is integrated into the native commands. Resumption
and folder synchronization remain separate work.

## Running controller integration

`ControlledViewer::attach_files` now consumes one completed optional channel on
its original connection and decoder-backed control grant. It checks the selected
file capabilities and display/generation tuple, uses the already agreed nonzero
file-scope handle, and requires a separate local `Permission`. It does not open
or read a source. `send_file` accepts an explicitly selected descriptor and a
portable basename; ordinary `drive` turns service the sender after input and
renewal. File records are reserved for this owner, never a media/UI callback.

The owner exposes stage, queued-byte progress, actual host receipts and errors.
`cancel_files` retires the completed file pair without stopping desktop input.
`reap_files` uses an independent cleanup context and absolute deadline, joins only
an already-finished original source, and preserves the outcome. A blocked kernel
read is not declared cleaned; a dropped/expired cleanup future retains the owner.
Receipts remain collectable after controller closure, including unknown effects
and already-published files. No retry or new controller is created.

Revoking an established upload's separate local `Permission` during a native I/O
wait now fences the original source and requests retirement of only its completed
file pair. The request runs inside the existing authorization callback, before any
later application staging; it cannot renew consent, attachment identity or a
deadline. If that exact native operation entered without application payload or
uncertain protected output, it may finish under the same parent authority and
original deadlines. The next connection check retires the pair before another
application record, and the ordinary file-service turn finishes the same slot's
cancellation so its original cleanup and receipts remain collectable. The
independent download and desktop can continue. Retained native payload or
uncertain protected output still closes the parent; cancellation does not claim
to retract bytes already in flight. An unfinished attachment retains its existing
parent fence. Direct file/directory/batch requests after revocation still refuse
with `Cancelled` before a source can start.

The new regressions exercise a genuinely pending native receive during a partial
upload, subsequent sibling download publication and input, the conservative
post-staging refusal, and repeated cancellation after an actual publication.
They use the real TLS/UDP and ATP owners with explicit desktop/input fixtures;
they are not native desktop or live-tailnet qualification. Their execution remains
unverified in this change's resource-constrained workspace.

The running-viewer tests use both ordinary controller loops and real TLS/UDP,
ATP hashing and filesystem publication. They cover successive 120,007-byte and
empty files, input and renewal beyond the initial lease, partial cancellation,
local file-permission denial, and abandoning an unpolled drive. Their initial
consent, source-visibility evidence and counted input sink are explicit fixtures,
not native desktop or live-Tailscale qualification. Resumption and folder
synchronization remain separate work.

## Automatic viewer attachment

After local file-scope agreement, call `ControlledViewer::expect_files` with the
nonzero handle, independent local permission, sender policy and a bounded setup
timeout. `ControlledHost::offer_files` supplies the matching host offer. Both
normal controller loops now perform the role-specific binding/ticket exchange
and promote the same completed channel. Neither a manual attachment pump nor a
second connection is required. The viewer checks the full selected display and
generation tuple; an offered alternate display cannot replace its local scope.

The original setup deadline starts at `expect_files`, including idle time before
the first poll, and bounds actual UDP service and presentation-callback waits.
No file source starts before completion. `send_file` returns `Busy` while setup
is pending, without reading the supplied descriptor. Pending clipboard and file
handshakes are serialized on the common control route; established lanes remain
independent. Duplicate expectations cannot spend another channel slot.

The host promotes a fully staged final Files attachment before generic control
receive. A viewer that has already consumed Attached may send its first file
record before the host next runs its attachment owner. Those unread native bytes
then enter the negotiated Files parser, retaining the existing record limits and
deadline checks. The disk receiver still starts in the ordinary file-service turn
after input and control renewal. This transport preflight does not grant file
permission or start disk work; incomplete attachment framing and other roles
retain their existing checks.

Cancellation before the authenticated final acknowledgement fences the parent:
there is no completed file lane to retire independently yet. Permission loss,
malformed/foreign bindings and the original setup expiry retain their normal
failure paths. A failed sender construction after attachment also fences instead
of discarding an unacknowledged peer handshake. No setup failure fabricates a
publication or source-cleanup receipt.

A viewer can finish its attachment and cancel files before the host next runs
its attachment owner. The host recognizes that peer cancellation only on the
original Files attachment, after validating the exact Attach and staging its
final Attached reply, or after its own completed attachment. It retires the
matching file streams before generic receive processing can treat their reset
as an unfinished handshake failure. The host consumes the one-use file slot,
records cancellation and starts no disk receiver; desktop control continues.
Any first file bytes already sent by that viewer are discarded under the same
bounded native receive-credit accounting, without parsing or publication. The
consumed ticket, binding and stream IDs remain unavailable for reuse. This uses
the existing file-retirement code and introduces no new wire format or authority.

Nine additional UDP/TLS controller tests cover automatic establishment and real
120,007-byte publication with input, local refusals before admission, capability
denial, original-deadline expiry (both idle and serviced), unfinished cancellation,
permission revocation, unpolled abandonment and another display's offer. Together
with the four running-sender cases these are 13 integration tests, not a complete
native picker, live-tailnet, resumption or folder-sync qualification.

## Closing native desktops with file work

The streaming viewer and `NativeObserver` retain access to the original file
receipt after control ends. Their `reap_files` fences the original session at
call time, before the returned future is polled, and waits only for the original
source under an independent, absolute closing budget. A failed or abandoned wait
keeps both the source and its publication/unknown-effect result available.

`Desktop::reap` now includes file-source cleanup and retains the file receipt in
its `Cleanup` report. The reconnect application refuses to release an attempt
with a file-cleanup error; it cannot start another desktop while silently leaving
a blocked file reader behind. A successful cleanup means no outstanding source
or that the original thread was joined, not that a file was published. The
separate receipt remains authoritative for that external effect.

A real supervised-presentation/ATP source test promotes an existing controller
into streaming, expires its first cleanup budget, then joins the same source and
collects its original interruption receipt without replay. A separate native
reconnect-policy test proves that file cleanup errors block another attempt and
retain an unknown-publication receipt. These do not qualify hardware codecs or
physical presentation.

## Drop-directory scope without prearranged handles

`ControlledHost::offer_file_drop(request, configuration)` and
`ControlledViewer::expect_file_drop(permission, policy, timeout)` use the optional
`file-channel-scope` v1 capability. Unlike the explicit-handle APIs, neither takes
a separately agreed file handle. The host maps its fresh Files attachment to the
already opened, locally approved `DropDirectory`; both endpoints derive its
handle from the authenticated completed channel binding. The viewer never sends
a host path, chooses another root, or uses a numeric label as authority.

The original full-view check, one-use ticket exchange, controlling lease, local
permission, setup deadlines and single-use lane remain unchanged. The viewer
reads the binding only after the exact attachment completes. No source opens
until the caller explicitly supplies its selected descriptor to `send_file`.
Multiple selected files then reuse this lane with increasing transfer IDs.
Established file cancellation remains independent of desktop control. Older
peers retain the explicit-handle APIs; new methods refuse absent/wrong-version
capability selection before allocating a lane or spending the one-shot slot.

Five real UDP/TLS/controller/ATP/filesystem tests exercise scope agreement and
120,007-byte plus empty-file publication with input, refusal without capability
selection or local permission, the immutable pre-poll deadline, and another
selected display's authenticated offer. Native input effects and presentation
are explicit fixtures, not hardware or live-tailnet qualification. This removes
the pre-agreed numeric-scope prerequisite for the drop APIs. Native command-line
uploads and downloads use these same scope and authority boundaries. Repeated
native copy drops use the same upload lane as described below; a general picker,
resume and folder sync remain separate work.

## Explicit portable directories

`fr_files::sender::Sender::begin_directory(connection, selected_directory_fd,
name)` sends a bounded directory tree using ATP profile 2, or profile 3 when
empty subdirectories need explicit structural entries. The selection is an
owned, locally approved directory descriptor, not a remote path. The source
worker scans children with no-follow, descriptor-relative operations, refuses
links and special files, retains selected
file/directory descriptors, and checks their identities before and throughout
streaming. Changed source content or membership is terminal; it is not silently
retried with a refreshed deadline. Empty roots, empty regular files, mixed trees
and trees containing only nested empty directories work. Directories contribute
structure and no content bytes; their original membership remains checked.

The receiver publishes all verified entries with one no-overwrite root rename.
A conflict preserves the existing destination and the local selection; a lost
proof after completion remains an unknown publication, never an automatic retry.
The same original attachment can carry a later legacy single-file transfer after
its actual directory receipt and source cleanup are collected. Profile 3 uses
ATP's existing metadata commitment to distinguish directory entries from empty
regular files. It admits only the structural kind, never source permissions,
ownership or other filesystem attributes, and requires explicit matching
acceptance; older peers refuse instead of receiving an incomplete tree. See the
profile bounds in `PROTOCOL_FILES.md`. This does not implement synchronization jobs,
metadata preservation, remote directory browsing, or ATP resumption.

The running `ControlledViewer::send_directory` API uses that same original
file attachment while the viewer continues servicing keyboard/pointer input,
feedback, and input lease renewal. Its admission, cancellation, receipts and
source-reap requirements are the same as `send_file`; it does not negotiate a
second controller or authorize a new drop root. The native interactive callback
can use this owner directly. Running-controller tests exercise tree publication,
permission refusal and cancellation with real files, ATP, TLS and UDP; local
consent and the OS input sink remain explicit fixtures.

## Command-line integration (`fr connect --send`, `frd run --files`)

The drop-directory scope above is now reachable from the shipped binaries.
`frd run --input-agent PATH --files DIR` validates and pins the operator's
directory at startup (`frd::native_files::Directory`) and offers the three file
capabilities only with control. `fr connect --control --send PATH...` classifies
each path by type before connecting and hands one attempt's duplicated
descriptors to the batch sender (`native_files::Selection`). The viewer installs
`expect_file_drop` at the start of its first controlled turn; the host calls
`offer_file_drop` only after the controller's first lease renewal, so the one-use
offer never reaches a viewer that is not expecting it. Clipboard and files use
independent lanes on the same controlling session. The host's disk worker is reaped
with the controlled share. The CLI completion reports content-free per-index
outcomes. After the one control request is spent, a transient connection failure
may recover viewing under the remaining `--attempts` budget. That later attempt
skips file setup and retains the original sender results; it never resends the
selection. Evidence: `crates/frd/tests/native_host_linux_serial/real_files.rs`
(namespace e2e with real files, including a SIGSTOP mid-transfer and two planted
negatives) and the unit tests in `crates/frd/src/native_files/tests.rs`. Not a
live-tailnet, picker, drag-and-drop or resumption qualification. Explicit
directory selection uses the profile-2/profile-3 path above; downloads use the same ATP
machinery in the direction described in NATIVE_FILE_DOWNLOAD.md. The client may
combine `--send` and `--receive`, and a one-shot host may combine `--files` and
`--send`, when both peers select `file-duplex` v1. Two fixed role-specific owners
keep cancellation, byte budgets, receipts and cleanup independent; ordinary input
and lease renewal still run first. A legacy peer selects only its existing
explicit direction. Neither selection is replayed after reconnect.

## Additional selections during a native desktop session

Start the Linux X11 viewer with `--control --file-drop` and a host configured
with `--input-agent PATH --files DIR` to choose files after connecting. The
upload panel waits for the original control grant and the host's one-use file
attachment before enabling **Choose files...** or accepting a Copy drop. No
source is selected, opened or read by this empty-source configuration; it sends
no empty ATP batch. Copy local
files or directories from an X11 file manager onto the viewer window when the
panel is ready, or use **Choose files...** to select files in the local desktop
portal. Alternatively, use `--control --send PATH...`; additional selections
become available after the initial batch publishes and source cleanup finishes.
Keep the upload progress panel open and wait
for each batch to finish before selecting another. Each selection accepts at most
eight paths; the desktop retains at most eight later native batches. The host's
original cumulative byte and transfer-attempt limits still apply.

The connected file chooser shares the drop target's single pending slot and
original selection worker. Another click or drop cannot replace an open dialog.
Release held keys/buttons and finish local text composition first: the original
producer refuses the chooser before opening when it cannot suspend cleanly,
and continues to own those original input releases.
The portal is parented to this viewer; input is suspended before it opens and
can resume only after the original dialog has positively closed and the same
viewer has fresh focus with no held input. Cancelling the chooser selects no
files and leaves the otherwise live desktop connected. The panel reports the
cancelled or unavailable choice separately from transfer receipts. A dialog
whose cleanup cannot be confirmed disables further native selections for that
connection and fences its unfinished input suspension; it does not authorize a
successor dialog. Input return is also bounded, and ordinary focus loss remains
terminal outside this explicit local interaction. No new control grant, source
or file attachment is created for a successful return.

The chooser has a bounded local interaction lifetime. After its original
Response, the selected paths retain the same two-second age limit through
focus restoration, descriptor selection and intake admission. Linux's
suspend-aware clock prevents a sleeping or delayed owner from refreshing that
selection. An expired choice is refused; no file is automatically replayed.
The chooser requires the local FileChooser portal. It is unavailable for a
standing folder-upload job, which owns its original source exclusively; use
that job's selected folder or start an ordinary explicit upload connection.

`NativeObserver::configure_file_send_with_intake` and
`Desktop::configure_file_send_with_intake` retain a bounded `SendIntake` for the
original authenticated upload. `Desktop::enable_file_drops()` uses only that
Desktop's own intake, viewer window and upload panel. Successful batches collect
their original report before another selection starts. Later selections reuse
the same sender, completed attachment, transfer-ID sequence and control lease;
they do not negotiate another file lane or renew authority. Each submitted
selection has a fresh status/cancellation handle and an absolute submission-time
deadline. Earlier receipts remain available after later failures.

Concurrent selection and owner service retain that submission-time deadline.
The intake samples its clock again after acquiring the state mutex, so a newer
owner sample during lock contention is not mistaken for clock rollback. The
fresh sample checks the unchanged deadline: waiting for the mutex cannot extend
the selection's lifetime, occupy its pending slot after expiry, or replace an
earlier selection's control and receipts. Actual clock regression still refuses
the request.

If a stale view suspends source admission after a selection was accepted, its
Cancel request and original submission deadline still run on ordinary owner
turns. Either retires the queued selection and releases its descriptors without
starting a disk source or closing the desktop. An expired selection reports
`Expired`; becoming ready later never replays it.

For `--file-drop` without an initial source, `NativeObserver::configure_file_drop`
and `Desktop::configure_file_drop` use the same owner, attachment and fixed
sender policy. The initial panel has Cancel and, once the original lane is ready,
Choose files, with no transfer percentage
or fabricated publication. Its control handle becomes terminal when the first
explicit selection takes ownership; it cannot pause, cancel or replay a later
batch. Each accepted batch gets its own Pause / Resume / Cancel controls. The
initial `--send` keyboard shortcuts remain exclusive to a real initial selection.
Missing host capability reports `host_files_unavailable`; unavailable native
drop controls report `file_drop_unavailable` and stop the empty file lane after
its agreed attachment settles. Closing without a selection reports zero files
requested or sent and `no_files_selected`. Clipboard, audio and an explicitly
selected download may coexist under their independently negotiated profiles.

The X11 bridge accepts copy-only XDND version 3–5 `text/uri-list` drops: at most
32 KiB and eight absolute local paths, with empty authority or `localhost`.
Remote URLs, move actions, malformed escapes, duplicate paths, oversized and
incremental properties are refused. The local X server remains trusted. A
checked server timestamp and an unchanged two-second local intent deadline
bound selection delivery and preparation. Delayed replies never refresh the
original gesture. One owned worker performs metadata/open operations off the
window and session threads, then rechecks the original session and intake before
submission. Selected file bytes are still read only by the existing authorized
sender. Symlink, portable-name and special-file checks remain in `Selection`.

Each subsequent upload gets a fresh native progress window on the original panel
thread. The old window is destroyed before its immutable control is replaced;
queued clicks and the original `--send` keyboard shortcuts cannot address the
new selection. Use the new panel's Pause / Resume / Cancel buttons. Hiding or
losing progress disables further native selections while an already accepted transfer keeps
its own outcome. Completion summaries retain all requested indexes, including
accepted drops that expire or retire before preparation, without names or paths.

Closing the desktop fences the original session first, discards pending paths,
and retains the preparation worker until it finishes and joins. No selected path,
control, pending drop or old native window crosses a reconnect. A failed batch
closes the intake; this adds no automatic retry, cross-connection resumption,
remote browsing or folder synchronization.

Deferred-upload regressions cover empty-lane setup, cancellation before a first
selection, attachment failure, immutable setup controls, two explicit selections
on the original UDP/TLS/ATP owners, and normal input while no source is selected.
CLI and native panel checks cover explicit opt-in, read-only refusal, duplex
offers and the initial panel's handoff without an invented completed batch.
These are regression targets; live-tailnet and physical X11 drag-and-drop
qualification remain separate evidence.

Chooser regressions exercise the production portal framing against a private
D-Bus broker, original parent and response age, decline without a fabricated
batch, and shared drop/chooser admission. The native panel regression drives the
actual C hit testing and Rust event loop. The executed checks are 39 portal/inbox
Rust tests, 6 input-pause gate tests, 39 native C input cases and one native C
panel ABI driver; see [their precise scope](NATIVE_FILE_PROGRESS.md#scope-and-validation).
The full Rust event-loop and authenticated transfer integration tests were
blocked by the pinned dependency build. A fixture portal is not evidence of a
real desktop portal, window manager or authenticated end-to-end file transfer.

The production URI/inbox module has passing pinned-compiler tests, and the
production C bridge passes `-std=c11 -Wall -Wextra -Werror -fsyntax-only`.
Committed core regressions exercise two selections through the original
UDP/TLS/ATP owners, preserved receipts, monotonically increasing IDs and expired
submission. Native panel and CLI regressions cover replacement lifecycle and
combined result reporting. Those runtime-dependent Rust targets and an actual
file-manager/X11 drop have not yet been executed in this change's workspace;
the parser and C checks do not qualify the complete desktop workflow.

## macOS native selections on the original client upload

The Mac desktop opts in with `--control --file-drop`. Its **Choose files…** and
**Send copied files** buttons and picture drop target share the same bounded
selection worker and original `NativeObserver` upload intake described above.
Mac native selection requires explicit `--file-drop` consent; it combines with
initial `--send`, independent `--receive` and `--file-commands` without negotiating
another file lane. A standing folder-upload job owns its existing source and
does not offer these ordinary selection controls.

After control and the upload attachment are ready, click **Choose files…** to
select up to eight local files or folders from the native dialog. The dialog is
parented to this exact viewer. The desktop keeps presenting and servicing its
connection while local physical input stays with the dialog. Release held keys
and buttons and finish or cancel local text composition before opening it.
The click reserves the same slot as a drop; a second gesture cannot replace an
open chooser or its selected result.

The existing original input source pauses before AppKit opens the dialog.
Native completion belongs to that specific panel, window, source and
uninterrupted view. Completion exports bounded local URL metadata; the callback
opens no selected transfer source. The panel must positively close, then the original viewer must regain focus with
current geometry and no held input, before that same source resumes and the
existing worker may prepare the selection. Events captured before this return
remain local. A late callback cannot acquire a new view, grant or connection.

The opening click has two seconds to reach native dialog creation. The dialog
keeps one original two-minute budget. An accepted selection then has two seconds
covering native closure, focus return, descriptor preparation and final intake
admission. These bounds use a native clock that includes sleep; neither lock
waits nor polling grant a fresh lifetime. Return to the original viewer is
separately bounded to five seconds. A cancelled dialog selects no file and
leaves otherwise live control and receiving intact. **Choice cancelled** or
**Selection refused** appears on the selection button; another explicit click
may start a fresh choice after cleanup. An unconfirmed native close or failed
return stops the original attempt and blocks a replacement around that owner.

For copied files, copy local files in Finder and click **Send copied files** once
the upload is ready. Reading file-URL metadata happens only on that fresh local
click or the actual drop. Turning off text clipboard synchronization does not
disable separately requested file-selection gestures. The callback does not
open or resolve a source and never creates or fulfills a file promise. AppKit
registers only `NSPasteboardTypeFileURL`; promise types and nonlocal URLs are
refused. The original click/release age includes native pasteboard work and the
worker's descriptor preparation.

At most eight paths and 32 KiB of URL metadata enter one pending slot; at most
eight native selection results survive for completion. Each admitted result
retains its actual sender control and receipts. The toolbar shows preparation,
progress or refusal without paths or contents. Its upload **Cancel** action
retires native/command upload intake and cancels admitted uploads without
changing the independent download destination. This differs from cancelling
only the open file dialog. Initial sources, native selections and commands keep
their independent outcomes in completion.

An ordinary focus change pauses input and makes new file admission unavailable.
A pending drop cannot wait through that loss for another eligible moment.
The owned chooser keeps its reservation while input is paused; hiding, display
replacement, original source loss and session shutdown invalidate it. Selection
is never replayed on reconnect, and the original preparation worker must exit
before another attempt may begin.

Regression sources cover the real shared admission slot, immutable input-context
guard, dialog/click/accepted-result deadlines, positive cleanup/return ordering,
late callbacks and toolbar sizing. The new tests and Apple SDK build have not
run in the unavailable build environment. Native AppKit behavior and an actual
chooser-to-ATP transfer, cancellation and reconnect remain unqualified; these
source changes do not establish a native session result.

See [the Mac client workflow](docs/native-client-cli.md#native-macos-file-selections)
for the existing connection and receiving commands.

## Local commands on the original client upload

The Linux client can accept later explicit selections without an X11 file-manager
drop. Enable this separately on the original connection; it is off by default:

```sh
fr connect NODE_ID --control --file-commands --experimental-native --display only
fr robot session status NODE_ID --json
fr send NODE_ID --connection-id ID --status --json
fr send NODE_ID --connection-id ID --lease HANDLE --send /absolute/file --send /absolute/tree --json
fr send NODE_ID --connection-id ID --lease HANDLE --status --request N --json
fr send NODE_ID --connection-id ID --lease HANDLE --cancel N --json
fr send NODE_ID --connection-id ID --lease HANDLE --pause N --json
fr send NODE_ID --connection-id ID --lease HANDLE --resume N --json
```

The host still needs its explicit `--files DIR`, approval and control grant.
`--file-commands` may start with no source or accompany `--send` / `--file-drop`.
The foreground status supplies `connection_id`; file status supplies a separate
random `lease`. Both are public comparison handles. Every command verifies the
same effective kernel user and the exact node/foreground connection, then the
upload endpoint's original lease. A lost reply never discovers another owner
or automatically repeats a send. Host-send endpoints use a different namespace.

One existing selector worker validates up to eight absolute paths per command;
the caller cannot change the long-lived viewer's working directory, bypass
symlink/special-file refusal or renew the original transfer deadlines. After
the separately bounded foreground lookup, the file request has one two-second
deadline including selection. Readiness and the single pending slot belong to
the original `SendIntake`: an unfinished or paused transfer, cancelled intake,
expired authority or spent cumulative quota still refuses the next selection.

Each admitted command has its own retained request number, receipts and exact
control handle. Use `fr send --status --request N`, `--pause N`, `--resume N`
and `--cancel N` for these batches; the original upload panel and shortcuts keep
their original selection.
At most 64 command results remain until owner cleanup. Local admission and queued
bytes do not prove publication; the report separates published/refused items,
unknown publication, unknown durability and source cleanup. Cancellation cannot
erase effects or cancel a successor by naming an older request. Final connection
output includes admitted command outcomes without paths, names or contents.
`files_commands.requests` maps each original `request` to its zero-based
`first_index` and `selected` count in the `index` fields of `files_sent` /
`files_refused`, so mixed
initial, dropped and command selections retain exact attribution after cleanup.

Pause and resume change the pacing intent of that exact retained request.
They gate new source and record admission; already admitted bytes or preparation
may finish. Original batch/transfer/record expiry, current authority checks,
receipts and cleanup continue while paused. A pause command never makes the
intake ready for another selection or extends a lifetime. Resume cannot revive
a cancelled or terminal transfer, target another batch, or reopen an intake.

Status separates `pause_requested` (latest local intent) from `paused` (the
original sender's last observed admission gate). Either can be unknown when
unavailable; a fresh command can legitimately leave the two values different.
`pacing_changed_by_command` reports only whether this command changed the local
intent. False includes a duplicate request or a cancelled/terminal transfer;
true does not prove immediate pause, draining, rollback or remote publication.
After an ambiguous response inspect the same connection and file lease without
automatically repeating the command.

Local protocol v2 selects its version at identification and keeps it for every
fixed-size frame. New upload clients refuse an older owner at identification,
before sending a mutation; there is no automatic fallback. Current owners still
serve existing v1 send/status/cancel clients with the original reserved bytes
zero, so v1 pause observations remain unavailable. Mixed versions and unknown
opcodes refuse before dispatch; a lost, malformed or mismatched post-command
reply remains an unknown outcome.

Consent is spent at the first upload setup, even if control has not yet been
requested. A startup or viewing retry, display change or fresh F8 control does
not reopen this endpoint. A retry can preserve independent download consent
without advertising a spent command-only upload. The original Desktop fences
its session before stopping commands and retains the socket/selector owner
until both original workers have joined; a stuck selection prevents cleanup
from falsely authorizing another attempt.

The exact production IPC/parser/report sources compile together independently
of the transport runtime. Portable parsing, framing/credential and result
regressions run locally. The actual peer state machine also runs over Unix
socket pairs, covering both versions, exact pacing dispatch, retained status
samples and refusal before dispatch. Creating named Unix sockets is blocked
here by `EPERM`, so endpoint namespace and public-client integration tests
remain pending. Real `SendIntake` pacing/expiry/isolation, cancellation/result
retention and native retry/consent regressions are runtime-dependent targets.
These checks do not establish live-tailnet or native desktop qualification.
