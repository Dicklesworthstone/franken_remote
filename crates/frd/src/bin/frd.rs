#![forbid(unsafe_code)]

//! Host daemon command-line entry point.
//!
//! Provides the administrative, service lifecycle, and daemon runtime commands:
//! - `frd status [--json]`: typed failure explanations, capability matrix, sessions
//! - `frd approval [get | set local | set none]`: local observer/controller approval mode
//! - `frd sharing [get | set own-user | set tailnet]`: tailnet sharing admission scope
//! - `frd run [--port 8443] [--socket /path/to/tailscaled.sock] [--approval local|none] [--sharing own-user|tailnet] [--json]`
//! - `frd install [--user | --system] [--dry-run] [--port 8443]`
//! - `frd uninstall [--user | --system] [--dry-run]`
//! - `frd service-status [--user | --system] [--json]`
//! - `frd ingress-helper [--config PATH] [--json]`: root-only ingress rule owner
//!
//! Matches plan §§5.1, 18.1, 20.3 and beads `fr-p2-doctor-diagnostics-bo4` and `fr-p2-service-install-aw3`.

use frd::service_install::{self, InstallOptions, ServiceKind};
use frd::status::DaemonStatusReport;
use std::path::PathBuf;
use std::process::ExitCode;

const HELP: &str = "\
FrankenRemote host daemon management tool

USAGE:
    frd run [OPTIONS]
    frd send --target NAME /absolute/file ... [--json]
    frd send --target NAME --status [--json]
    frd send --target NAME --instance HEX --status --request N [--json]
    frd send --target NAME --instance HEX --cancel N [--json]
    frd send --target NAME --instance HEX --pause N [--json]
    frd send --target NAME --instance HEX --resume N [--json]
    frd status [--json]
    frd approval [get | set local | set none]
    frd sharing [get | set own-user | set tailnet]
    frd install [--user | --system] [--dry-run] [--port PORT | --browser-port PORT] [-- FRD-RUN-OPTIONS]
    frd uninstall [--user | --system] [--dry-run]
    frd service-status [--user | --system] [--json]
    frd ingress-helper [--config PATH] [--json]
    frd --help

COMMANDS:
    run             Share this desktop over the tailnet in the foreground
    status          Report host health, capabilities, sessions and restrictions
    approval        Inspect or set local approval policy
    sharing         Inspect or set tailnet admission scope
    install         Install a background service (systemd or launchd)
                    (systemd validates and passes options after `--` to frd run)
    uninstall       Remove the service and unit files
    service-status  Check service registration and state
    ingress-helper  Root-only nftables helper for an unprivileged frd run
                    (default config /etc/frankenremote/ingress-helper.json)

OPTIONS:
    --port PORT     Ingress port for the native QUIC listener (default: 8443)
                    A live listener on a supported tailnet route reports a
                    copyable fr:// machine link (JSON event: machine_link).
    --browser-port PORT  Select HTTPS/WSS browser hosting for run or install
                    (Linux user service). Requires --logind-session, --observation-indicator,
                    and a build containing the Rust/WASM browser bundle. Local
                    approval uses that same installed indicator before capture.
                    Control, audio and files are not enabled in this profile.
                    --adaptive-capture enables bounded source pacing; --quality
                    selects the same host-local auto|text|motion preference.
                    Uses separate control/video sockets; video has TCP head-of-line
                    blocking. See docs/browser-desktop.md and docs/browser-service.md
    --socket PATH   Path to tailscaled.sock
    --approval MODE Process override: 'none' (unattended) or 'local' (one-use
                    device-attributed desktop consent before capture). Local
                    requires --logind-session and fr-observation-indicator next
                    to frd, or the browser profile's explicit indicator path;
                    no terminal or unattended fallback. See docs/desktop-approval.md
    --sharing SCOPE Process override: 'own-user' (default) or 'tailnet'
    --headless      Share a private headless Xvfb display (cookie-authenticated)
    --display :N    X11 display to share (default: $DISPLAY)
    --worker PATH   Absolute fr-media-worker path (default: next to frd)
    --observation-indicator PATH  Absolute fr-observation-indicator image: require
                    a live Stop sharing control before listening, including
                    for view-only audio (a menu bar item on macOS, a desktop
                    window on Linux). UI loss ends this host run.
                    macOS always requires it (default: next to frd), including
                    control hosts; build with --features macos-observation-indicator.
                    Linux: off by default, view-only hosts, --features linux-input.
                    Windows always shows its own Stop sharing window (the
                    option is refused there). See docs/observation-indicator.md
    --input-agent PATH  Absolute fr-input-agent path: lets the first viewer take
                    exclusive control after the current admission/approval policy;
                    the agent shows a mandatory local indicator. Probed once at
                    startup: no keys/pointer/buttons on this display refuses
                    (control_capability_missing); no line scrolling (several
                    X screens, wheel buttons unmapped) offers control without
                    the wheel. Absent: view-only. Linux and macOS
    --control       Windows: lets the first viewer take exclusive control; frd
                    injects keys, pointer, wheel and text itself (SendInput) on
                    the display it shares. Its Stop sharing window says control
                    is on; pressing it ends the run. Refused while the lock
                    screen or a UAC prompt has the input desktop, and for keys,
                    clicks and text while an elevated window has focus.
                    Absent: view-only
    --no-clipboard  Disable the default bidirectional text clipboard sharing
                    for --input-agent (Windows: --control) hosts. Sharing
                    starts only after an actual control grant and a visible
                    Clipboard sharing window at both ends. Turn off or close
                    either window to end clipboard sharing. The desktop
                    normally continues; a transfer that cannot stop
                    independently closes the connection safely.
                    Unsupported clipboard keeps control usable.
                    --clipboard explicitly selects the default. View-only
                    sessions never expose either clipboard
    --send PATH     With --once and native control (--control on Windows,
                    --input-agent elsewhere): send this explicit absolute file
                    to a controller using --receive. Repeat up to 8 times.
                    Windows selects ordinary local drive files; directories,
                    reparse points and device/network paths refuse. Linux/macOS
                    also select portable directories. All three desktop hosts
                    may combine with --files for independent transfers in both
                    directions. No browsing or automatic replay.
    --send-control NAME  Linux/macOS, with --once and --input-agent: enable same-user local
                    `frd send` commands for later file/directory selections on
                    this original controlled session. The client must opt in
                    with --receive DIR. Cannot combine with --send. NAME is
                    1..64 ASCII letters/digits/dots/underscores/hyphens.
                    Commands report admission separately from publication;
                    retain the reported instance and request for status/cancel.
                    Ending the session closes the intake; no reconnect replay.
    --files DIR     With native control (--control on Windows, --input-agent
                    elsewhere): accept the controller's explicit file sends in
                    an existing absolute directory owned by this user and
                    protected from other writers. Windows requires an ordinary
                    local drive path without reparse points and receives regular
                    files only; Linux/macOS also accept portable directory trees.
                    Only under the live input lease; never overwrites; staged
                    privately and published atomically. Windows publication
                    retains an unknown durability result unless metadata flush
                    is proven. Off by default
    --sync-source DIR  Linux/macOS, with --once and --input-agent: forward new
                    and changed regular files from this private flat directory
                    under one explicitly accepted folder job. Requires --sync-job
                    and cannot combine with --send or --send-control. The client
                    selects --receive DIR --receive-conflict keep-both --sync-job ID.
                    Occupied names become conflict copies; no deletes or replay
                    after this original connection ends.
    --sync-destination DIR  Linux/macOS, with --once, --input-agent and explicit
                    --files-conflict keep-both: receive a standing controller-to-host
                    job into this private flat directory. The controller selects
                    --sync-source DIR --sync-job ID. Cannot combine with --files.
                    May receive alongside --send or --send-control, or alongside
                    --sync-source with an independent --receive-sync-job ID.
                    Both local standing roots must be disjoint (neither may contain
                    the other). No reconnect replay.
    --sync-tree-job ID  Accept entire subdirectories as atomic versions. Both endpoints must
                    explicitly choose this mode with the same job ID.
    --sync-job ID   Nonzero local job identifier paired with --sync-source or
                    a sole --sync-destination. The controller explicitly accepts this ID.
    --receive-sync-job ID  With both --sync-source and --sync-destination, the
                    independent flat receiving job. Its nonzero ID must differ from
                    --sync-job/--sync-tree-job; the controller accepts it with
                    --sync-source and accepts the host source with --receive-sync-job.
    --receive-sync-tree-job ID  As above, accepting atomic subdirectory versions.
                    Each direction independently selects matching IDs and modes at
                    both endpoints. Neither job enables the other direction.
    --files-conflict reject|keep-both  Taken destination names are refused by
                    default. keep-both publishes the complete verified file/tree
                    under a conflict-marked name; never merges or overwrites.
                    Requires --files or --sync-destination; selected only by this host operator
    --files-max-file-bytes N     Largest accepted file (default 268435456)
    --files-max-session-bytes N  Total declared bytes per controlled session,
                    refused offers included (default 1073741824)
    --audio         Locally enable host playback audio (off by default) for admitted
                    viewers that request it, including a controlling viewer.
                    Linux records the selected output monitor. macOS captures
                    application/system playback through ScreenCaptureKit; audio
                    is not confined to the selected display. Windows records the
                    default render endpoint and also requires --audio-endpoint-wide.
                    Opus only; no microphone
    --audio-endpoint-wide  Windows-only explicit authorization for endpoint-wide
                    playback, potentially including other logon sessions. This is
                    not isolated to the shared display, user or application.
                    Requires --audio; the selected endpoint is pinned at capture start
    --microphone    Separately permit the controlling client's microphone (off
                    by default). Requires --input-agent, matching installed
                    fr-microphone-worker, fr-opus-worker and fr-observation-indicator.
                    A local Stop microphone window must remain visible. The client
                    starts muted and must choose Talk; ordinary host applications
                    may select the created FrankenRemote microphone. Closing or
                    hiding its window ends microphone permission for this session.
    --microphone-server P  Absolute PipeWire socket (default:
                    $XDG_RUNTIME_DIR/pipewire-0); requires --microphone
    --audio-server P  Linux-only absolute PulseAudio socket (default: $PULSE_SERVER, then
                    $XDG_RUNTIME_DIR/pulse/native); requires --audio
    --audio-sink N  Linux-only sink whose monitor is captured (default: the server's default
                    sink, pinned when capture starts); requires --audio
    --logind-session ID  The logind session of the shared display (see
                    `loginctl`): frd run requires fresh evidence for it before
                    listening, and its lock, logout, switch-away or suspend ends
                    every share and the run (exit with a typed cause; no
                    automatic resume). Absent: locking does NOT end sharing
    --logind-seat S With --logind-session: its seat (default seat0)
    --session-monitor PATH  Absolute fr-session-monitor path (default: next to frd).
                    Linux requires --logind-session; macOS always monitors its
                    native console session (screen-lock detection is unqualified)
    --interface IF  Tailscale interface for ingress enforcement (default: tailscale0)
    --trust-roots P PEM CA bundle for the host certificate chain (default: system;
                    Windows: the Local Machine ROOT certificate store)
    --once          Serve one sharing session, then exit
    --encoder NAME  Select 'auto', 'nvenc', 'vaapi' or 'software' explicitly.
                    Auto probes NVENC then VAAPI at startup (15s per candidate),
                    never software. Timeout or launch/cleanup failure stops.
                    The selected backend stays fixed across shares and retries.
                    Hardware retains CPU-staged X11 capture; a successful
                    startup IDR is not hardware qualification.
                    See docs/hardware-encoder-selection.md
    --fps FPS       Maximum capture/codec frame rate, integer 1..240 (default 30).
                    Native backpressure skips opportunities; this is not measured
                    throughput. No queued catch-up frames
    --adaptive-capture  Adapt raw capture cadence to measured source pressure,
                    viewer decoder load (shared: only when every viewer is
                    behind) and verified idle, for controlled and shared viewing
                    sessions. Normally bounded at 200 ms; a slower --fps remains
                    fixed. Software, NVENC, VideoToolbox and Media Foundation
                    may also lower the encoder target, never above --bitrate.
                    Off by default; see ADAPTIVE_CAPTURE.md
    --quality MODE  Host-local auto|text|motion preference (default auto).
                    Requires --adaptive-capture, including explicit auto.
                    Under local send pressure, Text prefers reducing cadence
                    before bitrate; Motion prefers reducing bitrate first.
                    Source/decoder overload and path congestion retain their
                    bounded response. Text/Motion require native bitrate
                    adaptation: VAAPI refuses, including an auto-selected VAAPI
                    backend. Applies to controlled and shared viewing sessions
    --directory     Answer an admitted viewer's request for this host's tailnet
                    directory: this machine and that viewer's own untagged
                    machines (name, node ID, OS, online, tailnet addresses),
                    from the installed Tailscale daemon. Grants nothing and
                    starts no capture or approval. Off by default; see
                    PROTOCOL_DIRECTORY.md
    --bitrate BPS   Encoder target bits per second, integer 10000..200000000
                    (default 8000000). Not a hard network ceiling or automatic
                    adaptation. See docs/video-rate-controls.md
    --software-explicit  Legacy alias for --encoder software (CPU developer
                    profile). Do not combine the two selectors. Without either
                    selector, frd run refuses rather than choosing implicitly
    --user          Manage user-level service (systemd user unit / launchd agent; default)
    --system        Manage system-wide service
    --dry-run       Preview service generation without modifying filesystem
    --config PATH   Local policy file (absolute, Linux); run watches revisions
                    and ends old shares before applying changes. Explicit
                    --approval/--sharing override values, not revision fencing.
    --json          Output structured, schema-versioned JSON envelope
    --help, -h      Print this help text
";

#[path = "frd/install.rs"]
mod local_install;

#[cfg(all(host_stack, target_os = "macos"))]
#[path = "frd/macos_run.rs"]
mod macos_run;
#[cfg(all(host_stack, target_os = "macos"))]
use macos_run::{audio, microphone, select_desktop, session_monitor};
#[cfg(all(host_stack, windows))]
#[path = "frd/windows_run.rs"]
mod windows_run;
#[cfg(all(host_stack, windows))]
use windows_run::{audio, microphone, select_desktop, session_monitor};

// Local host-file commands pin files by descriptor (Linux and macOS).
#[cfg(all(native_stack, unix))]
#[path = "frd/file_commands.rs"]
mod file_commands;
#[cfg(all(host_stack, unix))]
#[path = "frd/file_commands_host.rs"]
mod file_commands_host;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if args.is_empty() || args.iter().any(|a| a == "--help" || a == "-h") {
        print!("{HELP}");
        return ExitCode::SUCCESS;
    }

    let json = args.iter().any(|a| a == "--json");
    let Some(command_index) = args.iter().position(|arg| arg != "--json") else {
        print!("{HELP}");
        return ExitCode::SUCCESS;
    };
    let cmd = args[command_index].as_str();
    let args: Vec<String> = args
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != command_index)
        .map(|(_, arg)| arg.clone())
        .collect();

    match cmd {
        "help" => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        "status" => execute_status(&args, json),
        "approval" => execute_policy(&args, true, json),
        "sharing" => execute_policy(&args, false, json),
        "run" => execute_run(&args, json),
        #[cfg(all(native_stack, unix))]
        "send" => file_commands::execute(&args, json),
        #[cfg(not(all(native_stack, unix)))]
        "send" => {
            eprintln!(
                "host_file_commands_unsupported: local host file commands require the Linux or macOS native stack"
            );
            ExitCode::from(2)
        }
        "install" => local_install::execute(&args, json),
        "uninstall" => execute_uninstall(&args, json),
        "service-status" => execute_service_status(&args, json),
        #[cfg(target_os = "linux")]
        "ingress-helper" => frd::ingress_helper::execute(&args, json),
        other => {
            eprintln!("Unknown command '{other}'. Run 'frd --help' for usage.");
            ExitCode::from(2)
        }
    }
}

fn execute_status(args: &[String], json: bool) -> ExitCode {
    // Always a live probe; a legacy `--live` flag is accepted and ignored.
    let socket = args
        .windows(2)
        .find(|pair| pair[0] == "--socket")
        .map(|pair| std::path::PathBuf::from(&pair[1]));
    let report = DaemonStatusReport::probe_host(socket.as_deref());
    if json {
        print!("{}", report.render_json());
    } else {
        print!("{}", report.render_human());
    }
    if report.outcome == "success" {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

#[cfg(host_stack)]
#[path = "frd/approval.rs"]
mod desktop_approval;
#[cfg(host_stack)]
#[path = "frd/policy.rs"]
mod local_policy;

fn execute_policy(args: &[String], approval: bool, json: bool) -> ExitCode {
    #[cfg(host_stack)]
    {
        local_policy::execute(args, approval, json)
    }
    #[cfg(not(host_stack))]
    {
        let _ = (args, approval, json);
        eprintln!("Persistent host policy is not implemented on this platform.");
        ExitCode::from(2)
    }
}

fn parse_service_kind(args: &[String]) -> ServiceKind {
    if args.iter().any(|a| a == "--system") {
        #[cfg(target_os = "macos")]
        {
            ServiceKind::LaunchdDaemon
        }
        #[cfg(target_os = "windows")]
        {
            ServiceKind::WindowsService
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            ServiceKind::SystemdSystem
        }
    } else {
        ServiceKind::default_for_platform()
    }
}

fn execute_uninstall(args: &[String], json: bool) -> ExitCode {
    let dry_run = args.iter().any(|a| a == "--dry-run");
    let kind = parse_service_kind(args);

    let options = InstallOptions {
        kind,
        dry_run,
        exec_path: std::env::current_exe().unwrap_or_else(|_| PathBuf::from("frd")),
        ..Default::default()
    };

    match service_install::uninstall(&options) {
        Ok(report) => {
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "outcome": "success", "kind": report.kind.as_str(),
                        "unit_path": report.unit_path, "existed": report.existed,
                        "dry_run": report.dry_run, "next_steps": report.next_steps,
                        "durable": report.durable,
                    })
                );
            } else {
                println!(
                    "Service uninstallation {} for {}:",
                    if report.dry_run {
                        "preview"
                    } else {
                        "completed"
                    },
                    report.kind.as_str()
                );
                println!("  Target path: {}", report.unit_path.display());
                if report.dry_run && report.existed {
                    println!("  Service configuration would be removed.");
                } else if report.existed {
                    println!("  Service configuration removed.");
                } else {
                    println!("  Service was not previously installed (idempotent no-op).");
                }
                for step in &report.next_steps {
                    println!("  {step}");
                }
                println!("  Note: Tailscale and user credentials left untouched.");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            if json {
                println!(
                    "{}",
                    serde_json::json!({"outcome": "failure", "error": e.to_string()})
                );
            } else {
                eprintln!("Error uninstalling service: {e}");
            }
            ExitCode::from(1)
        }
    }
}

fn execute_service_status(args: &[String], json: bool) -> ExitCode {
    let kind = parse_service_kind(args);
    let options = InstallOptions {
        kind,
        ..Default::default()
    };
    let unit_path = service_install::resolve_unit_path(&options);
    let installed = unit_path.exists();

    if json {
        println!(
            "{{\"kind\":\"{}\",\"unit_path\":\"{}\",\"installed\":{}}}",
            kind.as_str(),
            unit_path.display(),
            installed
        );
    } else {
        println!("Service Registration Status:");
        println!("  Manager:   {}", kind.as_str());
        println!("  Unit file: {}", unit_path.display());
        println!("  Installed: {}", if installed { "yes" } else { "no" });
    }

    if installed {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

#[allow(clippy::too_many_lines)]
#[cfg(host_stack)]
fn run_refusal(json: bool, code: &str, detail: &str, status: u8) -> ExitCode {
    if json {
        println!(
            "{}",
            serde_json::json!({"outcome": "refusal", "code": code, "detail": detail})
        );
    } else {
        eprintln!("Refusal ({code}): {detail}");
    }
    ExitCode::from(status)
}

/// What the operator enabled, restated with every listening line so the
/// console never understates control or overstates lock protection.
#[cfg(host_stack)]
#[allow(clippy::struct_excessive_bools)] // Independent startup facts, not session state.
#[derive(Clone, Copy)]
struct Profile {
    control: bool,
    adaptive_capture: bool,
    quality: fr_media::quality::WorkstationProfile,
    session_lifetime: bool,
    observation_indicator: bool,
    directory: bool,
    encoder: frd::host_run::EncoderSelection,
    video: frd::host_run::video::Profile,
}

#[cfg(host_stack)]
const fn quality_name(quality: fr_media::quality::WorkstationProfile) -> &'static str {
    match quality {
        fr_media::quality::WorkstationProfile::Auto => "auto",
        fr_media::quality::WorkstationProfile::Text => "text",
        fr_media::quality::WorkstationProfile::Motion => "motion",
    }
}

#[cfg(host_stack)]
#[allow(clippy::too_many_lines)]
fn print_event(json: bool, profile: Profile, event: &frd::host_run::Event) {
    use frd::host_run::Event;

    if json {
        let value = match event {
            Event::ObtainingCertificate => serde_json::json!({"event": "obtaining_certificate"}),
            Event::EncoderSelected { encoder } => serde_json::json!({
                "event": "encoder_selected", "encoder_selection": profile.encoder.as_str(),
                "encoder": encoder.as_str(), "startup_idr_probe": "passed",
                "hardware_qualification": "not_tested"
            }),
            Event::Listening { address } => serde_json::json!({
                "event": "listening",
                "address": address.to_string(),
                "control": profile.control,
                "controlled_adaptive_capture": profile.adaptive_capture && profile.control,
                "shared_adaptive_capture": profile.adaptive_capture,
                "quality_profile": quality_name(profile.quality),
                "observation_indicator": profile.observation_indicator,
                "directory": profile.directory,
                "encoder_selection": profile.encoder.as_str(),
                "video_fps_limit": profile.video.fps(),
                "encoder_bitrate_target_bps": profile.video.bitrate(),
                "session_lifetime": if !profile.session_lifetime {
                    "unmonitored"
                } else if cfg!(target_os = "macos") {
                    "console_and_sleep_monitored"
                } else {
                    "monitored"
                },
            }),
            Event::MachineLink { url } => serde_json::json!({"event": "machine_link", "url": url}),
            Event::BrowserListening { address, url } => serde_json::json!({
                "event": "browser_listening", "address": address.to_string(),
                "url": url, "transport": "wss", "role": "observe",
                "tcp_head_of_line": true, "session_lifetime": "monitored",
                "observation_indicator": true,
                "encoder_selection": profile.encoder.as_str(),
                "video_fps_limit": profile.video.fps(),
            }),
            Event::FamilyNotServed { ipv6 } => serde_json::json!({
                "event": "family_not_served",
                "family": if *ipv6 { "ipv6" } else { "ipv4" },
            }),
            Event::PeerFinished {
                attempts,
                admitted,
                refused,
                outcome,
            } => serde_json::json!({"event": "peer_finished", "attempts": attempts,
                "admitted": admitted, "refused": refused, "outcome": outcome}),
            Event::ShareEnded { outcome } => {
                serde_json::json!({"event": "share_ended", "outcome": outcome})
            }
            Event::SourceForcedRetirement => {
                serde_json::json!({"event": "source_forced_retirement"})
            }
            Event::CleanupFailed { stage } => {
                serde_json::json!({"event": "cleanup_failed", "stage": stage})
            }
            Event::AwaitingPermission { permission } => serde_json::json!({
                "event": "awaiting_permission",
                "permission": permission.as_str(),
            }),
            Event::Stopped => serde_json::json!({"event": "stopped"}),
        };
        println!("{value}");
    } else {
        match event {
            Event::EncoderSelected { encoder } => println!(
                "frd: automatic hardware selection chose {} after an admitted startup IDR; this backend remains fixed for this run",
                encoder.as_str()
            ),
            Event::ObtainingCertificate => println!(
                "frd: fetching this host's Tailscale HTTPS certificate (a first issuance can take a minute)"
            ),
            Event::MachineLink { url } => println!("frd: machine link: {url}"),
            Event::BrowserListening { address, url } => {
                println!(
                    "frd: view-only browser desktop at {url} (bound {address}); use this certified hostname"
                );
                println!(
                    "frd: separate control/video WSS sockets; video is subject to TCP head-of-line blocking"
                );
                println!(
                    "frd: locking, leaving or suspending the selected login, losing the Stop sharing window, or Ctrl-C ends sharing"
                );
            }
            Event::Listening { address } => {
                let mode = if profile.control {
                    "a first viewer may request remote control under the current approval policy (--input-agent)"
                } else {
                    "view-only"
                };
                println!("frd: sharing this desktop ({mode}) on {address}; Ctrl-C to stop");
                println!(
                    "frd: encoder request: {}; native startup checks remain required for every share; no software fallback",
                    profile.encoder.as_str()
                );
                println!(
                    "frd: video configuration: up to {} fps, encoder target {} bits/s; actual delivery depends on source and transport",
                    profile.video.fps(),
                    profile.video.bitrate()
                );
                if profile.adaptive_capture {
                    println!(
                        "frd: adaptive capture and supported bitrate targets use the host-local {} profile for controlled and shared viewing sessions",
                        quality_name(profile.quality)
                    );
                }
                if profile.directory {
                    println!(
                        "frd: admitted viewers may list this machine and their own untagged tailnet machines (--directory)"
                    );
                }
                if profile.encoder.is_hardware() {
                    println!(
                        "{}",
                        if cfg!(target_os = "macos") {
                            "frd: hardware HEVC (VideoToolbox) from ScreenCaptureKit; selection is not hardware qualification"
                        } else {
                            "frd: experimental hardware HEVC with CPU-staged X11 capture; selection is not hardware qualification"
                        }
                    );
                }
                if profile.observation_indicator {
                    println!(
                        "{}",
                        if cfg!(target_os = "macos") {
                            "frd: the Stop sharing item in the menu bar is required while this run is enabled; losing it ends the run"
                        } else {
                            "frd: the desktop Stop sharing window is required while this run is enabled; closing or losing it ends the run"
                        }
                    );
                }
                if profile.session_lifetime && cfg!(target_os = "macos") {
                    println!(
                        "frd: logout, user switching, sleep or lost console-session evidence ends sharing; \
                         macOS screen-lock detection remains unqualified"
                    );
                } else if profile.session_lifetime && cfg!(windows) {
                    println!(
                        "frd: locking, logging off, switching away from or suspending this \
                         Windows session ends sharing"
                    );
                } else if profile.session_lifetime {
                    println!(
                        "frd: locking, logging out of, switching away from or suspending the \
                         selected logind session ends sharing"
                    );
                } else if cfg!(target_os = "macos") {
                    println!(
                        "frd: warning: locking or logging out of this Mac does NOT end sharing yet"
                    );
                } else {
                    println!(
                        "frd: warning: no --logind-session: locking or logging out of this \
                         desktop does NOT end sharing"
                    );
                }
            }
            Event::FamilyNotServed { ipv6 } => {
                let (family, sysctl) = if *ipv6 {
                    ("IPv6", "net.inet6.ip6")
                } else {
                    ("IPv4", "net.inet.ip")
                };
                println!(
                    "frd: not serving this node's {family} address: the kernel would also accept {family} \
                     packets for it from outside the tunnel ({sysctl}.forwarding is on or \
                     {sysctl}.check_interface is off); viewers connect over the other family"
                );
            }
            Event::PeerFinished { outcome, .. } => println!("frd: peer finished: {outcome}"),
            Event::ShareEnded { outcome } => println!("frd: share ended: {outcome}"),
            Event::SourceForcedRetirement => {
                println!("frd: source cleanup exceeded its deadline; forced retirement confirmed");
            }
            Event::CleanupFailed { stage } => eprintln!("frd: cleanup failed: {stage}"),
            Event::AwaitingPermission { permission } => println!(
                "frd: waiting for macOS {name} permission: at this Mac, allow frd in System \
                 Settings > Privacy & Security > {name}; sharing starts by itself once it \
                 is allowed",
                name = permission.settings_name()
            ),
            Event::Stopped => println!("frd: stopped"),
        }
    }
}

#[cfg(host_stack)]
type SelectedDesktop = (
    String,
    Option<PathBuf>,
    Option<frd::broker::virtual_display::VirtualDisplayInstance>,
);

/// The X11 display to share: a private cookie-authenticated Xvfb for
/// `--headless`, otherwise `--display` or the inherited DISPLAY/XAUTHORITY.
#[cfg(target_os = "linux")]
fn select_desktop(
    options: &frd::host_policy::options::RunOptions,
    json: bool,
) -> Result<SelectedDesktop, ExitCode> {
    use frd::broker::virtual_display::{VirtualDisplayConfig, VirtualDisplayManager};
    if options.headless {
        return match VirtualDisplayManager::start(&VirtualDisplayConfig {
            enabled: true,
            ..VirtualDisplayConfig::default()
        }) {
            Ok(instance) => Ok((
                instance.display.clone(),
                instance.xauthority.clone(),
                Some(instance),
            )),
            Err(error) => Err(run_refusal(
                json,
                "virtual_display_failed",
                &error.to_string(),
                1,
            )),
        };
    }
    match options
        .display
        .clone()
        .or_else(|| std::env::var("DISPLAY").ok())
    {
        Some(display) => Ok((
            display,
            std::env::var_os("XAUTHORITY").map(PathBuf::from),
            None,
        )),
        None => Err(run_refusal(
            json,
            "no_display",
            "no X11 display to share: set DISPLAY, pass --display, or use --headless",
            2,
        )),
    }
}

// One linear, ordered refusal sequence (each typed refusal before any I/O it
// guards), then the run; splitting it would hide that order.
#[cfg(host_stack)]
#[allow(clippy::too_many_lines)]
fn execute_run(args: &[String], json: bool) -> ExitCode {
    use frd::host_policy::{Sharing, options::RunOptions};
    use frd::host_run::{self, Event, Options, Reporter};
    use std::sync::Arc;

    let options = match RunOptions::parse(args) {
        Ok(options) => options,
        Err(error) => return local_policy::refusal(error, json),
    };
    let video = match options.video_profile() {
        Ok(video) => video,
        Err(error) => return local_policy::refusal(error, json),
    };
    let quality = match options.quality_profile() {
        Ok(quality) => quality,
        Err(error) => return local_policy::refusal(error, json),
    };
    let effective = match options.resolve() {
        Ok(effective) => effective,
        Err(error) => return local_policy::refusal(error, json),
    };
    if let Some((code, detail)) = options.browser_refusal(
        effective.approval,
        frd::broker::browser_assets::BrowserAssets::bundled(),
    ) {
        return run_refusal(json, code, detail, 2);
    }
    // Tailscale first: without it nothing else matters (exit 1 = runtime refusal).
    #[cfg(target_os = "linux")]
    {
        let tailscale = options
            .socket
            .clone()
            .unwrap_or_else(|| PathBuf::from("/var/run/tailscale/tailscaled.sock"));
        if !tailscale.exists() {
            return run_refusal(
                json,
                "tailscale_unavailable",
                "the installed Tailscale LocalAPI socket is missing; start tailscaled",
                1,
            );
        }
    }
    // macOS: an explicit --socket (the open-source tailscaled) must exist, as
    // on Linux. Without one, fr-tailnet reads the standalone app's endpoint,
    // or while it has published none `/var/run/tailscaled.socket`, at startup.
    #[cfg(target_os = "macos")]
    if options
        .socket
        .as_ref()
        .is_some_and(|socket| !socket.exists())
    {
        return run_refusal(
            json,
            "tailscale_unavailable",
            "the --socket Tailscale LocalAPI socket is missing; start tailscaled",
            1,
        );
    }
    #[cfg(target_os = "macos")]
    if let Err(code) = macos_run::supported(&options, effective.approval, json) {
        return code;
    }
    #[cfg(windows)]
    if let Err(code) = windows_run::supported(&options, effective.approval, json) {
        return code;
    }
    let local_ui = match desktop_approval::configuration(&options, effective.approval) {
        Ok(configuration) => configuration,
        Err(detail) => return run_refusal(json, "local_approval_unavailable", detail, 2),
    };
    let encoder = match options.selected_encoder() {
        Ok(Some(encoder)) => encoder,
        Ok(None) => {
            return run_refusal(
                json,
                "hardware_hevc_unavailable",
                "choose an encoder explicitly: --encoder auto probes NVENC then VAAPI; \
                 --encoder nvenc or --encoder vaapi attempts only that hardware backend; \
                 --software-explicit / --encoder software selects the CPU developer profile; \
                 software is never an automatic fallback",
                2,
            );
        }
        Err(error) => return local_policy::refusal(error, json),
    };
    if options.clipboard && options.input_agent.is_none() && !options.control {
        return run_refusal(
            json,
            "clipboard_requires_input_agent",
            "--clipboard shares the controller's clipboard for the life of its input lease; \
             it needs --input-agent, or --control on Windows (a view-only share never \
             exposes the clipboard)",
            2,
        );
    }
    if (options.files.is_some() || options.sync_destination.is_some())
        && options.input_agent.is_none()
        && !options.control
    {
        return run_refusal(
            json,
            "files_requires_input_agent",
            "--files receives the controller's explicit sends for the life of its input lease; \
             it needs --input-agent, or --control on Windows (a view-only share never \
             receives files)",
            2,
        );
    }
    let files = match files(&options, json) {
        Ok(files) => files,
        Err(code) => return code,
    };
    let file_send = match send(&options, json) {
        Ok(selection) => selection,
        Err(code) => return code,
    };
    if let (Some(source), Some(destination)) = (file_send.as_ref(), files.as_ref())
        && source.check_destination(destination).is_err()
    {
        return run_refusal(
            json,
            "files_sync_roots_conflict",
            "Choose different folder job IDs and disjoint private source and destination \
             roots; neither root may contain the other. No connection was started.",
            2,
        );
    }
    // Keep the Xvfb owner alive for the whole run; dropping it stops the server
    // and removes its private cookie.
    let (display, xauthority, headless) = match select_desktop(&options, json) {
        Ok(selected) => selected,
        Err(code) => return code,
    };
    let worker = options.worker.clone().or_else(|| {
        std::env::current_exe().ok().and_then(|exe| {
            exe.parent()
                .map(|dir| dir.join(format!("fr-media-worker{}", std::env::consts::EXE_SUFFIX)))
        })
    });
    let Some(worker) = worker.filter(|path| path.is_absolute() && path.is_file()) else {
        return run_refusal(
            json,
            "worker_unavailable",
            if cfg!(target_os = "macos") {
                "fr-media-worker not found; build fr-native with --features macos-media and pass \
                 --worker /absolute/path/fr-media-worker"
            } else if cfg!(windows) {
                "fr-media-worker.exe not found; build fr-native with --features windows-host-media \
                 and install it beside frd.exe or pass --worker C:\\absolute\\path\\fr-media-worker.exe"
            } else {
                "fr-media-worker not found; build fr-native with --features linux-displays (host display discovery; implies linux-media) and pass \
                 --worker /absolute/path/fr-media-worker"
            },
            2,
        );
    };
    let input_agent = match input_agent(&options, json) {
        Ok(agent) => agent,
        Err(code) => return code,
    };
    let audio = match audio(&options, json) {
        Ok(audio) => audio,
        Err(code) => return code,
    };
    let microphone = match microphone(&options, json) {
        Ok(microphone) => microphone,
        Err(code) => return code,
    };
    let session_monitor = match session_monitor(&options, &display, json) {
        Ok(monitor) => monitor,
        Err(code) => return code,
    };
    #[cfg(target_os = "macos")]
    let observation_indicator = match macos_run::observation_indicator(&options, json) {
        Ok(image) => Some(image),
        Err(code) => return code,
    };
    #[cfg(target_os = "linux")]
    let observation_indicator = options.observation_indicator.clone();
    // Windows always shows the Stop sharing window, drawn by frd itself (no
    // image: the path is unused). Naming a helper is refused there.
    #[cfg(windows)]
    let observation_indicator: Option<PathBuf> = Some(PathBuf::new());
    // Only the Unix --send-control owner below changes it.
    #[cfg_attr(windows, allow(unused_mut))]
    let mut run_options = Options {
        socket: options.socket.clone(),
        port: effective.port,
        // macOS and Windows: empty selects the tunnel (utun, Wintun) that
        // holds the node's addresses.
        interface: options.interface.clone().unwrap_or_else(|| {
            if cfg!(any(target_os = "macos", windows)) {
                String::new()
            } else {
                "tailscale0".into()
            }
        }),
        worker,
        display,
        xauthority,
        trust_roots: options
            .trust_roots
            .clone()
            .unwrap_or_else(|| PathBuf::from(fr_tailnet::trust::SYSTEM_BUNDLE)),
        sharing: match effective.sharing {
            Sharing::OwnUser => fr_tailnet::Scope::OwnUser,
            Sharing::Tailnet => fr_tailnet::Scope::Tailnet,
        },
        fps: video.fps(),
        bitrate: video.bitrate(),
        ingress_tools: None,
        once: options.once,
        handle_signals: true,
        input_agent,
        adaptive_capture: options.adaptive_capture,
        clipboard: options.clipboard,
        audio,
        microphone,
        files,
        file_send,
        directory: options.directory,
        session_monitor,
    };
    let profile = Profile {
        control: run_options.input_agent.is_some(),
        adaptive_capture: run_options.adaptive_capture,
        quality,
        session_lifetime: run_options.session_monitor.is_some(),
        observation_indicator: observation_indicator.is_some(),
        directory: run_options.directory,
        encoder,
        video,
    };
    let report: Reporter = Arc::new(move |event: Event| print_event(json, profile, &event));
    let stop = Arc::new(host_run::StopHandle::default());
    // Watch the SAME path resolved at startup. Only explicitly supplied flags
    // are overrides: copying saved effective values here would freeze them and
    // defeat later approval/scope changes. Every revision still fences old grants.
    let policy = run_policy(&options, effective);
    // This optional endpoint never grants file/control authority. It is opened
    // after local configuration is valid, and the intake becomes ready only
    // after the original controlled download attachment has completed.
    #[cfg(unix)]
    let file_owner = match options.send_control.as_deref() {
        Some(target) => match file_commands_host::open(target, json) {
            Ok((selection, owner)) => {
                run_options.file_send = Some(selection);
                Some(owner)
            }
            Err(code) => return code,
        },
        None => None,
    };
    let result = if let Some(port) = options.browser_port {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            match observation_indicator.as_deref() {
                Some(image) => match local_ui.as_ref() {
                    Some(approval) => {
                        frd::host_indicator::run_browser_with_desktop_approval_and_quality(
                            &run_options,
                            port,
                            &report,
                            &stop,
                            policy,
                            image,
                            encoder,
                            approval,
                            quality,
                        )
                    }
                    None => frd::host_indicator::run_browser_with_quality(
                        &run_options,
                        port,
                        &report,
                        &stop,
                        policy,
                        image,
                        encoder,
                        quality,
                    ),
                }
                .map_err(|error| (error.code(), error.to_string())),
                None => Err((
                    "browser_indicator_required",
                    "A visible Stop sharing surface is required.".to_owned(),
                )),
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = port;
            Err((
                "browser_host_unsupported",
                "The browser desktop requires a Linux X11 or macOS host.".to_owned(),
            ))
        }
    } else {
        match (local_ui.as_ref(), observation_indicator.as_deref()) {
            (Some(approval), Some(image)) => {
                frd::host_indicator::run_with_desktop_approval_and_quality(
                    &run_options,
                    &report,
                    &stop,
                    policy,
                    image,
                    encoder,
                    approval,
                    quality,
                )
                .map_err(|error| (error.code(), error.to_string()))
            }
            (Some(approval), None) => host_run::run_with_desktop_approval_and_quality(
                &run_options,
                &report,
                &stop,
                policy,
                encoder,
                approval,
                quality,
            )
            .map_err(|error| (error.code(), error.to_string())),
            (None, Some(image)) => frd::host_indicator::run_with_policy_encoder_and_quality(
                &run_options,
                &report,
                &stop,
                policy,
                image,
                encoder,
                quality,
            )
            .map_err(|error| (error.code(), error.to_string())),
            (None, None) => host_run::run_with_policy_encoder_and_quality(
                &run_options,
                &report,
                &stop,
                policy,
                encoder,
                quality,
            )
            .map_err(|error| (error.code(), error.to_string())),
        }
    };
    #[cfg(unix)]
    let files_cleaned = file_commands_host::finish(file_owner.as_ref());
    // `RunOptions::parse` refuses --send-control here: no file owner exists.
    #[cfg(windows)]
    let files_cleaned = true;
    drop(headless);
    match result {
        Ok(()) if files_cleaned => ExitCode::SUCCESS,
        Ok(()) => run_refusal(
            json,
            "cleanup_incomplete",
            "the original local file-command worker has not exited after its intake was fenced",
            1,
        ),
        Err((code, detail)) => run_refusal(json, code, &detail, 1),
    }
}

/// The optional session-lifetime selection: explicit and local (plan 2.2), never
/// derived from the environment, validated before any network I/O. The
/// read-only monitor image defaults next to frd.
#[cfg(target_os = "linux")]
fn session_monitor(
    options: &frd::host_policy::options::RunOptions,
    display: &str,
    json: bool,
) -> Result<Option<frd::session_monitor::Configuration>, ExitCode> {
    use frd::session_monitor::{Configuration, Selection};
    let Some(session) = &options.logind_session else {
        return Ok(None);
    };
    let image = options.session_monitor.clone().or_else(|| {
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|dir| dir.join("fr-session-monitor")))
    });
    let Some(image) = image.filter(|path| path.is_absolute() && path.is_file()) else {
        return Err(run_refusal(
            json,
            "session_monitor_unavailable",
            "fr-session-monitor not found; build fr-native with --features \
             linux-session-monitor and pass --session-monitor /absolute/path/fr-session-monitor",
            2,
        ));
    };
    let selection = Selection {
        platform: frd::session_monitor::protocol::Platform::Linux,
        session: session.clone(),
        uid: rustix::process::geteuid().as_raw(),
        seat: options
            .logind_seat
            .clone()
            .unwrap_or_else(|| "seat0".to_owned()),
        display: display.to_owned(),
    };
    if selection.validate().is_err() {
        return Err(run_refusal(
            json,
            "invalid_session_selection",
            "--logind-session and --logind-seat take logind names ([A-Za-z0-9_-], at most 64 \
             bytes) and the shared display must be a local :N display",
            2,
        ));
    }
    Ok(Some(Configuration { image, selection }))
}

/// The optional control opt-in: an installed absolute `fr-input-agent`, or
/// on Windows (`--control`) frd's own image, which injects input itself.
#[cfg(host_stack)]
fn input_agent(
    options: &frd::host_policy::options::RunOptions,
    json: bool,
) -> Result<Option<PathBuf>, ExitCode> {
    if options.control {
        return std::env::current_exe().map(Some).map_err(|_| {
            run_refusal(
                json,
                "input_agent_unavailable",
                "--control: frd could not resolve its own executable",
                2,
            )
        });
    }
    match &options.input_agent {
        Some(agent) if !(agent.is_absolute() && agent.is_file()) => Err(run_refusal(
            json,
            "input_agent_unavailable",
            "--input-agent must name the absolute path of an installed fr-input-agent (build \
             fr-native with --features linux-input); omit it to share view-only",
            2,
        )),
        agent => Ok(agent.clone()),
    }
}

/// Pin only the operator's explicit sources before desktop or network startup.
#[cfg(host_stack)]
fn send(
    options: &frd::host_policy::options::RunOptions,
    json: bool,
) -> Result<Option<frd::native_files::HostSelection>, ExitCode> {
    if let Some(source) = &options.sync_source {
        let job = options.sync_job.ok_or_else(|| {
            run_refusal(
                json,
                "files_sync_config_invalid",
                "A folder source requires its explicit nonzero --sync-job ID.",
                2,
            )
        })?;
        return frd::native_files::HostSelection::sync_mode(source, job, options.sync_job_mode)
            .map(Some)
            .map_err(|_| run_refusal(
                json,
                "files_sync_source_invalid",
                "Choose an existing private local directory and a nonzero folder job ID. No sync source or connection was started.",
                2,
            ));
    }
    if options.send.is_empty() {
        return Ok(None);
    }
    frd::native_files::HostSelection::select(&options.send)
        .map(Some)
        .map_err(|refusal| {
            run_refusal(
                json,
                refusal.reason.code(),
                &format!(
                    "host file selection {} was refused; select {}",
                    refusal.index + 1,
                    if cfg!(windows) {
                        "an existing absolute regular file on an ordinary local drive"
                    } else {
                        "an existing absolute regular file or portable directory root"
                    }
                ),
                2,
            )
        })
}

/// The optional drop directory: validated by type and pinned by descriptor
/// before any display, worker or network I/O. The refusal names no path.
#[cfg(host_stack)]
fn files(
    options: &frd::host_policy::options::RunOptions,
    json: bool,
) -> Result<Option<frd::native_files::Directory>, ExitCode> {
    use frd::native_files::DirectoryRefusal;
    options.open_files().map_err(|refusal| {
        let detail = match refusal {
            DirectoryRefusal::Relative if cfg!(windows) => {
                "--files needs an ordinary absolute local drive directory path"
            }
            DirectoryRefusal::Relative => "--files needs an absolute directory path",
            DirectoryRefusal::Missing => "--files names no existing directory; create it first",
            DirectoryRefusal::NotDirectory => "--files names something that is not a directory",
            DirectoryRefusal::Symlink => {
                "--files must be reached without symbolic links (the directory or a parent is one)"
            }
            DirectoryRefusal::NotOwned => "--files must be owned by the user running frd",
            DirectoryRefusal::WritableByOthers => {
                "--files must not be group- or other-writable (chmod go-w)"
            }
            DirectoryRefusal::Unsafe => {
                "--files must be owned by this user, deny other-user writes in its DACL, \
                 and be reached without reparse points"
            }
            DirectoryRefusal::Limits => {
                "--files-max-session-bytes must be at least --files-max-file-bytes"
            }
            DirectoryRefusal::Unavailable => "--files could not be opened as a private directory",
        };
        run_refusal(json, refusal.code(), detail, 2)
    })
}

/// Independent local microphone approval. Installation paths are resolved
/// beside frd, never from a peer, PATH search or an on-demand download.
#[cfg(target_os = "linux")]
fn microphone(
    options: &frd::host_policy::options::RunOptions,
    json: bool,
) -> Result<Option<frd::host_run::MicrophoneOptions>, ExitCode> {
    if !options.microphone {
        return Ok(None);
    }
    let server = options.microphone_server.clone().or_else(|| {
        std::env::var_os("XDG_RUNTIME_DIR").map(|dir| PathBuf::from(dir).join("pipewire-0"))
    });
    let Some(server) = server.filter(|p| p.is_absolute() && p.exists()) else {
        return Err(run_refusal(
            json,
            "microphone_endpoint_unavailable",
            "--microphone needs the local PipeWire socket: pass --microphone-server /absolute/path/pipewire-0 or set XDG_RUNTIME_DIR.",
            2,
        ));
    };
    let directory = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(std::path::Path::to_path_buf));
    let Some(directory) = directory else {
        return Err(run_refusal(
            json,
            "microphone_workers_unavailable",
            "Cannot locate the installed microphone workers beside frd.",
            2,
        ));
    };
    let device = directory.join("fr-microphone-worker");
    let codec = directory.join("fr-opus-worker");
    let indicator = directory.join("fr-observation-indicator");
    if [&device, &codec, &indicator]
        .into_iter()
        .any(|p| !p.is_absolute() || !p.is_file())
    {
        return Err(run_refusal(
            json,
            "microphone_workers_unavailable",
            "--microphone requires matching fr-microphone-worker, fr-opus-worker and fr-observation-indicator installed beside frd; build fr-native with linux-microphone-playout,linux-input. No device or codec fallback is selected.",
            2,
        ));
    }
    Ok(Some(frd::host_run::MicrophoneOptions {
        server,
        device,
        codec,
        indicator,
    }))
}

/// The optional LOCAL playback-audio enable. The server socket is local
/// configuration (flag, then `PULSE_SERVER`, then the user runtime dir); a
/// missing socket is a typed refusal before anything is bound.
#[cfg(target_os = "linux")]
fn audio(
    options: &frd::host_policy::options::RunOptions,
    json: bool,
) -> Result<Option<frd::host_run::AudioOptions>, ExitCode> {
    if options.audio_endpoint_wide {
        return Err(run_refusal(
            json,
            "audio_source_unsupported",
            "--audio-endpoint-wide is a Windows-only playback scope; Linux --audio uses the explicitly selected PulseAudio monitor",
            2,
        ));
    }
    if !options.audio {
        return Ok(None);
    }
    let server = options.audio_server.clone().or_else(|| {
        std::env::var("PULSE_SERVER")
            .ok()
            .map(|v| PathBuf::from(v.strip_prefix("unix:").unwrap_or(&v)))
            .or_else(|| {
                std::env::var_os("XDG_RUNTIME_DIR")
                    .map(|dir| PathBuf::from(dir).join("pulse").join("native"))
            })
    });
    let Some(server) = server.filter(|p| p.is_absolute() && p.exists()) else {
        return Err(run_refusal(
            json,
            "audio_server_unavailable",
            "--audio needs the local PulseAudio server socket: pass --audio-server \
             /absolute/path/native (or set PULSE_SERVER / XDG_RUNTIME_DIR); omit --audio \
             to share without audio",
            2,
        ));
    };
    Ok(Some(frd::host_run::AudioOptions::Pulse {
        server,
        sink: options.audio_sink.clone(),
    }))
}

#[cfg(not(host_stack))]
fn execute_run(_args: &[String], json: bool) -> ExitCode {
    if json {
        println!(
            "{{\"outcome\":\"refusal\",\"code\":\"platform_unavailable\",\"detail\":\"frd host runtime is currently supported on Linux.\"}}"
        );
    } else {
        eprintln!("Refusal: frd host runtime is currently supported on Linux.");
    }
    ExitCode::from(2)
}

#[cfg(host_stack)]
fn run_policy(
    options: &frd::host_policy::options::RunOptions,
    effective: frd::host_policy::options::Effective,
) -> frd::host_run::policy::Configuration {
    frd::host_run::policy::Configuration {
        path: effective.policy_path,
        // Only explicit process flags are overrides. Projecting the resolved
        // snapshot here would freeze saved values and defeat later changes.
        approval: options.approval,
        sharing: options.sharing,
    }
}

#[cfg(all(test, target_os = "linux"))]
mod run_policy_tests {
    use super::run_policy;
    use frd::host_policy::{
        Approval, Policy, Sharing,
        options::{Effective, RunOptions},
    };
    use std::path::PathBuf;

    #[test]
    fn live_host_uses_the_original_resolved_path_and_only_explicit_overrides() {
        for approval in [None, Some(Approval::None), Some(Approval::Local)] {
            for sharing in [None, Some(Sharing::OwnUser), Some(Sharing::Tailnet)] {
                let saved = Policy {
                    approval_mode: Approval::Local,
                    sharing_scope: Sharing::Tailnet,
                    ..Policy::default()
                };
                let effective = Effective {
                    policy_path: PathBuf::from("/resolved/policy.json"),
                    saved,
                    approval: approval.unwrap_or(saved.approval_mode),
                    sharing: sharing.unwrap_or(saved.sharing_scope),
                    port: 8443,
                };
                let options = RunOptions {
                    config: Some(PathBuf::from("/different/policy.json")),
                    approval,
                    sharing,
                    ..RunOptions::default()
                };
                let configuration = run_policy(&options, effective);
                assert_eq!(configuration.path, PathBuf::from("/resolved/policy.json"));
                assert_eq!(configuration.approval, approval);
                assert_eq!(configuration.sharing, sharing);
            }
        }
    }
}
