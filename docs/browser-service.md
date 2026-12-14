# Browser hosting as a graphical user service

The browser desktop can run under the existing Linux systemd user service or
macOS LaunchAgent. Choose its HTTPS/WSS listener explicitly with the installer's
`--browser-port`. Installation retains the selected local policy and graphical
session requirements; it does not approve a connection or start sharing.

## Build the actual browser host

Use the pinned toolchain, Node.js 18 or later, and the matching wasm-bindgen
generator described in [browser desktop setup](browser-desktop.md). The shared
recipe builds and tests the real Rust/WASM package, then embeds that exact pair:

```sh
node scripts/build-browser-host.cjs --install-tools /absolute/new/browser-bundle
```

On macOS the recipe selects `--features macos-host`. Full source installers
and release packaging retain `FR_WEB_ASSET_DIR` through later native helper
builds so they cannot silently replace the embedded package. Install the
matching capture worker, session monitor and observation indicator beside
`frd`. A build without the embedded browser package refuses this profile
before writing a service definition.

## Linux systemd user service

Run as the selected desktop's user. Replace the example display, session ID
and paths with their actual installed values:

```sh
frd install --user --dry-run --browser-port 8444 \
  --approval local --sharing own-user -- \
  --encoder auto --display :0 --logind-session c2 \
  --worker /absolute/path/fr-media-worker \
  --session-monitor /absolute/path/fr-session-monitor \
  --observation-indicator /absolute/path/fr-observation-indicator
```

The generated service starts with `graphical-session.target`. After reviewing
the preview, omit `--dry-run` to write the unit and follow the reported
service-manager and protected-ingress-helper steps. The helper remains a
separate privileged installation. Supply the selected user's X11 environment
to the user service. Startup obtains its own live Tailscale, certificate,
ingress, session and UI evidence before sharing.

The journal reports the certified HTTPS URL. If a new login changes the logind
session ID, update the explicit service selection. A previous login's selection
or approval never authorizes a new desktop automatically.

## macOS LaunchAgent

Install the [Mac native process family](macos-host.md#install-the-command-line-host),
including its session monitor and Stop Sharing helper. Run as the graphical
login's user:

```sh
frd install --user --dry-run --browser-port 8444 \
  --approval local --sharing own-user -- --encoder videotoolbox
```

The generated `ProgramArguments` select only the browser listener. The
LaunchAgent is limited to the Aqua login session and preserves the existing
failure-only restart policy: a successful local Stop Sharing exit does not
immediately reopen the host. The actual capture worker still needs Screen
Recording permission. Helper paths default beside the installed `frd`;
explicit absolute `--worker`, `--session-monitor` and
`--observation-indicator` paths remain supported.

After reviewing the preview, omit `--dry-run` to write the plist and follow
the printed `launchctl` instructions. `frd install` does not itself start
the agent. The listener resolves the original console session and protected
Tailscale tunnel again at startup. It uses the same verified address-family
checks as native QUIC, and does not serve a family whose ingress is unsafe.
See [Mac browser prerequisites](browser-desktop.md#macos-host), including the
certified-hostname DNS requirement when only IPv6 is protected.

A LaunchDaemon has no graphical login and remains unsupported. Linux
`--display` and `--logind-session` selectors are refused on macOS. The Mac
monitor's graphical screen-lock boundary remains unqualified; the supported
console/sleep scope is described in [Mac session monitoring](macos-host.md).

## Policy and profile boundaries

`--browser-port` belongs before `--`, with the installer's other policy and
listener choices. It is mutually exclusive with native `--port`. A second
listener flag after `--` is refused. The generated command cannot select both
host profiles.

The explicit `--approval local` examples require device-attributed consent for
each new browser session. `--approval none` explicitly chooses unattended
observation. Omitting an approval flag does not insert a different authority
choice; Linux retains its existing saved-policy inheritance. Every browser
host still requires a live Stop Sharing indicator and the original session
monitor in either mode.

Only the matching graphical user service is enabled. System/headless services
and other host platforms are refused. The view-only browser restrictions
remain in force: unsupported input, microphone, clipboard, files and directory
flags fail during validation. Add `--audio` after `--` for host playback;
the browser must also explicitly request it. Local consent includes playback.
Linux uses the selected PulseAudio/PipeWire monitor; macOS uses its existing
ScreenCaptureKit/Opus worker and application/system playback scope. See
[playback setup](browser-desktop.md#play-host-audio).

The service preserves `--adaptive-capture` and its explicit
`--quality auto|text|motion` choice for the original browser capture source.
Port preflight checks TCP for the browser listener and UDP for native QUIC.
That localhost check is advisory; the live host still protects and binds its
exact current tailnet addresses. Installation and rendering tests do not prove
a running service, physical desktop, consent UI or tailnet session. Native
build and live browser qualification remain separately required.
