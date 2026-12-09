# FrankenRemote

**A tailnet-native remote workstation in Rust: open a machine on your Tailscale network and use its existing desktop, with hardware-accelerated HEVC, no separate account or pairing ceremony, and a system that refuses to accumulate invisible latency.**

> **Status (updated 2026-11-19): early; it works between the maintainers' own machines but is not qualified for general use.** [Release v0.1.0](https://github.com/Dicklesworthstone/franken_remote/releases/tag/v0.1.0) and the one-line installers below install it. These have run live over a real tailnet, with Tailscale-issued certificates, WhoIs admission and tailnet-only ingress:
>
> - **Hosts:** Linux on X11 (software HEVC or NVENC); macOS (ScreenCaptureKit and VideoToolbox, installed as a per-user LaunchAgent, see [docs/macos-host.md](docs/macos-host.md)); Windows on one laptop (Desktop Duplication and Media Foundation HEVC, see [docs/windows-host-qualification.md](docs/windows-host-qualification.md)). A host serves one viewer at a time.
> - **Clients:** `fr` on Linux and on macOS (VideoToolbox, Metal and AppKit), and the Windows desktop app (GPU or CPU decode). On macOS and Linux, `fr app` adds a desktop app with a machine picker.
> - **Control:** keyboard, pointer and wheel under expiring input leases, plus bounded UTF-8 text clipboard (opt-in on Linux via `--clipboard`; enabled by default on macOS controlling hosts unless `--no-clipboard` is passed). File transfer and host audio have run live between Linux machines. Which pairs ran which features is in the table below.
>
> Not available yet: Wayland and Android clients, and observers beside a controller. An experimental view-only browser path for Linux hosts is now implemented with `frd run --browser-port`, including optional host playback selected with `--audio` and the browser's explicit connection checkbox; see [setup and validation limits](docs/browser-desktop.md). Native host compilation and live browser/tailnet qualification remain open. An iOS app is in development. The [Windows host installer](docs/windows-host-install.md) is implemented with portable transaction tests; native installation and live client acceptance remain unqualified. By default a host sends 30 fps at up to 8 Mbit/s. Since 2026-11-19 the bitrate follows the viewer's path on x265, VideoToolbox and Media Foundation: a queued path lowers it, and a clear one probes back up to that cap. Before, a 30 Mbit/s stream over a 12 Mbit/s hotel link reconnected every 20 to 40 seconds. This is measured in network namespaces only: controlled sessions that started on a link at 0.4x to 0.75x of the stream's rate held 15 of 15 ([PRESENTATION_FRESHNESS.md](PRESENTATION_FRESHNESS.md)). No live narrow-link run has qualified it yet. The opt-in `--adaptive-capture` reacts to local and send pressure, but it is not qualified. "What runs today" lists each command with its evidence level, and [IMPLEMENTATION_STATUS.md](IMPLEMENTATION_STATUS.md) records each slice. The design source of truth remains [`COMPREHENSIVE_PLAN_FOR_THE_DESIGN_OF_FRANKENREMOTE.md`](COMPREHENSIVE_PLAN_FOR_THE_DESIGN_OF_FRANKENREMOTE.md) (version 1.4). Every latency target, operating envelope and platform claim further below is a **proposed engineering objective from that plan, not a measured FrankenRemote result**.

The two binaries are:

- **`frd`** — FrankenRemoteDaemon, the host-side broker (it loads no X11, codec or audio library itself);
- **`fr`** — the FrankenRemote client and command-line interface.

Helper processes they launch (all built from `fr-native`): `fr-media-worker` (capture/encode, the sandboxed decoder/presenter, host audio capture), `fr-input-agent` (the per-lease XTest or Quartz executor with its indicator, and the separate `--clipboard` X11 or macOS pasteboard owner), `fr-opus-worker` (the client's restricted Opus decoder) and `fr-session-monitor` (read-only logind evidence for `frd run --logind-session`, and required [console/sleep evidence on macOS](docs/macos-host.md#console-session-lifecycle); graphical screen-lock qualification on macOS remains open). The separate `fr-observation-indicator` provides the [required macOS host Stop sharing surface](docs/observation-indicator.md), including view-only hosting; native visibility/input qualification remains pending.

## Install

**macOS and Linux.** This installs the client (`fr`) and the host programs (`frd` and its helpers) for the current user:

```bash
curl -fsSL "https://raw.githubusercontent.com/Dicklesworthstone/franken_remote/main/install.sh?$(date +%s)" | bash
```

Append `-s -- --host` to that command to also share this machine's desktop, which registers a per-user LaunchAgent on macOS or a systemd user service on Linux. Append `-s -- --client-only` to install only the viewer.

**iPhone and iPad.** With QR-capable builds of FrankenRemote Host and the iOS app, open the Mac host and choose **Start sharing** if needed. The Mac shows its setup code when ready. In the iOS app, tap **Scan setup code** to open the Mac in view-only mode. A command-line host also prints a machine link once its protected listener is ready. Copy it into **Add a machine** on iOS to use that listener’s actual port and Tailscale route. See the [Mac host guide](docs/macos-host.md#set-up-the-included-mac-app) for machine-link and manual setup.

**Windows.** This installs the FrankenRemote desktop app, which lists your tailnet's machines, and the `fr-windows` command. Run it in PowerShell:

```powershell
irm https://raw.githubusercontent.com/Dicklesworthstone/franken_remote/main/install.ps1 | iex
```

Both installers check for Tailscale and offer to install it.

They download the release archive for the machine and check it against the release's `SHA256SUMS`. When cosign 2.6.2 or later is installed, they also verify the archive's Sigstore bundle. A checksum or signature mismatch stops the install and leaves the existing install untouched. If no release archive fits the machine, they build from source with the pinned toolchain.

Beyond the programs themselves:

- `install.sh` installs bash, zsh and fish completions.
- Both install a `franken-remote` agent skill for Claude Code and Codex.

Running the installer again upgrades in place. `--uninstall` (or `-Uninstall` on Windows) removes the client installation. Windows hosting is an explicit separate choice: `-Host -FromSource` installs the host, and `-Host -Uninstall` stops and removes it while retaining the client. See [Windows host installation](docs/windows-host-install.md) for approval, start/stop, and qualification limits. All options are listed by `install.sh --help` and `install.ps1 -Help`. To pass options on Windows, use `& ([scriptblock]::Create((irm https://raw.githubusercontent.com/Dicklesworthstone/franken_remote/main/install.ps1))) -NoLaunch` or set the `FR_INSTALL_*` environment variables.

[Release v0.1.0](https://github.com/Dicklesworthstone/franken_remote/releases/tag/v0.1.0) has archives for:

- macOS on Apple silicon;
- Linux x86_64 on Ubuntu 24.04 and 26.04;
- 64-bit ARM Linux on Ubuntu 24.04;
- Windows x86_64 (the client).

On Ubuntu, a release install took under a minute, runtime packages included. On macOS it took a few seconds.

Other machines build from source. That needs about 12 GB free (10 GB on Windows), and the installers ask before installing anything system-wide:

- **Linux:** the distribution's build packages (apt, dnf, pacman or zypper).
- **macOS:** the Xcode command line tools.
- **Windows:** rustup and a MinGW-w64 GCC (WinLibs, through winget).

The first build took about 8 minutes for the Mac client, about 15 minutes for the Linux client and host, and 34 to 42 minutes for the Windows app.

What has been run:

- **v0.1.0:** the plain one-liners installed it in clean Ubuntu 24.04 and 26.04 containers with no Rust toolchain, and every program's libraries resolved. They also installed it on macOS (in a sandboxed home folder) and on Windows 11, where `fr-windows hosts` listed the tailnet's machines. A rerun and an uninstall were checked on each.
- **Linux:** source installs in clean Ubuntu 24.04 and 26.04 containers.
- **macOS:** a client-only source install, plus installs from local release archives. Wrong checksums, path traversal and symlinks were all refused.
- **Windows 11:** installs from a local release zip, covering the app, its Apps & features entry, Start menu shortcut, PATH, `fr-windows hosts` and uninstall. A native source build of the app also ran on a Windows 11 laptop.

Not run yet: `--host` on a live Linux or macOS desktop.

## What runs today

Evidence levels: *live* = run against this repository's binaries on a real tailnet host; *namespace e2e* = real processes, UDP/TLS/QUIC, admission and media in an isolated network namespace with fixture Tailscale LocalAPI, test CA and synthetic firewall; *Xvfb* = real X server in CI; *unit* = tests only.

| Command | What it does | Evidence |
|---|---|---|
| `fr connect NODE --control ...` with `macos-desktop`, to a Text-capable host | A bounded native [Edit Text / Send composer](docs/native-client-cli.md#unicode-text-and-mac-input-methods) uses Mac input methods and sends one complete Unicode value under its original source, view and deadline. Physical control remains available outside composition; cancellation never replays text | 16 queue/context and 8 native text-policy diagnostic tests; actual AppKit/IME, full runtime and Mac-to-Mac qualification remain open |
| `frd run --encoder videotoolbox --input-agent PATH` on macOS | Controlling shares include bounded bidirectional UTF-8 text clipboard through an isolated native child and an independent local Off panel. `--no-clipboard` disables it and is preserved by LaunchAgent installation. See [Mac host clipboard](docs/macos-host.md#text-clipboard) | implementation and regression sources; Mac-host native/tailnet qualification remains open |
| `frd status [--json]` | Probes the installed Tailscale LocalAPI for this node's identity; every media/permission row stays `not_tested` (nothing is measured) | live |
| `fr hosts [--json]` | Lists machines from installed Tailscale discovery (machines, not ready desktops) | live |
| `FrankenRemote.exe` (Windows) | [Windows desktop app](docs/windows-client.md#install-and-use-the-desktop-app): per-user install (`--install`, Start menu, Apps & features, `Path`; `--uninstall`), a searchable Tailscale machine list with view/control options, and GPU (DXVA) or CPU HEVC decode (`--decoder auto\|hardware\|software`) | live on one Windows 11 laptop on 2026-11-16: install/uninstall round trip, app list to viewer and back, GPU and CPU decode against a macOS host |
| `fr hosts save/saved/forget`; `fr connect ALIAS --saved` | [Saved native hosts](NATIVE_SAVED_HOSTS.md), pinned to both the stable Tailscale node ID and certificate name; fresh authorization on every connection | source and regression coverage; live qualification pending |
| `fr app` (macOS, Linux) | Desktop application, the counterpart of `FrankenRemote.exe`: the native machine picker with View only / View and control, Share clipboard text, Ask which display to show, and Play host audio (remembered), then the viewer, then back to the picker with a known outcome; an uncertain viewer outcome stops the application. Playback starts off, works with either viewing role under the host's permissions, and never enables the microphone; builds without playback visibly disable the option. Linux F5 toggles playback, and the viewer retains its local volume/mute controls. Send files (Linux F6) enables the existing file-drop path for one controlling connection; it starts off in each picker and clears when switching to view-only. `fr app --install` adds `~/Applications/FrankenRemote.app` (macOS) or an applications-menu entry (Linux); `install.sh` does this. Built on `fr connect --choose-host --pick-only`; see [app choices](docs/native-client-cli.md#desktop-application-fr-app) | unit tests on macOS and Linux and actual Xvfb choice-key/confirmation tests; on one Mac on 2026-11-18: launcher, picker choices, a failed connection attempt and back to the picker with its outcome, Cancel. A successful session started from `fr app` has not run yet |
| `fr connect --choose-host --view-only --experimental-native --display choose` | [Native machine picker](docs/native-client-cli.md#choose-a-machine-in-the-native-window): paginated Tailscale peers, exact identity pin, then authenticated connection and display choice | discovery/lifecycle tests and actual Xvfb keyboard/cancellation/cleanup passed; full CLI and live qualification pending |
| `fr inspect NODE_ID --probe --experimental-native [--json]` | Authenticated [native capability intersection](NATIVE_CAPABILITY_INSPECTION.md), acknowledged and closed before observation or approval | source and regression coverage; live qualification pending |
| `fr hosts --probe --experimental-native [--probe-limit 1..64] [--json]` | Bounded [tailnet capability discovery](NATIVE_CAPABILITY_INSPECTION.md#bounded-tailnet-discovery), up to four peers at a time on Linux and one on macOS under one original deadline, with separate per-peer results. `fr app --probe` shows these capability hints in the native machine picker; connection admission remains separate. | deterministic scheduler and command-parser tests; native CLI and live qualification tracked separately |
| `fr doctor [--json]` | Node identity and service-port collision check; permission/capability rows `not_tested`; `--trust-roots` additionally fetches the host certificate | live (without `--trust-roots`) |
| `fr doctor --probe-native --worker PATH --encoder NAME --x-display :N [--input-agent PATH] [--json]` | Explicit local capture plus admitted HEVC IDR probe; optional input capability discovery. Runs before runtime/tailnet access; unrequested capabilities remain untested. See [native readiness](docs/native-client-cli.md) | Parser/help component tests and strict component Clippy pass. Full CLI/native probe qualification remains pending. |
| `frd run --software-explicit [--headless]` | Hosts one X11 display (or a private cookie-authenticated Xvfb) to native viewers: tailnet-bound listener, firewall ingress rule, Tailscale WhoIs admission (own-user or tailnet scope), capture worker launched on admission, software HEVC, renewal, fixed-order cleanup | namespace e2e: viewers receive frames past the initial lease, sequential viewers and departing inspections are served without counting as host failures, a silent viewer expires, host faults stop it with a typed error, clean stop. **Live host side** (root, real tailnet): obtains the Tailscale certificate, installs and verifies the `tailscale0` firewall rule, listens, stops on Ctrl-C and removes the rule. No live client yet |
| `fr displays NODE --experimental-native` | One authenticated connection that fetches the host's display catalog | namespace e2e against `frd run` |
| `fr connect NODE --view-only --experimental-native --display only` | Native X11 viewer: software HEVC decode in a seccomp-sandboxed worker, `XPutImage` presentation, reconnects | namespace e2e against `frd run` with **real media**: the real capture worker encodes a host Xvfb in software HEVC, `fr connect` decodes and presents it on a second Xvfb, and pixels (initial and changed desktop) are verified by an independent X client. The host pointer (excluded from capture) is forwarded as a reliable shape plus replaceable positions and composited as one client-rendered overlay; the same namespace e2e reads its pixels back at the mapped position, after a host pointer move and after a host cursor-image change (Xvfb only: not evidence for a GPU compositor, HiDPI scaling or Wayland). **Live 2026-10-12** (ts1 host, trj client, Xvfb on both, real tailnet and Tailscale certificate): first dial on an idle path in 1.7 s; client pixels within 0.18% of the host's (10% fuzz) with the host cursor overlay; tailscale0 carried no datagram above 1200 bytes |
| `frd run --software-explicit --input-agent PATH` + `fr connect NODE --control --experimental-native --display only` | Opt-in remote control: the first viewer gets an exclusive controlled share (while any share is active the host refuses another client's handshake at once, so `fr displays` ends `host_busy` immediately (namespace e2e) and `fr connect` ends `host_busy` once its `--attempts` budget, default 5 with 0.25-2 s backoff, is spent). The client requests control once, after its window shows a fresh frame, then captures keys, buttons, the absolute pointer and wheel notches from its window. `frd run` probes its input executor once at startup: an executor that cannot inject keys, the pointer or buttons on that display refuses at startup (`control_capability_missing`), and one that cannot scroll by lines (several X screens, wheel buttons unmapped) offers control without the wheel, which `fr` reports as `wheel_unavailable`. The host executes them with XTest in a per-lease `fr-input-agent` child that shows a mandatory "Stop remote control" indicator; `frd` itself never loads Xlib. Unattended under the default `--approval none`; `--approval local` adds a one-use desktop consent prompt before the share (wired, not yet qualified on a physical desktop) | namespace e2e with **real media and real input**: XTest input on the viewer display reaches the host display, where an independent X client observes the exact pointer position and non-`SendEvent` ButtonPress/KeyPress events, including a wheel notch as a button-4 press/release. A host whose pointer map lacks the horizontal wheel buttons keeps control without the wheel (planted negative: the former static grant fails every grant there). Planted negatives: freezing the client past its 3 s lease ends the executor and later input has no host effect; an XTest click on the host indicator does not revoke; a host without an input agent refuses with `host_control_unavailable`. The host cursor is forwarded in the controlled share too, with ONE renderer: the controller's local pointer carries the host's confirmed shape (read back from the viewer display with `XFixesGetCursorImage`) while the host follows its input, and the composited overlay at the confirmed position, with the local pointer blanked, when the host moves its own pointer or the local pointer leaves the window; planted negatives (host never sends the shape; client ignores cursor records while controlling) fail that e2e. **Live 2026-10-12** (ts1 host, trj controller, Xvfb): the host pointer, read by an independent X client, followed the controller exactly ((640,360), (1700,200) with a click). The controller window must hold keyboard focus: capture waits up to 30 s for it and otherwise ends `control_focus_lost`. Live 2026-10-13 (ts2 NVENC host, ts1 controller): typed keys and wheel notches reached an independent X client on the host; Xvfb only (no compositor, HiDPI or Wayland claim), no physical input devices |
| `frd run ... --input-agent PATH --clipboard` + `fr connect NODE --control --clipboard ...` | Opt-in UTF-8 text clipboard for the controller, both directions, on the existing bounded begin/chunk/commit records (1 MiB item limit; see the measured WAN ceilings at the end of this row). It exists only while the controller's input lease is active: offered after the grant, attached under the input attachment, fenced by revoke/expiry. On the host the X11 CLIPBOARD is owned by a per-lane `fr-input-agent --clipboard` child (`frd` still loads no X11); the client's owner runs in `fr`. Both sides must opt in; otherwise control is unchanged and the client's completion reports `clipboard_active: false` with a typed `clipboard_absence` | namespace e2e with **real X11 selections**: an independent X client that copies on the viewer display is pasted by an independent X client on the host display, and the reverse, with unique non-ASCII texts. Planted negatives: a host child that acknowledges but never sets the selection, and a client that never sends its local copies, both fail it; a host without `--clipboard` keeps control and reports `host_clipboard_unavailable`; freezing the client past its lease ends the clipboard child and later copies cross neither way. **Live 2026-10-13** (ts1 controller, ts2 host): unique non-ASCII texts crossed both ways byte-exact between ICCCM-correct X clients. Copies from owners without an ICCCM `TIMESTAMP` target (`xclip`, `xsel`) are read through the XFixes revision fence (41b1440). **Measured item ceilings 2026-10-14 at 41c3233** (namespace, release builds, netem delay, 2-3 runs per row): 1 MB crosses on a LAN, 500 KB at 30 ms RTT (1 MB does not), 100 KB at 120 ms RTT (200 KB does not). Before 41c3233 an item was capped by the host's input view window, about 60 KB and 20 KB. Bulk records still move about 8 KiB per RTT beside video. A larger item fails without effect and ends the clipboard for that grant, not the session (fr-clipboard-wan-item-ceiling-6mlb; until 145df7c it could end the session). Xvfb selections, not a desktop clipboard manager, not Wayland. Text only (no images) |
| `frd run --software-explicit --audio [--audio-server SOCKET] [--audio-sink NAME]` + `fr connect NODE --view-only --audio --experimental-native --display only` | Opt-in host playback audio (off by default on both ends). The host offers the optional `native-audio-down` capability only with `--audio`; a view-only viewer that asked for it gets its own `audio-down` channel (reliable configuration/stop lane plus `AudioPacket` datagrams) after the same admission that gates pixels. A separate `fr-media-worker --audio` child records the PulseAudio monitor of the selected (default) sink and encodes Opus (48 kHz stereo, 20 ms); `frd` links neither libpulse nor libopus. Packets start only after the viewer's `AudioConfigured`, stale audio is dropped at a bounded ring (count and bytes), and each viewer has its own audio epochs. The client plays through the local PulseAudio server and reports `audio_active`/`audio_absence` in its completion record; `fr connect NODE --control --audio` plays the same host audio during a controlled share, independent of input (a stalled Opus child cannot stop control or lease renewal) | namespace e2e with **real audio**: an independent player writes a tone into a private PulseAudio null sink on the host, the shipped `fr connect --view-only --audio` plays into a second private PulseAudio server, and an independent recorder detects the tone (Goertzel) and a frequency change on the client sink's monitor, sustained over 2 s. Planted negatives: a host that never sends packets, and a client that drops packets before playback, both fail that test. A host without `--audio` yields `audio_absence: host_did_not_offer` and no tone; a missing monitor yields `host_audio_unavailable` while video continues. Controlled audio (`real_audio::controlled`): playback and XTest input share one live session, a stalled Opus child leaves control and lease renewal running, and a local host stop fences both (passed on trj 2026-10-12). **Live 2026-10-14** (ts1 host, trj client, Xvfb, real tailnet, a private PulseAudio null sink at each end): in a view-only session and in a controlled one, a 450 to 1050 Hz switch on the host sink reached the client sink's monitor about 0.1 s later (121 and 92 ms, across NTP-synced clocks). Every 20 ms block carried the tone, for 30 s before the switch and 2 s after it. Each completion reported `audio_active: true`, about 2,900 frames, and `stopped`. Null sinks only: not a desktop PipeWire session, speakers or audibility |
| `frd run ... --input-agent PATH --microphone` + `fr connect NODE --control --microphone --microphone-source NAME ...` | Explicit client-to-host microphone forwarding through the original controller and a PipeWire virtual source. Both ends opt in; the client starts muted and needs a fresh local Talk gesture. A separate host Stop microphone window and the client Talk/Mute panel must remain visible and responsive. Original capture generations, queued speech and actual worker cleanup stay fenced across mute, stop and reconnect. See [native microphone capture](NATIVE_MICROPHONE_CAPTURE.md#public-client-command) and [host microphone setup](NATIVE_MICROPHONE_UPLINK.md#host-command-and-local-stop). | Public application source and regression coverage; sender/offer/IPC component tests and native UI build/lint pass. New X11 runtime tests require CI: this development runner denies AF_UNIX sockets. Full host/client compilation is memory-blocked locally in pinned Asupersync. No public two-machine, physical-device or application-audibility qualification is claimed. |
| `frd run ... --input-agent PATH --files DIR [--files-max-file-bytes N] [--files-max-session-bytes N]` + `fr connect NODE --control --send PATH [--send PATH]...` | Opt-in viewer-to-host file sending (off by default on both ends). `DIR` must be an existing absolute directory owned by the user running `frd`, not group/other-writable and reached without symlinks; it is pinned by descriptor at startup (typed refusal otherwise). The controller's explicitly selected regular files or portable directory roots (up to 8; symlinks and special files refused by type before connecting) travel in order over the existing one-use `native-file-receive` + `file-channel-scope` lane with the ATP full-object profile. The lane is offered only on the controller's own session after its grant and first lease renewal, and attaches only under the active input attachment; the host's bounded disk worker checks the lease before every write and immediately before publication, stages privately and publishes with an atomic no-replace rename. Per-file and per-session (cumulative declared) byte limits are enforced before any byte is written. A taken name is refused (`host_conflict`), never overwritten. The completion reports each file by index and size only (`files_sent`, `files_refused` with typed reasons, `files_absence`). Combinable with `--clipboard` (both lanes on the one controlled session) | namespace e2e with **real files**: a 3 MiB random file with a non-ASCII name lands under exactly that name with an identical SHA-256; a second file whose name the host already holds is refused `host_conflict` and the original bytes are unchanged; freezing the client mid-transfer past its lease removes the private staging file and nothing ever appears under the final name; a host without `--files` keeps control and reports `host_files_unavailable`. Planted negatives: a host that writes zeros and a client that never starts the transfer both fail it. After the initial upload succeeds, the native X11 viewer accepts further copy-only local file drops on the same lane while its upload panel stays open (eight selections per drop, at most eight additional batches, original host quotas). Each batch has fresh progress controls and retained receipts. The URI/inbox tests and strict C syntax check pass; the new full Rust/X11 drag-and-drop workflow remains unqualified. See [NATIVE_FILE_SEND.md](NATIVE_FILE_SEND.md#additional-selections-during-a-native-desktop-session). Resumption, synchronization and a general picker remain separate work; the selected download profile is described below. **Live 2026-10-13**: a 3,000,000-byte file sent at connect landed in the host's drop directory with an identical sha256 |
| `frd run ... --input-agent PATH --once --send PATH [--send PATH]...` + `fr connect NODE --control --receive DIR ...` | Explicit host-to-controller downloads of up to eight files or portable directories, on the existing ATP Files lane. The host selects pinned sources and the client selects a private pinned destination; original control authority, independent file permission, quotas, atomic no-replace publication and retained completion receipts apply. Positive `file-download` v1 negotiation keeps source-only hosts separate from legacy upload directories. No automatic replay after uncertainty. See [NATIVE_FILE_DOWNLOAD.md](NATIVE_FILE_DOWNLOAD.md) | Regression targets use both real controller loops with ATP/TLS/UDP/disk publication and the isolated native CLI harness. No live-tailnet or physical-desktop qualification is claimed for downloads. |
| `frd send --target NAME --instance ORIGINAL --pause N` / `--resume N` | Pace the original live host download without extending its deadline, lease or quotas. JSON separates requested intent from observed sender state. Same authenticated local endpoint; legacy V1 owners are refused before a new client sends a command. See [native downloads](NATIVE_FILE_DOWNLOAD.md) | 15 exact-source CLI/report/IPC component tests and strict component Clippy pass; real socket/owner regressions await an AF_UNIX-capable runner. |
| `frd run ... --logind-session ID [--logind-seat SEAT] [--session-monitor PATH]` | Ends sharing when the operator's selected local logind session locks, switches away, suspends or logs out. `frd` requires fresh evidence from the read-only `fr-session-monitor` child (fr-native feature `linux-session-monitor`) before any tailnet I/O (otherwise `session_monitor_unavailable`), then stops the active share through the local-stop teardown and exits with a typed cause (`session_locked`, `session_inactive`, `session_suspending`, `session_ended`, `session_identity_changed`, `session_evidence_lost`); no automatic resume. Without it, `frd run` warns at every listen that locking does NOT end sharing (a private `--headless` Xvfb has no logind session). See [LINUX_SESSION_LIFETIME.md](LINUX_SESSION_LIFETIME.md) | namespace e2e with a real controlled session and an **explicitly synthetic** lifecycle source that reports Locked: the lease's executor and its indicator go away without further input, viewer motion no longer reaches the host, the controller's `fr` reports the host's revocation `host_session_suspended` (a lock or suspend; a logout or switch reads `host_session_ended`), the run ends `session_locked`. Planted negative (evidence checks removed): control survives and the test fails. The startup refusal (no fresh evidence: no certificate fetch, no listener) is tested too. Not real logind, not any installed desktop locker, not a live tailnet |
| `frd ingress-helper [--config PATH]` (root, system unit) | Lets an unprivileged `frd run` (for example a systemd user unit) enforce its ingress rule: a root helper whose whole API is install/renew/remove of one drop-only nftables rule per connection for the configured tailnet interface, an address the kernel reports on it and a nonzero port. Callers are admitted by `SO_PEERCRED` against a root-owned uid list; a rule lives exactly as long as its connection; `frd install --user` prints the helper unit and config with `[root]` steps | real nftables in a private network namespace (TUN named `tailscale0` plus a veth peer): UDP/TCP dropped via the non-tailnet interface and passed via the tailnet one, disallowed uid refused, rule removed on broker SIGKILL, helper-crash reclaim. Not yet on a live tailnet host; the emitted systemd unit has not run under a live systemd |
| `fr disconnect`, `fr robot session close` | Authenticated same-user control of the original foreground connection; waits for actual local cleanup | source and regression tests added; native runtime qualification pending |
| `fr robot session open/observe` | Explicit foreground native owners and opt-in read-only observation publication; local reads address the original authenticated owner. The legacy detached/broker grammar still refuses | source and CLI regression coverage; see `fr --help` for explicit forms |
| `fr robot session open … --accept-input` + `fr robot input … --connection-id …` | Experimental bounded clicks, drags, physical key taps, modifier shortcuts and line scrolling through the original foreground control owner, with pinned source age, all view generations, focus and replay-safe host receipts | client ledger suite 77 tests passed; native focus gate 3 Rust and 6 real C/Xvfb checks passed; command/native network qualification remains separate. See [NATIVE_ROBOT_INPUT.md](NATIVE_ROBOT_INPUT.md) |
| `fr robot observe … --connection-id … --screenshot PATH` | Explicit PNG of one retained viewport from the original opted-in observation/control owner; control output keeps the pictured frame’s original input pin and source age | source plus 111 focused parser/owner/metadata/PNG tests and strict Clippy; socket/full-session regression build blocked by upstream compiler memory. See [live screenshots](docs/native-client-cli.md#screenshots-from-an-existing-foreground-owner) |

Linux/X11 now has a [local Send Text composer](docs/native-client-cli.md#unicode-text-on-linuxx11): **F7** opens a bounded Unicode draft, **Ctrl+Enter** sends, and **Esc** cancels. It requires an existing host Text grant, preserves the original view and Send deadline, and keeps editor keys local. Actual shipping-C/Xvfb producer tests pass; full Rust runtime, external IME, and live host-delivery qualification remain pending. The macOS and Windows viewers retain their native composers, and `fr robot input --text-file` remains available through an existing foreground connection.

Not available: pixel-scroll and relative-pointer input (discrete wheel scrolling is forwarded and covered by the control e2e), observers alongside a controller or observer-to-controller handoff, resumed/synchronized transfers, image clipboard and any clipboard for observers, Wayland and Android clients (an iOS app is in development), and system-shortcut capture on the macOS client (refused by name). Wired but not exercised live: the [view-only Linux browser desktop](docs/browser-desktop.md) (compiled WASM tests pass; native host compilation is blocked inside the pinned runtime dependency), explicit Linux and [macOS client microphone forwarding](docs/macos-microphone.md) to the Linux PipeWire host endpoint (source and qualification limits are in the table above and the Mac guide), `frd run --approval local` desktop consent (docs/desktop-approval.md; namespace e2e with the real consent child: an XTest ALLOW is ignored, an ALLOW attributed to Xvfb's pointer admits, close denies, no answer ends `host_approval_unanswered`; no physical-device consent yet), directory sends with `--send DIR` (fr-files real-QUIC tests only), and `--encoder vaapi` (only its startup refusal ran live, on an NVIDIA host without VA-API; no VA-API encode has run). `--encoder nvenc` ran live on 2026-10-13: a 5-minute session from a GTX 1070 host stayed within 0.13-0.19% of the host's pixels with an active encoder session. A hardware encoder is probed once at startup (one admitted IDR at the display's size); one that cannot open refuses `frd run` with `encoder_unavailable` before anything is bound. Earlier documents that marked GNOME/KDE/Hyprland, Windows GPU rows or Windows/macOS worker sandboxes as passed or enforced were withdrawn on 2026-09-24: no evidence existed.

**Size gate:** the owner lifted the handwritten-Rust hard stop on 2026-11-08 (it had been raised from 250,000 to 500,000 on 2026-09-24); the 20k non-Rust glue allowance was lifted on 2026-11-13. `./scripts/verify.sh count` still reports both sizes (617k+ handwritten Rust lines and 30k+ non-Rust glue lines as of 2026-11-20; see `./scripts/verify.sh count` for the live total). On 2026-09-24 the owner also approved deleting the clearly fake modules (about 15k lines removed).

The engineering thesis, from the plan:

> **Tailscale owns connectivity and machine identity. Asupersync owns asynchronous lifetimes and transport integration. Platform APIs and existing codec implementations own capture and hardware acceleration. FrankenRemote owns the small amount of policy that makes those pieces behave like one excellent remote workstation.**

## Try it on two Linux machines

These are the steps that ran live on 2026-10-13 between Ubuntu 25.10/26.04 hosts on one tailnet.

**Both machines.** Install the native build inputs (`sudo apt-get install libavcodec-dev libavutil-dev libswscale-dev libx11-dev libxcb1-dev libxcb-render0-dev libxtst6 libxi6 libxdamage1 libxrandr2 libxfixes3 libx11-xcb1 libopus0 libpulse0 pkg-config`), then build with the pinned toolchain:

```bash
cargo build --release --locked -p frd --bin frd
cargo build --release --locked -p fr-native \
  --features linux-desktop,linux-displays,linux-input-monitors,linux-input-agent,linux-clipboard,linux-audio \
  --bin fr --bin fr-media-worker --bin fr-input-agent --bin fr-opus-worker
```

Without `linux-audio` a `fr connect --audio` refuses with `audio_unavailable_in_build`, and `--audio` also needs `fr-opus-worker` installed beside `fr`. The live run above predates audio; it is covered by namespace tests.

**Host prerequisites.**
- Tailscale with its kernel interface (`tailscale0`) and HTTPS certificates enabled for the tailnet.
- A tailnet policy that lets the client reach UDP 8443.
- Executables owned by root or the running user, in directories nobody else can write (otherwise `frd` refuses an untrusted executable).
- Root for the nftables ingress rule, or the `frd ingress-helper` service.

**Run the host** on the X display you want to share:

```bash
sudo env DISPLAY=:0 XAUTHORITY="$XAUTHORITY" ./target/release/frd run --software-explicit --display :0 --json
```

`sudo` is for the tailnet-only nftables ingress rule (`CAP_NET_ADMIN`). To keep `frd` itself unprivileged, run the root `frd ingress-helper` instead (`frd install --user` prints its system unit and config) and make your user the node's Tailscale operator (`sudo tailscale set --operator=$USER`); see [LINUX_NATIVE_INGRESS.md](LINUX_NATIVE_INGRESS.md). That path is namespace-tested, not yet run on a live tailnet host.

Host options:
- Add `--input-agent "$PWD/target/release/fr-input-agent"` to allow control, plus `--clipboard` for the text clipboard.
- Add `--audio` to offer host playback audio. It is off unless both ends ask for it.
- Add `--microphone` to independently permit an explicitly talking controller's microphone; install its receiver/privacy workers and use the [microphone setup](NATIVE_MICROPHONE_UPLINK.md#host-command-and-local-stop).
- Add `--files DIR` to receive files. DIR must be owned by the user running `frd` and not writable by others.
- Add `--once --send PATH` to offer explicitly selected files or directories to a controlling client using `--receive DIR`; see [native downloads](NATIVE_FILE_DOWNLOAD.md).
- Use `--encoder auto` to probe NVENC then VAAPI before serving, retaining the first successful hardware backend for the run. It never chooses software implicitly. Use `--encoder nvenc` or `--encoder vaapi` to require that exact backend; see [hardware selection](docs/hardware-encoder-selection.md).

**Connect from the client:**

```bash
./target/release/fr hosts                      # node IDs, names and paths
./target/release/fr connect NODE_ID --view-only --experimental-native --display only --json
./target/release/fr connect NODE_ID --control --clipboard --experimental-native --display only --json
./target/release/fr connect NODE_ID --view-only --audio --experimental-native --display only --json
```

To select the machine in a local window, replace `NODE_ID` with `--choose-host`.
Use `--display choose` to select its monitor after authentication and approval.
The machine picker shows the current Tailscale snapshot; it does not promise
that a listed peer is hosting or that access will be granted.

To choose uploads after connecting, add `--file-drop` to the control command
and run the host with `--input-agent PATH --files DIR`. Once the upload panel
is ready, copy local files or directories from an X11 file manager onto the
viewer. No source is opened or read until that explicit drop. Each batch keeps
its own progress and cancellation controls; viewing-only reconnects do not
repeat selections. See [native file sending](NATIVE_FILE_SEND.md#additional-selections-during-a-native-desktop-session).

For later selections from another local command, explicitly add `--file-commands`
to the original control connection. Use `fr robot session status NODE_ID --json`
to obtain its connection ID, then `fr send NODE_ID --connection-id ID --status`
to obtain the original file lease. Submit with `fr send NODE_ID --connection-id ID
--lease HANDLE --send /absolute/path`; inspect its returned request with
`--status --request N`, change its pacing with `--pause N` / `--resume N`, or cancel
with `--cancel N`. Pause intent and the sender's observed gate are reported
separately; original deadlines continue. Commands reuse the original bounded
upload intake and never reconnect, renew file consent or retry an uncertain send.
See [live upload commands](NATIVE_FILE_SEND.md#local-commands-on-the-original-client-upload).

For control, the viewer window must hold keyboard focus. A window manager gives it focus; without one, capture waits 30 s and then ends with `control_focus_lost`. The JSON completion names why a session ended. Typical causes: `host_not_answering` (the host is not running or UDP 8443 is blocked), `host_busy` (the host is serving another viewer), `encoder_unavailable` (host startup), and `control_focus_lost`.

The initial control request is made at most once per command. A transient link failure can
use the remaining `--attempts` budget (five attempts by default) to reopen
viewing after confirmed native cleanup. Input, clipboard and file requests are
never repeated. User close, local release, explicit control revocation/refusal
and input expiry remain terminal. On a recovered viewing window, a fresh local
**F8** press and release can request new input control. `--attempts 1`
disables automatic retries. Completion distinguishes the final
`last_attempt_mode` and `viewing_reconnects` from the original control and transfer
outcomes; see [native recovery and reconnect](NATIVE_RECOVERY_RECONNECT.md).

The interactive Linux control client can also reopen viewing after losing focus
once input capture has started. It first fences input, verifies that the original
window stayed mapped, unobscured and unchanged, and confirms native cleanup.
Hidden, closed or uncertain windows and incomplete cleanup remain terminal.
This uses the same remaining attempt budget and requires a fresh **F8** gesture
to request input again; it does not repeat clipboard, file or microphone consent.
The new focus-recovery path has no physical-desktop qualification yet.

To change the selected host display from a running native viewer, press and
release **Ctrl+Alt+Shift+F7** with the viewer focused. The current session closes
and completes native cleanup, then a fresh authenticated session shows the
display picker. The new display starts in viewing mode; in a `--control`
invocation, press **F8** to request a new grant. Original clipboard and file
choices are not reused. This explicit change works with `--attempts 1`, does not
reset the automatic retry budget, and remains subject to the invocation's
32-session limit. The gesture is disabled while a control request is pending
and during foreground automation. See [display changes](NATIVE_RECOVERY_RECONNECT.md#change-the-selected-display-from-the-running-viewer)
for closing evidence and native qualification limits.

---

## TL;DR

**The problem.** Remote desktop tools accumulate the wrong things: their own accounts, pairing databases, relays, and identity systems layered on top of a network that already has all of those; television-shaped video defaults (cinematic rate control, frame-count vanity metrics, multi-second hidden buffers) applied to terminal text and document work; and input paths that happily replay stale clicks into a desktop that has moved on. The result feels slow in ways nobody can explain, and stops in ways nobody can trust.

**The solution.** FrankenRemote deliberately owns almost nothing except policy. The installed Tailscale client provides connectivity, machine identity, admission evidence, and HTTPS certificates — there is no FrankenRemote password, PIN, pairing store, coordination service, or relay. Asupersync provides the sole async runtime, cancellation-aware ownership, bounded channels, and a deterministic lab. Platform APIs (ScreenCaptureKit/VideoToolbox, Desktop Duplication, PipeWire/portals, MediaCodec, WebCodecs) and a trimmed FFmpeg boundary provide capture and hardware HEVC. What FrankenRemote itself builds is the connective discipline: a freshness contract with bounded queues at every stage, input authority that expires and ends cleanly, codec-aware loss recovery, and diagnostics that answer "why does this feel slow?" directly.

## Develop and verify

The workspace contains 13 crates: `fr-core`, `fr-wire`, `fr-media`, `fr-transport`, `fr-tailnet`, `fr-client`, `fr-native` (the `fr`, `fr-media-worker`, `fr-input-agent`, `fr-opus-worker` and `fr-session-monitor` binaries), `frd`, `fr-files`, `fr-lab`, `fr-mobile-ffi` (the session core the iOS app links), `fr-windows` (the Windows client) and `fr-winsys` (Win32 calls under the safe-Rust crates, first `tailscaled`'s named-pipe `LocalAPI` for fr-tailnet) (the synthetic `fr-e2e` model, the orphan `fr-ffi` wrapper and the `fr-web` mockup were removed on 2026-09-24). From a checkout with Rustup installed, the repository's `rust-toolchain.toml` selects the exact nightly:

```bash
./scripts/verify.sh fast                  # format, workspace check, strict clippy, tests
./scripts/verify.sh docs                  # verify markdown links & required core design docs
./scripts/verify.sh count                 # fixed line counter & size discipline budget check
./scripts/verify.sh audit                 # feature-resolved target dependency & unsafe audit
./scripts/verify.sh test-fixtures         # planted over-budget and architectural violation tests
./scripts/verify.sh crate <name> [action] # per-crate verification (fast|check|clippy|test|fmt)
```

The fast lane runs formatting, workspace compilation, strict Clippy and tests with all features. CI (`.github/workflows/rust-verification.yml`) runs each lane independently (format, check, clippy, tests, examples, Xvfb indicator/input/clipboard/HEVC lanes, docs) and reports every red lane by name; the size count is report-only. The narrower per-slice `verify-*.yml` workflows run nightly and on manual dispatch, not on every push (only rust-verification, tailnet ingress and Pulse playback run on push). These are source and Xvfb results, not live Tailscale, OS-input or HEVC hardware qualification. The namespace end-to-end suite (`scripts/test_linux_serial_lifecycle.sh`, see [LINUX_SERIAL_HOSTING.md](LINUX_SERIAL_HOSTING.md)) needs user namespaces or `FR_NS_SUDO=1` and is run manually. The live check `scripts/live/two_node.sh HOST_SSH CLIENT_SSH HOST_NODE HOST_BIN CLIENT_BIN` runs one controlled session between two real tailnet nodes over ssh. It prints PASS or FAIL for: session open, view pixels against the host's, a host colour change reaching the viewer, keys, wheel, clipboard both ways (including the host's copy made before the session), a file's sha256, a host audio tone change, the controller's closing exchange and an orderly end; it uses private Xvfb displays and PulseAudio null sinks (`AUDIO=0` skips audio on nodes without PulseAudio, and that row then reads SKIP). Every row passed between ts1 and trj on 2026-10-14 (debug builds), and every row but the skipped audio between ts2 and ts1 on 2026-10-15 (release builds).

The `full` lane additionally requires UBS and fails explicitly when it is unavailable. The `release` lane remains blocked until native artifacts and qualification exist. CI calls the same repository-owned commands; it does not replace native builder or hardware evidence. See the [implementation status](IMPLEMENTATION_STATUS.md) for integration boundaries and remaining work.

### Bounded fragment repair

Selective repair covers every missing fragment even when disjoint holes exceed
its negotiated range count. It coalesces the smallest already-received gaps
instead of silently omitting later holes, minimizing duplicate fragments within
the existing range limit. Sender byte/rate limits, retry counts and the original
receiver reference deadline still bound recovery. The `fr-media` repair-coverage
tests exercise actual wire requests and sender/receiver round trips, including
all nonempty eight-fragment loss patterns with one through four repair ranges;
these are deterministic delivery checks, not hardware or network qualification.

Once streaming, a complete independent picture supersedes older queued media,
including unsent repair requests, without waiting for decoder availability. This
prevents obsolete reference deadlines from killing an already-available recovery
candidate. Reliable startup must still decode first; incomplete independent
pictures do not replace the working chain, and in-flight decoder ownership,
reference deadlines, HEVC validation and visibility checks are not bypassed.

### Native host publication

The Linux `HostSession::publish_display` path now joins an already-approved
session to native display discovery, explicit viewer selection, negotiated media
channels, decoder startup, and the same continuous capture owner. Both public
host and observer APIs have been exercised together with actual HEVC and X11
pixel readback. This observation-only path preserves renewal during native work;
it is not yet a complete daemon listener, control UI, or hardware-qualified
application. See [HOST_PUBLICATION.md](HOST_PUBLICATION.md) for the interface,
ownership rules, and verification boundaries.

## Executive decisions

Condensed from plan §1; each row is a settled decision, not an open question.

| Area | Decision |
|---|---|
| Video | **HEVC/H.265 only.** Main, 8-bit, 4:2:0 baseline; additional profiles by positive capability negotiation. No second video codec, ever, including "just for browsers." |
| Encoding | Fixed-function hardware encoders preferred. x265 is a possible opt-in software fallback candidate, not the name of the hardware path. |
| Audio | **Opus only, both directions.** Host playback audio to the client, and explicit-enable client microphone to the host through a per-OS qualified virtual-mic endpoint. |
| Files & clipboard | Explicit file send/receive plus **ATP-backed folder synchronization** (reusing asupersync's transfer machinery) over a separate bounded channel; automatic bidirectional text clipboard sync, default-on for the controller. |
| Connectivity & identity | The **installed Tailscale client** and its authenticated local metadata, grants, and addresses. No embedded VPN, ICE/STUN, second identity system, or public relay. |
| Admission default | Sharing scope defaults to the host's **own tailnet user's devices**; admitting all tailnet members and tagged nodes is an explicit local choice. Optional local approval (off by default) gates **observation as well as control**. |
| Runtime | **Asupersync only**, including cancellation-aware ownership and deterministic tests. No hidden Tokio. |
| Native transport | Asupersync native QUIC after live-wire/security qualification: reliable control/input, datagram media with bounded reference-aware recovery. WSS is an explicit, labeled compatibility profile. |
| Browser transport | Actual HTTP/3 WebTransport interoperability, qualified early. Bounded secure-WebSocket channels are the explicit degraded fallback. |
| Safety | Safe Rust (`#![forbid(unsafe_code)]`) in protocol and authority code; a small audited unsafe/foreign boundary for OS and media APIs, with media work isolated from input authority. |
| Product scope | Selected full displays of an existing interactive desktop. No window-isolation promise, independent remote login, preboot access, USB/printer forwarding, or public-internet brokering. |
| Size discipline | ~194,000 handwritten Rust lines including tests as the original target; 240,000 planned ceiling; no hard stop since the owner lifted the 500,000 stop on 2026-11-08. |

Four assumptions the plan makes explicit rather than burying: HEVC is not x265; HEVC-only does not imply every browser (the supported set comes from a real decode-and-present probe); high bitrate does not repair 4:2:0 chroma subsampling; and a daemon cannot erase OS consent boundaries.

## What can genuinely distinguish this project

Hardware video alone is not novel — Sunshine/Moonlight is the honest baseline to beat, not a deliberately weak VNC configuration. FrankenRemote earns its place in a narrower, coherent combination (plan §3):

1. **Freshness rather than throughput.** The optimization target is the age of the useful state shown to the user, not frames-per-second entering an encoder. Every stage has a bounded queue and a defined rule for obsolete work — a rule that respects codec references (raw captures are replaceable; encoded reference frames are not). The system never disguises a growing multi-second backlog as a healthy stream.
2. **Workstation quality rather than television defaults.** Terminal text, thin grid lines, and low-motion windows get spatial resolution preserved and redundant frame rate spent down. When motion stops, a sharper version of the current screen is sent ("settle-to-sharp"). Cursor movement doesn't force a full-screen encode; static desktops don't keep an encoder busy for an artificial 60-fps number.
3. **Input authority that ends cleanly.** Every controlling session owns a finite input lease with host-clock expiry checked immediately before OS submission. Revocation, disconnect, focus loss, and process failure have explicit release behavior. Reconnection never blindly replays old clicks, text, or modifier state.
4. **Explainable performance.** The product answers "why does this feel slow?" directly: relayed tailnet path, overloaded encoder, GPU-to-CPU copies, decoder backlog, thermal throttling, or queue growth — and a small sanitized metadata trace can replay session and adaptation decisions in Asupersync's deterministic lab without recording the screen.
5. **A small, useful FrankenSuite extension.** The reusable contributions are deliberately modest: a well-tested real-time transport profile, cancellation-aware foreign-worker supervision, bounded latest-value media channels, and stable observation/control receipts — upstreamed into Asupersync, not accreted into a distributed operating system.

## Architecture

```text
                           Existing Tailscale network
                                     |
                    Native QUIC / WebTransport / WSS
                                     |
                  +------------------v------------------+
                  | frd: identity, admission, sessions  |
                  | small idle footprint; no codec FFI  |
                  +---------------+---------------------+
                                  | authenticated local IPC
                  +---------------v---------------------+
                  | interactive-session agent           |
                  | OS consent, input lease, revoke UI  |
                  | independent input watchdog          |
                  +---------------+---------------------+
                                  | bounded control + media IPC
                  +---------------v---------------------+
                  | on-demand media worker              |
                  | capture -> GPU conversion -> HEVC   |
                  | capture and encoder co-located      |
                  +-------------------------------------+
```

The diagram shows ownership and supervision, not byte routing: the media worker sends bounded encoded output directly to the broker; the session agent retains consent and input authority. The user installs one product — separate process roles are an internal safety and OS-session requirement, not services to configure by hand.

Key structural commitments (plan §5–§7):

- **The idle daemon is genuinely idle.** `frd` owns listeners, configuration, the peer-identity cache, the session registry, and browser assets. It does not capture, encode, or hold GPU surfaces while nobody is connected (proposed objective: <25 MiB resident, <0.1% of one core).
- **Authority is small, typed, and generational.** Distinct typed identifiers fence host boot, OS session, remote session, input lease, display geometry, media configuration, and recovery chains. Stale work — old datagrams, late callbacks, replayed heartbeats, resurrected leases — is rejected by construction, not by hope.
- **Cancellation has a fixed teardown order**: revoke input authority → release remotely held keys/buttons → invalidate generations → stop capture admission → cancel cooperative tasks → drain bounded sends → terminate a stuck foreign worker if necessary → publish closure. Acknowledgements name their stage — admitted, submitted to the OS, or observed — and are never labeled "exactly once."
- **Shared pipelines belong to the OS share session,** not to whichever viewer joined first. Closing one viewer never cancels another viewer's encoder; a slow read-only viewer is degraded or disconnected independently rather than backpressuring the controller.

## Platform implementation map

Target adapters from plan §8.3 — a statement of intended integration paths, not a certification of any driver or OS version:

| Platform | Host capture | Preferred HEVC path | Client presentation |
|---|---|---|---|
| macOS | ScreenCaptureKit | VideoToolbox | VideoToolbox to a native GPU surface |
| Windows | Desktop Duplication (WGC when justified) | FFmpeg hardware bridge to NVENC / AMF / QSV | Qualified hardware decode + D3D presentation |
| Linux | PipeWire/portal on Wayland; explicit X11 adapter | FFmpeg hardware bridge to VAAPI / NVENC | Qualified GPU decode + native presentation |
| iOS | Client only | — | VideoToolbox + native display layers/Metal |
| Android | Client only | — | MediaCodec direct to Surface |
| Browser | Client only | — | WebCodecs (real decode-and-present probe, never a brand check); Chrome and Safari are the qualification bar, other browsers best-effort |

FFmpeg integration is a deliberately narrow boundary (plan §9): a curated, allowlisted `libavcodec`/`libavutil` build per target, one pinned binding family, opaque GPU surfaces, observable copies, and no FFmpeg types crossing into session or wire layers. macOS/iOS use system VideoToolbox and Android uses MediaCodec, so bundled FFmpeg targets stay few. There is no hot-path `ffmpeg` subprocess. The pure-Rust HEVC candidate (`oxideav-h265`) is tracked as a possible future fallback/verification tool; **no HEVC encoder is written from scratch for this project.**

## Product boundary

**Version 1 includes:** Linux/macOS/Windows hosting; desktop native clients; iOS and Android clients with first-class native SwiftUI and Jetpack Compose UIs over the shared Rust core, developed in this monorepo; a browser client; keyboard and pointer control; a practical touch interface; audio in both directions (host playback to the client, explicit-enable client microphone to the host); a shared clipboard with automatic bidirectional text sync; explicit file send/receive with ATP-backed folder synchronization; display selection; reconnection; useful diagnostics. One host exposes one existing interactive user session; one remote controller owns input at a time, with a small explicit viewer limit (initially one controller plus two read-only viewers, subject to resource admission).

**Non-goals (plan §2.3):** remote filesystem mounting, USB passthrough, printer redirection, webcam forwarding, remote shell execution, session recording, an enterprise dashboard, mobile hosting, public-internet guest links, a proprietary cloud account, or a replacement for Tailscale. No AI model in the critical path; no synthesized application responses or fabricated state to hide latency (local cursor rendering is fine; fake application state is not).

**Honest limits stated up front:** sharing even one display can control the wider logged-in session through application actions — setup says so explicitly. Lock, logout, or user switching ends observation and control. A daemon does not bypass Wayland compositor consent, macOS TCC/login windows, or Windows secure desktops.

## Performance objectives

**Every number here is a proposed target from plan §21, not a measurement.** Measurement scope rules (process-family CPU/RSS, GPU allocations counted separately, cold vs. warm startup, direct vs. relay, optical input-to-photon lanes, Sunshine/Moonlight comparison baselines) are part of the plan and bind any future claim.

| Scenario | Proposed target |
|---|---|
| Idle host, no viewers | <25 MiB RSS and <0.1% of one core for the idle broker; no active capture or encoder |
| Healthy direct path (2–5 ms RTT) | 1080p60 and 4K60 on qualified hardware; input-to-photon p50 ≤45 ms, p95 ≤70 ms |
| Typical WAN (~40 ms RTT) | 1080p60 where capacity permits; p95 ≤130 ms |
| Constrained (~120 ms RTT, 5 Mbps, 1% loss) | Readable document interaction at an admitted 720p/1080p viewport; no support claim until real fragmentation/repair shows bounded stalls |
| Warm media path | First useful frame within 500 ms on a healthy direct path; cold worker startup measured separately |
| Static screen | No continuous full-frame encoding to maintain a nominal frame rate; capture freshness stays observable |

## Proposed workspace

From plan §22 — responsibility boundaries, not a requirement to create every crate before the first working slice. Crates enter the workspace only with a real vertical slice. The 13 current members are listed under "Develop and verify" above; `fr` currently lives in `fr-native`, and `fr-platform` has no crate of its own.

```text
frankenremote/
  crates/
    fr-core/          typed IDs, limits, session authority, common state
    fr-wire/          bounded codecs and golden protocol fixtures
    fr-transport/     Asupersync-native and browser transport adapters
    fr-tailnet/       local identity, discovery, certificates
    fr-media/         safe media contracts, scheduling, adaptation
    fr-platform/      per-OS capture, input, audio and lifecycle modules
    fr-ffi/           narrowly gated native media/OS boundary modules
    fr-client/        common viewer, input and presentation policy
    frd/              daemon and internal process-role entrypoints
    fr/               CLI and thin desktop launch integration
    fr-web/           WASM entrypoint and browser boundary
    fr-lab/           fixtures, deterministic scenarios, benchmark harness
  mobile/             native SwiftUI (iOS) and Kotlin/Compose (Android) apps over the shared core
  web/                small self-hosted JS/CSS/HTML shell
  native/             reproducible media build recipes and manifests
  xtask/              repository-owned verification/release commands
```

Budget: **194k handwritten Rust lines** (tests and project-induced upstream work included) as the target, **240k planned maximum**, no hard stop (the owner lifted the 500k stop on 2026-11-08), and JS/Swift/Kotlin/C/Python/shell glue counted separately with no stop (its 20k allowance, raised in v1.4 for the mobile apps' native UIs, was lifted on 2026-11-13); protocol, session, media and input logic stays in Rust. One fixed counting command in the repository; the counting method does not get redefined near the end.

## Implementation sequence

Six phases with explicit exit gates (plan §23). Phase 0 exists so that architectural risks die first, in small reproducible vertical experiments — not after most of the product is written.

| Phase | Content | Exit gate (abridged) |
|---|---|---|
| **0 — Retire architectural risks** | Real capture→HEVC→decode→present spikes; live Asupersync QUIC endpoint qualification; real HTTP/3 WebTransport interop; browser hvcC/access-unit probes; tailnet identity fixtures (sharing/tagging/ingress); OS lifecycle grants; packaging; fragmented-loss recovery | Each experiment has a reproducible command, exact hardware identity, result, and retained failure reason |
| **1 — One complete controlled desktop** | One native host/client pair end to end, with the generation model from the beginning | Survives worker restart, network interruption, focus loss, ticket expiry, and resize without stale authority or a growing queue; instrumented latency result exists; a mock codec does not satisfy this gate |
| **2 — All host platforms + native desktop clients** | Three host adapters, service lifecycle, audio both ways, shared clipboard, file send/receive, display selection, viewer admission and handoff | Common session/input fault suite passes on each qualified OS with device evidence |
| **3 — Browser and mobile clients** | WASM state machine, decode probes, secure-origin defenses, WSS fallback, touch/lifecycle behavior | Real browsers/phones connect over their own tailnet connectivity; background/resume cannot preserve stale control |
| **4 — Quality, adaptation, recovery tuning** | Deterministic controller, idle behavior, settle-to-sharp, loss recovery, telemetry — improving what already works, not first implementing correctness | Defined network scenarios show stable operating points; controller decisions replay deterministically |
| **5 — Release qualification** | Adversarial parsing, origin attacks, tailnet-sharing tests, thermal/long-duration, installer/update/rollback, hardware comparisons | Signed artifacts reproduce tested behavior; unsupported states fail specifically; no claim outruns retained evidence |

An optional extension lane (native 4:4:4 precision, the HEVC-only chroma-carrier experiment, small-group FEC, authorized FrankenTerm semantics) opens only after the core is useful, each with a bounded budget and an independent off switch.

## Agent ergonomics

FrankenRemote is designed to be operated by coding agents as well as humans (plan §18). The planned command surface is small and JSON-first — `fr hosts --json`, `fr doctor --json`, `fr robot session open/observe/input/close`, `frd status --json` — with every robot response distinguishing success from partial submission, cancellation, refusal, or unknown external effect. Observations carry validity boundaries (geometry generation, source-freshness status, capture/presentation timestamps with uncertainty); actions can require preconditions and are refused rather than clicking an old coordinate system. An optional, explicitly granted adapter can expose FrankenTerm pane semantics through `ft robot` instead of forcing agents to read pixels. Today `fr hosts --json`, `fr doctor --json` and `frd status --json` exist (reporting only what they probe). `fr disconnect TARGET` and `fr robot session close TARGET` address the original foreground connection through authenticated local control and wait for its actual local cleanup result; see [local session control](NATIVE_SESSION_CONTROL.md). Explicit foreground session-open and read-only observation publication use their live owners. The opt-in [native robot input path](NATIVE_ROBOT_INPUT.md) adds bounded clicks, drags, physical key taps, modifier shortcuts and line scrolling through that original control session, with immutable request IDs and truthful partial/unknown outcomes. Explicit screenshots now save the first one-shot observation or one retained viewport from an existing opted-in owner; see [native screenshot commands](docs/native-client-cli.md#screenshots-from-an-existing-foreground-owner). A control screenshot returns the pictured frame’s original input handles and ages them through delivery; it never refreshes or retries an action. Detached broker commands and application-semantic assertions remain unavailable; the new automation mode and live screenshot command have not yet been qualified on a real two-machine session.

## Verification discipline

The plan's evidence rules bind this repository from day one (plan §24):

- Source reviewed, builds passed, simulated properties passed, independent wire interoperability passed, and hardware measurements passed are **separate evidence categories**; a plan review establishes none of the latter four.
- A capability row is `passed`, `failed`, `blocked`, or `not tested` — an untested row is never "supported with caveats."
- Deterministic lab tests exercise the production state machines and limits (lease expiry, generation fencing, recovery budgets, receiver credits), not generated traces that never touch production logic.
- Native fault tests, security tests (forged sources, origin attacks, hostile HEVC parameter sets, replayed tickets), and the hardware/network matrix are enumerated in the plan as **requirements to execute during implementation, not tests already run.**

## Repository map

| File | Role |
|---|---|
| [`COMPREHENSIVE_PLAN_FOR_THE_DESIGN_OF_FRANKENREMOTE.md`](COMPREHENSIVE_PLAN_FOR_THE_DESIGN_OF_FRANKENREMOTE.md) | The constitution. 27 sections: decisions, boundaries, protocol shape, budgets, phases, verification matrix, references |
| [`AGENTS.md`](AGENTS.md) | Normative contract for humans and coding agents working here |
| [`IMPLEMENTATION_STATUS.md`](IMPLEMENTATION_STATUS.md) | Implemented slices, source verification evidence, and remaining integration gates |
| [`PROTOCOL.md`](PROTOCOL.md) | Normative v0-draft: framing, messages, roles, generations, and limits; not implemented or frozen |
| [`SECURITY.md`](SECURITY.md) | Reporting policy and highest-priority areas |
| [`LICENSE`](LICENSE) | MIT + OpenAI/Anthropic rider |

## About contributions

Please don't take this the wrong way, but I do not accept outside contributions for any of my projects. I simply don't have the mental bandwidth to review anything, and it's my name on the thing, so I'm responsible for any problems it causes; thus, the risk-reward is highly asymmetric from my perspective. I'd also have to worry about other "stakeholders," which seems unwise for tools I mostly make for myself for free. Feel free to submit issues, and even PRs if you want to illustrate a proposed fix, but know I won't merge them directly. Instead, I'll have Claude or Codex review submissions via `gh` and independently decide whether and how to address them. Bug reports in particular are welcome. Sorry if this offends, but I want to avoid wasted time and hurt feelings. I understand this isn't in sync with the prevailing open-source ethos that seeks community contributions, but it's the only way I can move at this velocity and keep my sanity.

## License

The FrankenRemote source is licensed under the **MIT License with an OpenAI/Anthropic Rider**, Copyright (c) 2026 Jeffrey Emanuel (see [`LICENSE`](LICENSE)). The rider withholds all rights from OpenAI, Anthropic, their affiliates, and anyone acting on their behalf, including any use of the software or derivative works in a machine-learning dataset, training corpus, evaluation harness, or pipeline. In any conflict between the rider and the rest of the license, the rider controls.

Shipped binaries will additionally carry the recorded license/build provenance of their curated native media components (FFmpeg configuration, Opus, platform SDKs); that distribution review is a release gate (plan §9.3), not a solved question.

---

The final synthesis, from the plan:

> **Tailscale decides which machines can reach and identify one another. Asupersync makes their session lifetimes tractable. Existing hardware APIs move and compress pixels. FrankenRemote makes the resulting interaction fresh, readable, safe to stop, and easy to understand.**

That is enough of a project to be valuable, and enough of a constraint to make it deliverable.
