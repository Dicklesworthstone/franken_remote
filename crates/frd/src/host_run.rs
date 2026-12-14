//! `frd run`: the installed desktop host service. Composes the existing protected
//! listener, installed-tailnet admission and native desktop driver; nothing here
//! adds a transport, runtime, task or authority path. Each loop iteration owns one
//! OS-share lifetime (capacity-one networking) and is torn down before the next.
//! A viewer leaving, before or after its share is up, is a reported peer outcome
//! that ends only that share; only host faults count toward stopping the service.
//!
//! Profile limits, stated rather than faked: observation only unless the
//! operator passes an input agent (then a first viewer may take the exclusive
//! controlled share, unattended by that choice, with the child's mandatory
//! indicator). An explicitly configured desktop UI can require one-use
//! local consent before any observation; legacy callers refuse that mode. Encoder selection is explicit local policy; legacy entry
//! points retain software, and hardware never silently falls back. The
//! controller's text clipboard follows its lease when enabled (`clipboard`,
//! requires the input agent). The CLI enables it by default for control hosts,
//! with `--no-clipboard` and a separate local privacy switch at either end.
//! So is the controller's drop directory (`files`, requires the input agent):
//! explicit viewer-to-host file sends land there only under the live lease.
use fr_wire::sync_job_state::JobMode;
pub mod approval;
pub mod audio;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod browser;
pub mod encoder;
mod machine_link;
pub mod microphone;
pub use encoder::{Encoder, Selection as EncoderSelection};
pub mod policy;
pub mod video;
pub use audio::AudioOptions;
pub use microphone::MicrophoneOptions;

use crate::{
    input_agent::Seat,
    input_process::{self, ProcessLaunch},
    input_watchdog::StopReason,
    media::{ObservationControl, host_now},
    native_connection::host::{
        LinuxError, LinuxServer, Request, Server,
        desktop::{Connections, End, PeerResult},
        serial,
    },
    session_agent::{
        ApprovalMode, PermissionKind, PermissionStatus, PlatformKind, SessionAgent,
        source::{
            desktop::{ControlProfile, LocalAction, dispatch},
            prepare::Setup,
        },
    },
    session_monitor::{self, Monitor, Status as Lifetime},
    session_startup::{
        Configuration, host_offer_with_download, host_offer_with_duplex, host_offer_with_files,
        shared_viewers, with_line_scroll, with_quality_decisions, with_receiver_metrics,
    },
    worker::{Deadline, EncoderProbe, Launch, Retirement},
};
use asupersync::{
    cx::Cx,
    net::quic_core::ConnectionId,
    runtime::RuntimeBuilder,
    signal::{SignalKind, signal},
    types::{Budget, CancelKind},
};
use fr_core::{
    authority::{AuthorityPolicy, SessionAuthority},
    ids::{CodecConfigurationGeneration, HostBootId, OsSessionId, RemoteSessionId},
    input::{DesktopPoint, InputBounds},
    input_submission::{Capabilities, Capability, PlatformError},
    limits::ProtocolLimits,
};
use fr_media::{
    delivery::SharedFramePool,
    quality::WorkstationProfile,
    worker::{Configuration as Codec, Role as WorkerRole},
};
use fr_tailnet::{CertificatePolicy, GrantPolicy, LocalApi, Scope, ingress, trust::TrustError};
use fr_transport::native_accept;
use fr_wire::{
    display::{Catalog, Select},
    negotiation::{ControlBinding, Offer},
};
use std::{
    fmt,
    future::{Future, poll_fn},
    net::SocketAddr,
    path::{Path, PathBuf},
    pin::pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    task::{Poll, Waker},
    time::Duration,
};

/// Local operator choices; nothing here is peer-selectable.
#[allow(clippy::struct_excessive_bools)] // Independent local enables, not session state.
#[derive(Debug, Clone)]
pub struct Options {
    pub socket: Option<PathBuf>,
    pub port: u16,
    pub interface: String,
    pub worker: PathBuf,
    pub display: String,
    pub xauthority: Option<PathBuf>,
    pub trust_roots: PathBuf,
    pub sharing: Scope,
    pub fps: u16,
    pub bitrate: u32,
    /// Measured raw-capture pacing for controlled and shared observation sessions.
    /// This local choice changes capture admission, never codec configuration.
    pub adaptive_capture: bool,
    /// Replacement nft/ip executables (root-owned); `None` uses /usr/sbin.
    pub ingress_tools: Option<(PathBuf, PathBuf)>,
    /// Serve one OS-share lifetime, then stop (tests and one-shot sharing).
    pub once: bool,
    pub handle_signals: bool,
    /// Absolute `fr-input-agent` image. `None` keeps the host observation-only;
    /// `Some` lets a first viewer take the exclusive controlled share.
    pub input_agent: Option<PathBuf>,
    /// Let that controller's text clipboard follow its lease, through the
    /// input agent image's per-lane `--clipboard` child. Requires `input_agent`.
    pub clipboard: bool,
    /// `--audio`: local playback-audio enable. `None` keeps audio off and the
    /// capability unoffered.
    pub audio: Option<AudioOptions>,
    /// Independent host microphone enable; every original controller requires
    /// its own live privacy surface and explicit client talk.
    pub microphone: Option<MicrophoneOptions>,
    /// `--files DIR`: the operator's pinned, validated drop directory for the
    /// controller's explicit sends. Requires `input_agent`. `None` keeps the
    /// file capabilities unoffered (a controller asking gets typed absence).
    pub files: Option<crate::native_files::Directory>,
    /// One explicit host selection, shared by clones but consumed only once.
    pub file_send: Option<crate::native_files::HostSelection>,
    /// `--directory`: answer an admitted viewer's tailnet directory request
    /// (this host and that viewer's own untagged machines, read from the
    /// installed daemon). Off by default; grants nothing, starts no capture.
    pub directory: bool,
    /// The operator's selected local session and its read-only monitor image.
    /// `Some`: fresh native evidence is required before binding, and logout,
    /// switch, suspend or lost evidence ends every share and the run with a
    /// typed cause. Linux additionally consumes the selected logind lock hint;
    /// macOS console/sleep evidence does not establish screen-lock state.
    /// No original grant automatically resumes. `None`: the session lifetime
    /// is not observed on Linux; the operator is told that locking does not end
    /// sharing. macOS requires its same-user inherited login selection even
    /// when this API is called without the CLI.
    pub session_monitor: Option<session_monitor::Configuration>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Runtime,
    Entropy,
    Configuration,
    MicrophoneCapabilities,
    Cleanup(&'static str),
    Policy(crate::host_policy::live::Error),
    LocalApprovalUnavailable,
    Trust(TrustError),
    Tailnet(fr_tailnet::Error),
    Ingress(ingress::Error),
    Listener(Box<LinuxError>),
    Desktop(dispatch::Error),
    /// Repeated checked layout changes exhausted the independent restart
    /// budget; an unstable display cannot reconfigure workers indefinitely.
    GeometryUnstable,
    NoTailnetAddress,
    /// The opted-in HTTPS/WSS listener failed at a bounded transport stage.
    BrowserTransport(&'static str),
    /// The session monitor never produced fresh evidence; nothing was bound.
    SessionMonitor(session_monitor::Error),
    /// The selected session's evidence ended (lock, logout, switch, suspend,
    /// or lost evidence); every share was ended first.
    SessionEnded(session_monitor::Error),
    /// `--input-agent`: the startup probe of the local executor failed
    /// (missing image, display refused, no `XTest`, timeout). Nothing was bound.
    InputAgentUnavailable(PlatformError),
    /// `--input-agent`: the local executor cannot perform an operation control
    /// needs on this display (named). Nothing was bound; observation-only
    /// sharing needs no input agent.
    ControlCapabilityMissing(Capability),
    /// `--encoder nvenc|vaapi`: the startup probe could not open the selected
    /// encoder at this display's size, or its first IDR was not admitted.
    /// Details retain bounded probe reasons. Nothing was bound and software
    /// is never substituted for a hardware request.
    EncoderUnavailable(String),
    /// Text/Motion ordering requires the explicit local adaptation enable.
    QualityRequiresAdaptiveCapture,
    /// The selected backend cannot apply the paired bitrate transaction.
    QualityBackendUnavailable(Encoder),
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::QualityRequiresAdaptiveCapture => {
                f.write_str("frd-run: --quality requires --adaptive-capture")
            }
            Self::QualityBackendUnavailable(encoder) => write!(
                f,
                "frd-run: text/motion quality needs native bitrate adaptation; {} does not support rate-capture transactions",
                encoder.as_str()
            ),
            _ => write!(f, "frd-run: {self:?}"),
        }
    }
}
impl std::error::Error for Error {}
impl Error {
    /// Stable machine-readable refusal code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Runtime => "runtime_unavailable",
            Self::BrowserTransport(_) => "browser_transport_unavailable",
            Self::Entropy => "entropy_unavailable",
            Self::Configuration => "invalid_configuration",
            Self::MicrophoneCapabilities => "microphone_capability_limit",
            Self::Cleanup(_) => "cleanup_incomplete",
            Self::Policy(_) => "host_policy_unavailable",
            Self::LocalApprovalUnavailable => "local_approval_unavailable",
            Self::Trust(_) => "trust_roots_unavailable",
            Self::Tailnet(fr_tailnet::Error::LocalApiDenied) => "tailscale_permission_denied",
            Self::Tailnet(_) => "tailscale_unavailable",
            // `ingress_unenforced` / `ingress_helper_unavailable`; the Debug
            // detail carries the specific (typed helper) reason.
            Self::Ingress(error) => error.refusal_code(),
            Self::Listener(error) => match **error {
                LinuxError::Ingress(error) => error.refusal_code(),
                _ => "listener_failed",
            },
            Self::Desktop(error) if error.is_geometry_changed() => "display_geometry_changed",
            Self::Desktop(_) => "desktop_failed",
            Self::GeometryUnstable => "display_geometry_unstable",
            Self::NoTailnetAddress => "no_tailnet_addresses",
            Self::SessionMonitor(_) => "session_monitor_unavailable",
            Self::SessionEnded(cause) => session_ended_code(*cause),
            Self::InputAgentUnavailable(_) => "input_agent_unavailable",
            Self::ControlCapabilityMissing(_) => "control_capability_missing",
            Self::EncoderUnavailable(_) => "encoder_unavailable",
            Self::QualityRequiresAdaptiveCapture => "quality_requires_adaptive_capture",
            Self::QualityBackendUnavailable(_) => "quality_bitrate_backend_unavailable",
        }
    }
    /// The macOS privacy permission this startup refusal reports missing: the
    /// input agent's probe refuses `Permission` without Accessibility, and the
    /// capture worker's probe answers `screen_recording_not_granted`
    /// (fr-native `media_worker/macos.rs`) without Screen Recording.
    fn missing_permission(&self) -> Option<Permission> {
        match self {
            Self::InputAgentUnavailable(PlatformError::Permission) => {
                Some(Permission::Accessibility)
            }
            Self::EncoderUnavailable(reasons)
                if reasons == "videotoolbox=screen_recording_not_granted" =>
            {
                Some(Permission::ScreenRecording)
            }
            _ => None,
        }
    }
}

/// A macOS privacy permission that only the person at the Mac can allow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Permission {
    /// Capture: System Settings > Privacy & Security > Screen Recording.
    ScreenRecording,
    /// Control (`--input-agent`): ... > Accessibility.
    Accessibility,
}
impl Permission {
    /// Stable machine-readable name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ScreenRecording => "screen_recording",
            Self::Accessibility => "accessibility",
        }
    }
    /// Its name under System Settings > Privacy & Security.
    #[must_use]
    pub const fn settings_name(self) -> &'static str {
        match self {
            Self::ScreenRecording => "Screen Recording",
            Self::Accessibility => "Accessibility",
        }
    }
}

/// What a controlled share's lease reports when the selected session stops,
/// as the logind input agents do: a lock or a suspend SUSPENDS the session
/// (`host_session_suspended` on the controller); a logout, switch, identity
/// change or lost evidence ends its authority (`host_session_ended`).
fn session_stop_reason(cause: session_monitor::Error) -> StopReason {
    use session_monitor::{Error as E, State};
    match cause {
        E::Native(State::Locked | State::Suspending) => StopReason::Suspended,
        _ => StopReason::AuthorityEnded,
    }
}

/// Specific causes only where the native evidence names one; everything else
/// (expiry, a dead or misbehaving monitor) is lost evidence, never "locked".
fn session_ended_code(cause: session_monitor::Error) -> &'static str {
    use session_monitor::{Error as E, State};
    match cause {
        E::Native(State::Locked) => "session_locked",
        E::Native(State::Inactive) => "session_inactive",
        E::Native(State::Suspending) => "session_suspending",
        E::Native(State::SessionUnavailable) => "session_ended",
        E::Native(State::IdentityChanged) => "session_identity_changed",
        _ => "session_evidence_lost",
    }
}

/// Progress for the operator; carries no peer names, addresses or content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Fetching this node's Tailscale HTTPS certificate; a first issuance can
    /// take a minute (it is published in Certificate Transparency logs).
    ObtainingCertificate,
    /// An explicit automatic request resolved through a real startup probe.
    /// Every share retains this concrete backend; it is not qualification.
    EncoderSelected {
        encoder: Encoder,
    },
    Listening {
        address: SocketAddr,
    },
    /// A copyable destination from this host's certified identity and protected native listeners.
    MachineLink {
        url: String,
    },
    /// An explicitly selected view-only browser listener, with its certified URL.
    BrowserListening {
        address: SocketAddr,
        url: String,
    },
    /// This node's IPv4 or IPv6 address is not served: the kernel would also
    /// deliver packets for it that did not arrive through the tunnel (macOS
    /// with that family's forwarding on or its strong-host check off).
    FamilyNotServed {
        ipv6: bool,
    },
    /// One peer attempt ended, with the share's listener counters. Idle accept
    /// windows that saw no Initial packet are not reported.
    PeerFinished {
        attempts: u64,
        admitted: u64,
        refused: u64,
        outcome: String,
    },
    ShareEnded {
        outcome: String,
    },
    /// The source's bounded reap expired, but its original launch custody
    /// subsequently collected the exact child exit. A new share may proceed
    /// only after the remaining cleanup stages also succeed.
    SourceForcedRetirement,
    CleanupFailed {
        stage: &'static str,
    },
    /// A macOS permission this host needs is not allowed yet (macOS showed
    /// its prompt at the Mac). The host re-checks until it is allowed or the
    /// host is stopped, instead of exiting; nothing is bound meanwhile.
    /// Reported once per permission.
    AwaitingPermission {
        permission: Permission,
    },
    Stopped,
}

pub type Reporter = Arc<dyn Fn(Event) + Send + Sync>;

type ReapResult = Result<Option<asupersync::process::ExitStatus>, crate::worker::Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceRetirement {
    Complete,
    Forced,
}

/// Reconcile only the original source result and its retained launch receipt.
/// A launch that never spawned (`Ok(None)`) cannot prove a timed-out source
/// dead. Nor can a PID check, missing custody or any failed collection. An
/// abort's non-success exit status is still positive OS evidence of death.
fn source_retirement(
    source: ReapResult,
    launch: Option<ReapResult>,
) -> Result<SourceRetirement, crate::worker::Error> {
    match source {
        Ok(_) => Ok(SourceRetirement::Complete),
        Err(crate::worker::Error::ReapPending) if matches!(launch, Some(Ok(Some(_)))) => {
            Ok(SourceRetirement::Forced)
        }
        Err(error) => Err(error),
    }
}

fn random_bytes<const N: usize>() -> Result<[u8; N], Error> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| Error::Entropy)?;
    Ok(bytes)
}
fn random_nonzero_u128() -> Result<u128, Error> {
    loop {
        let value = u128::from_le_bytes(random_bytes()?);
        if value != 0 {
            return Ok(value);
        }
    }
}
fn random_nonzero_u32() -> Result<u32, Error> {
    loop {
        let value = u32::from_le_bytes(random_bytes()?);
        if value != 0 {
            return Ok(value);
        }
    }
}

/// The host's offer: the four bootstrap capabilities the native viewer
/// requires, plus (only with an input agent) the optional control boundaries
/// and (only with the clipboard enable too) the optional clipboard ones, and
/// (only with a drop directory too) the optional file ones.
/// Optional client capabilities outside this set are dropped by negotiation.
/// `control` is what this host can grant (see [`grantable`]); line scrolling
/// is offered, optionally, only when the probed executor has it.
fn offer(control: Option<Capabilities>, clipboard: bool, audio: bool, files: bool) -> Offer {
    let offer = host_offer_with_files(control.is_some(), clipboard, audio, files);
    if control.is_some_and(|c| c.contains(Capability::LineScroll)) {
        with_line_scroll(offer)
    } else {
        offer
    }
}
/// Operations control cannot work without. An executor missing any of them
/// refuses `frd run --input-agent` at startup rather than every later grant.
const REQUIRED_CONTROL: [Capability; 4] = [
    Capability::Keys,
    Capability::Repeat,
    Capability::Absolute,
    Capability::Buttons,
];
/// What this host can grant: the static policy met with what the local
/// executor measured on this display (plan 15.1). A missing core operation
/// is named; a missing optional one (line scrolling) is simply not offered.
fn grantable(probed: Capabilities) -> Result<Capabilities, Capability> {
    let grant = control_capabilities().meet(probed);
    match REQUIRED_CONTROL.into_iter().find(|&c| !grant.contains(c)) {
        Some(missing) => Err(missing),
        None => Ok(grant),
    }
}
/// One bounded startup probe of the configured `fr-input-agent` on the
/// selected display, before any runtime, listener or tailnet I/O. A Windows
/// host injects input itself (`frd run --control` names frd's own image).
fn probe_control(options: &Options) -> Result<Option<Capabilities>, Error> {
    let Some(image) = &options.input_agent else {
        return Ok(None);
    };
    #[cfg(windows)]
    let probed = {
        let _ = image;
        crate::windows_input::probe().map_err(Error::InputAgentUnavailable)?
    };
    #[cfg(not(windows))]
    let probed = {
        let launch = ProcessLaunch::new(
            image,
            &options.display,
            options.xauthority.as_deref(),
            random_nonzero_u128()?,
        )
        .map_err(|_| Error::Configuration)?;
        input_process::probe(&launch).map_err(Error::InputAgentUnavailable)?
    };
    grantable(probed)
        .map(Some)
        .map_err(Error::ControlCapabilityMissing)
}
/// Re-check a missing macOS permission this often: every 5 s for the first
/// minute after the prompt (the person is likely at the Mac), then every 30 s.
fn permission_recheck(checks: u32) -> Duration {
    if checks <= 12 {
        Duration::from_secs(5)
    } else {
        Duration::from_secs(30)
    }
}
/// The permission a startup refusal should wait for on this platform: only
/// macOS has grants a person allows at the machine while the host runs.
fn awaited_permission(error: &Error) -> Option<Permission> {
    if cfg!(target_os = "macos") {
        error.missing_permission()
    } else {
        None
    }
}
/// Run a startup probe until it stops reporting a missing permission (see
/// [`awaited_permission`]). A host started before its grants (a `LaunchAgent`
/// at first login) then starts the moment they are allowed, rather than
/// exiting into launchd's restart loop and logging a refusal every 10 s.
/// Each check is a fresh one-shot probe process; any other result returns at
/// once. `None`: stopped while waiting.
fn awaiting_permission<T>(
    stop: &StopHandle,
    report: &Reporter,
    waits_for: impl Fn(&Error) -> Option<Permission>,
    recheck: impl Fn(u32) -> Duration,
    mut probe: impl FnMut() -> Result<T, Error>,
) -> Result<Option<T>, Error> {
    let mut reported = None;
    let mut checks: u32 = 0;
    loop {
        let error = match probe() {
            Ok(value) => return Ok(Some(value)),
            Err(error) => error,
        };
        let Some(permission) = waits_for(&error) else {
            return Err(error);
        };
        if reported != Some(permission) {
            report(Event::AwaitingPermission { permission });
            reported = Some(permission);
        }
        checks = checks.saturating_add(1);
        let until = std::time::Instant::now() + recheck(checks);
        loop {
            let left = until.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() || stop.is_requested() {
                break;
            }
            std::thread::sleep(left.min(Duration::from_millis(100)));
        }
        if stop.is_requested() {
            return Ok(None);
        }
    }
}
/// Resolve the local request before binding anything. Each hardware candidate
/// must capture and produce an admitted IDR through the canonical worker probe.
/// Exact requests never substitute; explicit auto tries NVENC then VAAPI only
/// after a completed refusal. Timeouts, launch errors and uncertain cleanup stop.
/// The locally selected capture worker for this platform's desktop: the X11
/// display and its authority on Linux, the logged-in window server on macOS,
/// this process's interactive session on Windows.
fn capture_launch(
    worker: &Path,
    display: &str,
    xauthority: Option<&Path>,
    epoch: u128,
) -> Result<Launch, crate::worker::Error> {
    #[cfg(target_os = "macos")]
    {
        let _ = (display, xauthority);
        Launch::macos_capture(worker, epoch)
    }
    #[cfg(windows)]
    {
        let _ = (display, xauthority);
        Launch::windows_capture(worker, epoch)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        Launch::new(worker, display, xauthority, WorkerRole::Capture, epoch)
    }
}

/// The host's desktop platform, as the permission model names it.
const fn host_platform() -> PlatformKind {
    #[cfg(target_os = "macos")]
    {
        PlatformKind::MacOs
    }
    #[cfg(windows)]
    {
        PlatformKind::Windows
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        PlatformKind::LinuxX11
    }
}

fn select_encoder(
    options: &Options,
    selection: EncoderSelection,
    stop: &StopHandle,
) -> Result<Option<Encoder>, Error> {
    use encoder::selection::{Attempt, Failure, resolve, valid_dimensions};
    let limits = ProtocolLimits::ABSOLUTE;
    let selected = resolve(
        selection,
        || stop.is_requested(),
        |encoder| {
            let launch = capture_launch(
                &options.worker,
                &options.display,
                options.xauthority.as_deref(),
                random_nonzero_u128()?,
            )
            .map_err(|_| Error::Configuration)?;
            match launch
                .probe_encoder(encoder.as_str(), Duration::from_secs(15))
                .map_err(|_| Error::Configuration)?
            {
                EncoderProbe::Admitted { width, height }
                    if valid_dimensions(
                        width,
                        height,
                        limits.max_dimension_pixels(),
                        limits.max_coded_pixels(),
                    ) =>
                {
                    Ok(Attempt::Ready)
                }
                EncoderProbe::Admitted { .. } => Err(Error::EncoderUnavailable(format!(
                    "{}=malformed_probe_reply",
                    encoder.as_str()
                ))),
                EncoderProbe::Refused(reason) => Ok(Attempt::Refused(reason)),
                EncoderProbe::TimedOut => Err(Error::EncoderUnavailable(format!(
                    "{}_timed_out",
                    encoder.as_str()
                ))),
            }
        },
    );
    match selected {
        Ok(encoder) => Ok(Some(encoder)),
        Err(Failure::Stopped) => Ok(None),
        Err(Failure::Probe(error)) => Err(error),
        Err(Failure::InvalidReply { encoder, reason }) => Err(Error::EncoderUnavailable(format!(
            "{}={reason}",
            encoder.as_str()
        ))),
        Err(Failure::Unavailable(attempts)) => Err(Error::EncoderUnavailable(
            attempts
                .into_iter()
                .map(|(encoder, reason)| format!("{}={reason}", encoder.as_str()))
                .collect::<Vec<_>>()
                .join(";"),
        )),
    }
}
/// The static host policy: operations a controller may request if the local
/// executor also has them. X11 offers bounded whole-line wheel pairs; macOS
/// also offers native continuous scroll events. Neither converts units.
fn control_capabilities() -> Capabilities {
    Capabilities::default()
        .with(Capability::Keys)
        .with(Capability::Repeat)
        .with(Capability::Absolute)
        .with(Capability::Buttons)
        .with(Capability::LineScroll)
        .with(Capability::PixelScroll)
        .with(Capability::Text)
        .with(Capability::Relative)
}

fn selected_offer(
    (control, clipboard, files, download, microphone): (
        Option<Capabilities>,
        bool,
        bool,
        bool,
        bool,
    ),
    audio: bool,
    adaptive_capture: bool,
) -> Result<Offer, serial::Error> {
    let offer = if download {
        let selected = if files {
            host_offer_with_duplex(control.is_some(), clipboard, audio)
        } else {
            host_offer_with_download(control.is_some(), clipboard, audio, true)
        };
        if control.is_some_and(|c| c.contains(Capability::LineScroll)) {
            with_line_scroll(selected)
        } else {
            selected
        }
    } else {
        offer(control, clipboard, audio, files)
    };
    let offer = if adaptive_capture {
        with_receiver_metrics(offer)
            .and_then(with_quality_decisions)
            .map_err(|_| serial::Error::Configuration)?
    } else {
        offer
    };
    let offer = if microphone {
        fr_wire::audio_up::with_microphone(offer).map_err(|_| serial::Error::Configuration)?
    } else {
        offer
    };
    // Last: optional diagnostics cannot be restored after yielding their slot
    // to a real, probed input operation at the unchanged capability ceiling.
    let offer = if control.is_some_and(|c| c.contains(Capability::PixelScroll)) {
        fr_wire::control::with_pixel_scroll(offer).map_err(|_| serial::Error::Configuration)?
    } else {
        offer
    };
    let offer = if control.is_some_and(|c| c.contains(Capability::Text)) {
        fr_wire::control::with_available_committed_text(offer)
            .map_err(|_| serial::Error::Configuration)?
    } else {
        offer
    };
    Ok(offer)
}

fn finish_runtime_offer(
    mut offer: Offer,
    adaptive_capture: bool,
    scales: bool,
    folder_sync: Option<JobMode>,
    folder_sync_upload: Option<JobMode>,
) -> Result<Offer, serial::Error> {
    if scales {
        offer = fr_wire::display::picture::with_capability(offer)
            .map_err(|_| serial::Error::Configuration)?;
    }
    if let Some(mode) = folder_sync {
        offer = mode
            .download_offer(offer)
            .map_err(|_| serial::Error::Configuration)?;
    }
    if let Some(mode) = folder_sync_upload {
        offer = mode
            .upload_offer(offer)
            .map_err(|_| serial::Error::Configuration)?;
    }
    // Default rescue is optional. Real input, audio, file jobs and hardware
    // picture scaling keep their existing slots. A full profile stays valid
    // and retains fixed cadence without negotiated receiver feedback.
    if !adaptive_capture && offer.capabilities.len() < fr_wire::negotiation::MAX_CAPABILITIES {
        offer = with_receiver_metrics(offer).map_err(|_| serial::Error::Configuration)?;
    }
    Ok(offer)
}

fn request(
    attempt: u64,
    host_boot: HostBootId,
    os_session: u32,
    scope: Scope,
    (control, clipboard, files, download, microphone): (
        Option<Capabilities>,
        bool,
        bool,
        bool,
        bool,
    ),
    audio: bool,
    adaptive_capture: bool,
) -> Result<Request, serial::Error> {
    let offer = selected_offer(
        (control, clipboard, files, download, microphone),
        audio,
        adaptive_capture,
    )?;
    let fresh = |_| serial::Error::Configuration;
    Ok(Request {
        connection_id: ConnectionId::new(&random_bytes::<16>().map_err(fresh)?)
            .map_err(|_| serial::Error::Configuration)?,
        admission: GrantPolicy {
            scope,
            ..GrantPolicy::default()
        },
        session: Configuration {
            offer,
            binding: ControlBinding {
                id: u32::try_from(attempt % u64::from(u32::MAX))
                    .unwrap_or(1)
                    .max(1),
                host_boot,
                os_session: OsSessionId::from_raw(u128::from(os_session)),
                remote_session: RemoteSessionId::from_raw(random_nonzero_u128().map_err(fresh)?),
            },
            // Local approval needs the session-agent process; this profile is
            // unattended by explicit operator choice (checked by the caller).
            require_approval: false,
            // Admission to first picture; leaves room for the 6 s first-view
            // decoder startup (decoder_startup::MAX_STARTUP) after negotiation.
            startup_timeout: Duration::from_secs(10),
            authority: AuthorityPolicy::plan_defaults(),
            transport: fr_transport::quic::Policy::default(),
        },
    })
}

/// Whether this host's capture can encode a smaller picture than its display
/// (`scaled-picture`): the macOS capture scales in hardware before it encodes,
/// and the Windows capture's video processor scales while it converts to NV12.
fn scales_pictures(encoder: Encoder) -> bool {
    matches!(
        encoder.backend(),
        fr_media::worker::Backend::VideoToolbox | fr_media::worker::Backend::MediaFoundation
    )
}

/// Pick the only display, or the one at the desktop origin when several exist.
fn choose(
    catalog: &Catalog,
    fps: u16,
    bitrate: u32,
    encoder: Encoder,
) -> Result<(Select, Codec), ()> {
    let displays = catalog.displays();
    let display = match displays {
        [only] => only,
        many => many
            .iter()
            .find(|d| d.x == 0 && d.y == 0)
            .or_else(|| many.first())
            .ok_or(())?,
    };
    Ok((
        catalog.selection(display.handle).map_err(|_| ())?,
        Codec {
            width: display.pixel_width,
            height: display.pixel_height,
            fps,
            backend: encoder.backend(),
            bitrate,
            max_access_unit_bytes: ProtocolLimits::ABSOLUTE.max_encoded_access_unit_bytes(),
            generation: CodecConfigurationGeneration::INITIAL,
        },
    ))
}

/// Cooperative stop for signals and embedders: sets a flag and wakes the host
/// loop, so an idle host needs no polling timer to notice it.
#[derive(Default)]
pub struct StopHandle {
    flag: AtomicBool,
    waker: Mutex<Option<Waker>>,
}
impl StopHandle {
    pub fn request(&self) {
        self.flag.store(true, Ordering::Release);
        if let Some(waker) = self.waker.lock().ok().and_then(|mut slot| slot.take()) {
            waker.wake();
        }
    }
    pub fn is_requested(&self) -> bool {
        self.flag.load(Ordering::Acquire)
    }
    fn register(&self, waker: &Waker) {
        if let Ok(mut slot) = self.waker.lock() {
            *slot = Some(waker.clone());
        }
    }
}

/// Consecutive host faults (source setup, preparation, capture, consent, clock)
/// that stop the service. Peer outcomes neither count nor reset the run.
const MAX_CONSECUTIVE_FAILURES: u32 = 5;

/// Encoded pictures one shared source may hold at once, across its viewers.
/// Each sent picture stays cached for repair until its reference horizon
/// (250 ms), so a source producing N pictures/s holds about N/4 of them plus
/// the one being captured. Eight capped every source near 30 pictures/s,
/// whatever its size. 32 is each viewer's own send-cache limit and covers
/// 120 fps; the 32 MiB byte budget still bounds the memory.
const SHARED_POOL_PICTURES: usize = 32;

const MAX_GEOMETRY_RESTARTS: u8 = 5;
const GEOMETRY_RESTART_WINDOW_NS: u64 = 30_000_000_000;

/// Layout changes retire a healthy source rather than count as crashes. Keep
/// a separate run-owned budget, untouched by peers, successful shares or the
/// host-fault counter, so continuous changes cannot cause unbounded churn.
#[derive(Default)]
struct GeometryRestarts {
    window: Option<u64>,
    last: Option<u64>,
    restarts: u8,
}
impl GeometryRestarts {
    fn delay(&mut self, now: asupersync::types::Time) -> Result<Duration, Error> {
        let now = now.as_nanos();
        if self.last.is_some_and(|last| now < last) {
            return Err(Error::Runtime);
        }
        if self
            .window
            .is_none_or(|start| now - start >= GEOMETRY_RESTART_WINDOW_NS)
        {
            self.window = Some(now);
            self.restarts = 0;
        }
        self.last = Some(now);
        if self.restarts >= MAX_GEOMETRY_RESTARTS {
            return Err(Error::GeometryUnstable);
        }
        self.restarts += 1;
        Ok(Duration::from_millis(250u64 << (self.restarts - 1).min(3)))
    }
}

/// How one OS-share lifetime ended, for the failure policy.
enum Ended {
    /// The source served a viewer, or the share was stopped locally.
    Served,
    /// Its first viewer left, timed out, broke protocol or was refused before
    /// the share was up: a normal peer outcome, not evidence about the host.
    Peer,
    PolicyChanged,
    GeometryChanged(dispatch::Error),
    /// A host fault after the original share's complete cleanup. The caller
    /// applies the existing bounded restart budget; one-shot runs return it.
    Failed(Error),
    /// The selected session's evidence ended while this share was up.
    Session(session_monitor::Error),
}

/// The terminal cause once the selected session's evidence has ended.
fn session_ended(lifetime: Option<&session_monitor::Control>) -> Option<session_monitor::Error> {
    match lifetime?.status() {
        Lifetime::Stopped(cause) => Some(cause),
        Lifetime::Opening | Lifetime::Active => None,
    }
}

/// Wait for the original monitor's first fresh evidence. Check its deadline
/// independently of native/launch progress: a stuck child cannot be relied on
/// to wake this future when the two-second opening budget expires.
pub(crate) async fn session_opened(
    cx: &Cx,
    lifetime: &session_monitor::Control,
) -> Result<(), Error> {
    loop {
        let mut tick = pin!(asupersync::time::sleep(cx.now(), Duration::from_millis(50)));
        let result = poll_fn(|task| {
            lifetime.register(task);
            match lifetime.status() {
                Lifetime::Active => Poll::Ready(Some(Ok(()))),
                Lifetime::Stopped(cause) => Poll::Ready(Some(Err(Error::SessionMonitor(cause)))),
                Lifetime::Opening => tick.as_mut().poll(task).map(|()| None),
            }
        })
        .await;
        if let Some(result) = result {
            return result;
        }
    }
}

/// Policy/certificate setup owns no listener or native share yet, so a session
/// end may discard its result and drop the original wait. Keep one future across
/// timer turns, and expire evidence even when neither it nor the monitor wakes.
/// Binding and cleanup must retain their owners instead of using this guard.
pub(crate) async fn session_setup<T>(
    cx: &Cx,
    lifetime: Option<&session_monitor::Control>,
    work: impl Future<Output = T>,
) -> Result<T, Error> {
    let Some(lifetime) = lifetime else {
        return Ok(work.await);
    };
    let mut work = pin!(work);
    loop {
        let mut tick = pin!(asupersync::time::sleep(cx.now(), Duration::from_millis(50)));
        let ready = poll_fn(|task| match lifetime.poll_setup(task, work.as_mut()) {
            Poll::Ready(result) => Poll::Ready(result.map(Some).map_err(Error::SessionEnded)),
            Poll::Pending => tick.as_mut().poll(task).map(|()| Ok(None)),
        })
        .await?;
        if let Some(value) = ready {
            return Ok(value);
        }
    }
}

/// Stop the monitor and reap its thread and child within a bound; residue is
/// reported, never silently kept.
fn retire_session_monitor(mut monitor: Monitor, report: &Reporter) {
    monitor.stop();
    let until = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        match monitor.try_finish() {
            Some(Ok(())) => return,
            None if std::time::Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Some(Err(_)) | None => break,
        }
    }
    report(Event::CleanupFailed {
        stage: "session_monitor",
    });
}

/// One admitted encoder period, rounded up to the source clock resolution.
/// Backpressure may reduce actual capture; missed opportunities never queue.
fn capture_interval(fps: u16) -> Option<Duration> {
    video::Profile::new(fps, video::DEFAULT_BITRATE)
        .ok()
        .map(video::Profile::capture_interval)
}

/// These failures end the original listener. Only a fresh bind after verified
/// teardown may recover them. Unknown errors and changed identity, interface
/// or firewall evidence stay terminal.
fn recoverable_listener_failure(error: LinuxError) -> bool {
    use fr_tailnet::Error::{Expired, Timeout};
    matches!(
        error,
        LinuxError::Serial(serial::Error::RetainedTransport)
            | LinuxError::Serial(serial::Error::Host(
                crate::native_connection::host::Error::Tailnet(Timeout | Expired),
            ))
            | LinuxError::Ingress(
                ingress::Error::CommandUncertain | ingress::Error::Identity(Timeout | Expired)
            )
    )
}

/// One shared restart allowance for all cleanup-confirmed host failures.
fn record_share_failure(once: bool, failures: &mut u32, error: Error) -> Result<(), Error> {
    if once {
        return Err(error);
    }
    *failures = failures.saturating_add(1);
    if *failures >= MAX_CONSECUTIVE_FAILURES {
        return Err(error);
    }
    Ok(())
}

/// Increasing delay capped at 30s; wakes early when stop is requested.
async fn backoff(cx: &Cx, stop: &StopHandle, failures: u32) {
    let delay = Duration::from_secs(1u64 << failures.min(5)).min(Duration::from_secs(30));
    restart_wait(cx, stop, delay).await;
}
async fn restart_wait(cx: &Cx, stop: &StopHandle, delay: Duration) {
    let mut waited = Duration::ZERO;
    while waited < delay && !stop.is_requested() {
        let tick = Duration::from_millis(250).min(delay.saturating_sub(waited));
        asupersync::time::sleep(cx.now(), tick).await;
        waited += tick;
    }
}

/// Run until stopped. Returns after the last share is torn down.
pub fn run(options: &Options, report: &Reporter, stop: &Arc<StopHandle>) -> Result<(), Error> {
    run_inner(
        options,
        report,
        stop,
        None,
        Encoder::SoftwareExplicit.into(),
        None,
        WorkstationProfile::Auto,
    )
}

/// Serve with live saved policy on the original listener and independent source.
/// Every observed revision fences old grants and retires the entire old share
/// before another is opened. Local approval remains a typed refusal in this
/// observation-only host. The caller's explicit overrides never mutate the Store.
pub fn run_with_policy(
    options: &Options,
    report: &Reporter,
    stop: &Arc<StopHandle>,
    policy: policy::Configuration,
) -> Result<(), Error> {
    run_with_policy_and_encoder(options, report, stop, policy, Encoder::SoftwareExplicit)
}

/// Explicit local encoder selection for observation AND controlled shares.
/// The existing worker must still configure the chosen codec, produce admitted
/// HEVC and complete decoder startup. No hardware-availability claim is made by
/// selecting a name. Explicit auto probes hardware before serving; exact requests
/// never substitute. The concrete winner is retained across revisions and retries.
pub fn run_with_policy_and_encoder(
    options: &Options,
    report: &Reporter,
    stop: &Arc<StopHandle>,
    policy: policy::Configuration,
    encoder: impl Into<EncoderSelection>,
) -> Result<(), Error> {
    run_with_policy_encoder_and_quality(
        options,
        report,
        stop,
        policy,
        encoder,
        WorkstationProfile::Auto,
    )
}

/// Apply one immutable host-local workstation preference to controlled and
/// shared sources. Auto retains the existing policy; Text/Motion require the
/// explicit adaptive enable and a backend with native bitrate transactions.
pub fn run_with_policy_encoder_and_quality(
    options: &Options,
    report: &Reporter,
    stop: &Arc<StopHandle>,
    policy: policy::Configuration,
    encoder: impl Into<EncoderSelection>,
    quality: WorkstationProfile,
) -> Result<(), Error> {
    run_inner(
        options,
        report,
        stop,
        Some(policy),
        encoder.into(),
        None,
        quality,
    )
}

/// Local desktop consent backed by the installed UI child (native surface on
/// Windows) and an explicitly monitored OS session. Saved policy still decides
/// whether a prompt is required;
/// this supplies a capability to display it, not approval or unattended fallback.
pub fn run_with_desktop_approval(
    options: &Options,
    report: &Reporter,
    stop: &Arc<StopHandle>,
    policy: policy::Configuration,
    encoder: impl Into<EncoderSelection>,
    approval: &approval::Configuration,
) -> Result<(), Error> {
    run_with_desktop_approval_and_quality(
        options,
        report,
        stop,
        policy,
        encoder,
        approval,
        WorkstationProfile::Auto,
    )
}

/// The same local approval path with an immutable host-selected quality policy.
pub fn run_with_desktop_approval_and_quality(
    options: &Options,
    report: &Reporter,
    stop: &Arc<StopHandle>,
    policy: policy::Configuration,
    encoder: impl Into<EncoderSelection>,
    approval: &approval::Configuration,
    quality: WorkstationProfile,
) -> Result<(), Error> {
    run_inner(
        options,
        report,
        stop,
        Some(policy),
        encoder.into(),
        Some(approval),
        quality,
    )
}

fn check_quality(
    adaptive_capture: bool,
    selection: EncoderSelection,
    quality: WorkstationProfile,
) -> Result<(), Error> {
    if quality == WorkstationProfile::Auto {
        return Ok(());
    }
    if !adaptive_capture {
        return Err(Error::QualityRequiresAdaptiveCapture);
    }
    if let EncoderSelection::Exact(encoder) = selection
        && !encoder.backend().accepts_rate_capture()
    {
        return Err(Error::QualityBackendUnavailable(encoder));
    }
    Ok(())
}

fn run_inner(
    options: &Options,
    report: &Reporter,
    stop: &Arc<StopHandle>,
    policy: Option<policy::Configuration>,
    selection: EncoderSelection,
    approval: Option<&approval::Configuration>,
    quality: WorkstationProfile,
) -> Result<(), Error> {
    check(options)?;
    check_quality(options.adaptive_capture, selection, quality)?;
    if stop.is_requested() {
        report(Event::Stopped);
        return Ok(());
    }
    if let Some(approval) = approval {
        approval.validate(options)?;
    }
    let Some(control) =
        awaiting_permission(stop, report, awaited_permission, permission_recheck, || {
            probe_control(options)
        })?
    else {
        report(Event::Stopped);
        return Ok(());
    };
    let folder_sync = options
        .file_send
        .as_ref()
        .and_then(crate::native_files::HostSelection::sync_job_mode);
    let folder_sync_upload = options
        .files
        .as_ref()
        .and_then(crate::native_files::Directory::sync_job_mode);
    if options.microphone.is_some() || folder_sync.is_some() || folder_sync_upload.is_some() {
        let offer = selected_offer(
            (
                control,
                options.clipboard,
                options.files.is_some(),
                options
                    .file_send
                    .as_ref()
                    .is_some_and(crate::native_files::HostSelection::is_available),
                options.microphone.is_some(),
            ),
            options.audio.is_some(),
            options.adaptive_capture,
        )
        .map_err(|_| {
            if options.microphone.is_some() {
                Error::MicrophoneCapabilities
            } else {
                Error::Configuration
            }
        })?;
        finish_runtime_offer(
            offer,
            options.adaptive_capture,
            false,
            folder_sync,
            folder_sync_upload,
        )
        .map_err(|_| Error::Configuration)?;
    }
    let Some(encoder) =
        awaiting_permission(stop, report, awaited_permission, permission_recheck, || {
            select_encoder(options, selection, stop)
        })?
        .flatten()
    else {
        report(Event::Stopped);
        return Ok(());
    };
    if stop.is_requested() {
        report(Event::Stopped);
        return Ok(());
    }
    check_quality(options.adaptive_capture, encoder.into(), quality)?;
    if selection == EncoderSelection::AutomaticHardware {
        report(Event::EncoderSelected { encoder });
    }
    // Started before anything is bound; kept for the whole run.
    let monitor = match &options.session_monitor {
        Some(configuration) => {
            Some(Monitor::start(configuration.clone()).map_err(Error::SessionMonitor)?)
        }
        None => None,
    };
    let lifetime = monitor.as_ref().map(Monitor::control);
    let result = serve_run(
        options,
        report,
        stop,
        policy,
        lifetime.as_ref(),
        control,
        encoder,
        approval,
        quality,
    );
    // Sampled before our own stop: only a native end is a session end.
    let ended = session_ended(lifetime.as_ref());
    if let Some(monitor) = monitor {
        retire_session_monitor(monitor, report);
    }
    match (result, ended) {
        (Ok(()), Some(cause)) => Err(Error::SessionEnded(cause)),
        (result, _) => result,
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn serve_run(
    options: &Options,
    report: &Reporter,
    stop: &Arc<StopHandle>,
    policy: Option<policy::Configuration>,
    lifetime: Option<&session_monitor::Control>,
    control: Option<Capabilities>,
    encoder: Encoder,
    approval: Option<&approval::Configuration>,
    quality: WorkstationProfile,
) -> Result<(), Error> {
    // One Seat per run: an uncertain release keeps later control refused.
    let seat = Seat::default();
    // The read-only monitor independently fences entered native input, even
    // while this host future is waiting or has not been polled again. The same
    // seat remains permanently retired through the original cleanup path.
    if let Some(lifetime) = lifetime {
        lifetime.bind_input(&seat).map_err(Error::SessionMonitor)?;
    }
    let runtime = RuntimeBuilder::new()
        .worker_threads(2)
        .enable_platform_reactor(true)
        .build()
        .map_err(|_| Error::Runtime)?;
    let broker = runtime.request_cx_with_budget(Budget::INFINITE);
    let renewal = runtime.request_cx_with_budget(Budget::INFINITE);
    let handle = runtime.handle();
    // The active share's listener supervisor; cancelling it ends that share
    // promptly even while no viewer is connected.
    let active: Arc<Mutex<Option<Cx>>> = Arc::new(Mutex::new(None));
    runtime.block_on(async {
        let mut policy = policy::Owner::start(&broker, policy)?;
        let result = async {
            let mut handled = signals(options.handle_signals);
            let mut signals = Watch::new(&mut handled);
            // Fresh evidence for the selected session before any tailnet I/O
            // or binding; unverifiable native state shares nothing. Lock
            // evidence remains specific to the selected platform adapter.
            if let Some(lifetime) = lifetime {
                let Some(opened) =
                    unless_stopped(session_opened(&broker, lifetime), stop, &mut signals, None)
                        .await
                else {
                    return Ok(());
                };
                opened?;
            }
            let api = match &options.socket {
                Some(path) => LocalApi::new(path).map_err(Error::Tailnet)?,
                None => LocalApi::installed(),
            };
            let roots =
                fr_tailnet::trust::root_store(&options.trust_roots).map_err(Error::Trust)?;
            let Some(ready) = unless_stopped(
                session_setup(
                    &broker,
                    lifetime,
                    policy.ready_with_approval(&broker, approval.is_some()),
                ),
                stop,
                &mut signals,
                lifetime,
            )
            .await
            else {
                return Ok(());
            };
            ready??;
            // Nothing is bound yet, so a stop during the fetch just drops it.
            report(Event::ObtainingCertificate);
            let fetch = api.native_server_identity(&broker, roots, CertificatePolicy::default());
            let identity = unless_stopped(
                session_setup(&broker, lifetime, fetch),
                stop,
                &mut signals,
                lifetime,
            )
            .await;
            let Some(identity) = identity else {
                return Ok(());
            };
            let identity = identity?.map_err(Error::Tailnet)?;
            let host_boot = HostBootId::from_raw(random_nonzero_u128()?);
            let renew = identity.serve_renewal(&renewal).map_err(Error::Tailnet)?;
            let serving = async {
                let mut failures = 0u32;
                let mut geometry = GeometryRestarts::default();
                while !stop.is_requested() {
                    let share = Share {
                        options,
                        runtime: &handle,
                        api: &api,
                        identity: &identity,
                        policy: policy.handle(),
                        host_boot,
                        stop: stop.clone(),
                        active: active.clone(),
                        report,
                        seat: seat.clone(),
                        lifetime,
                        control,
                        encoder,
                        approval,
                        quality,
                    };
                    match share.serve(&broker).await? {
                        Ended::Served => failures = 0,
                        Ended::Peer | Ended::PolicyChanged => {}
                        Ended::Session(cause) => return Err(Error::SessionEnded(cause)),
                        Ended::GeometryChanged(error) => {
                            if options.once {
                                return Err(Error::Desktop(error));
                            }
                            let delay = geometry.delay(broker.now())?;
                            restart_wait(&broker, stop, delay).await;
                        }
                        Ended::Failed(error) => {
                            record_share_failure(options.once, &mut failures, error)?;
                            backoff(&broker, stop, failures).await;
                        }
                    }
                    if options.once {
                        break;
                    }
                }
                Ok(())
            };
            let result = Box::pin(supervise(
                async { renew.await.map_err(Error::Tailnet) },
                serving,
                &active,
                stop,
                |task| local_stops(task, &mut signals, lifetime, stop),
            ))
            .await;
            identity.stop();
            result
        }
        .await;
        let cleanup = policy.finish(&broker).await;
        if cleanup.is_err() {
            report(Event::CleanupFailed { stage: "policy" });
        }
        report(Event::Stopped);
        // A failed stop must remain visible even when service already failed.
        cleanup.and(result)
    })
}

use crate::signals::{Signals, Watch};

/// A handled signal stops the run. Returns whether the selected session's
/// evidence has ended (lock, logout, switch, suspend), even while idle:
/// `supervise` turns that into a stop after the share's own local action saw
/// it, and the stop then cancels the active share and its lease promptly.
fn local_stops(
    task: &mut std::task::Context<'_>,
    signals: &mut Watch<'_>,
    lifetime: Option<&session_monitor::Control>,
    stop: &StopHandle,
) -> bool {
    if signals.fired(task) {
        stop.request();
    }
    lifetime.is_some_and(|lifetime| {
        lifetime.register(task);
        session_ended(Some(lifetime)).is_some()
    })
}

/// The share's local maintenance decision: a local stop, the end of the
/// selected session's evidence, or a changed policy revision ends it.
fn local_action(
    stop: &StopHandle,
    lifetime: Option<&session_monitor::Control>,
    epoch: Option<&crate::host_policy::live::Lease>,
) -> LocalAction {
    if stop.is_requested()
        || session_ended(lifetime).is_some()
        || epoch.is_some_and(|lease| lease.check().is_err())
    {
        LocalAction::Stop
    } else {
        LocalAction::Continue
    }
}

/// Whether `uid` is this process's effective user.
#[cfg(target_os = "macos")]
fn own_uid(uid: u32) -> bool {
    uid == rustix::process::geteuid().as_raw()
}

fn check(options: &Options) -> Result<(), Error> {
    // An X11 host names its display; macOS and Windows share the session's.
    if !options.worker.is_absolute()
        || options.display.is_empty() != cfg!(any(target_os = "macos", windows))
        || video::Profile::new(options.fps, options.bitrate).is_err()
        || options
            .input_agent
            .as_ref()
            .is_some_and(|p| !p.is_absolute())
        || (options.clipboard && options.input_agent.is_none())
        || (options.files.is_some() && options.input_agent.is_none())
        || (options.file_send.is_some() && (!options.once || options.input_agent.is_none()))
    {
        return Err(Error::Configuration);
    }
    match options.session_monitor.as_ref().map(|m| &m.selection) {
        #[cfg(target_os = "macos")]
        Some(selection)
            if selection.platform == session_monitor::Platform::Macos
                && selection.uid != 0
                && own_uid(selection.uid)
                && selection.validate().is_ok() => {}
        Some(selection)
            if cfg!(target_os = "linux")
                && selection.platform == session_monitor::Platform::Linux
                && selection.validate().is_ok() => {}
        // Windows always watches its own logon session, as macOS does.
        Some(selection)
            if cfg!(windows)
                && selection.platform == session_monitor::Platform::Windows
                && selection.validate().is_ok() => {}
        None if cfg!(target_os = "linux") => {}
        _ => return Err(Error::SessionMonitor(session_monitor::Error::Selection)),
    }
    audio::check(options)?;
    microphone::check(options)
}

fn signals(enabled: bool) -> Signals {
    if enabled {
        (
            signal(SignalKind::interrupt()).ok(),
            signal(SignalKind::terminate()).ok(),
        )
    } else {
        (None, None)
    }
}

/// Drive `work` unless a handled signal or the stop handle ends the wait first
/// (`None`); used only before anything is bound, so dropping `work` is cleanup.
pub(crate) async fn unless_stopped<T>(
    work: impl Future<Output = T>,
    stop: &StopHandle,
    signals: &mut Watch<'_>,
    lifetime: Option<&session_monitor::Control>,
) -> Option<T> {
    let mut work = pin!(work);
    poll_fn(|task| {
        if signals.fired(task) {
            stop.request();
        }
        if let Some(lifetime) = lifetime {
            lifetime.register(task);
            if session_ended(Some(lifetime)).is_some() {
                stop.request();
            }
        }
        stop.register(task.waker());
        if stop.is_requested() {
            return Poll::Ready(None);
        }
        work.as_mut().poll(task).map(Some)
    })
    .await
}

// Credential failure is a stop request, not permission to abandon a share's
// cleanup await. Retain its first error while the ORIGINAL service fences and
// reaps its resources. The cleanup context is independent and stays usable.
//
// `local` services signals (which request the stop themselves) and returns
// whether the selected session's evidence has ended. That end is seen first by
// the share's own local action, polled in the same turn: a controlled share
// then ends its lease naming the cause (a lock suspends it). Only after that
// turn does it become a stop that fences the supervisor; requesting it first
// raced the named reason with a bare cancellation.
async fn supervise(
    renewal: impl Future<Output = Result<(), Error>>,
    serving: impl Future<Output = Result<(), Error>>,
    active: &Mutex<Option<Cx>>,
    stop: &StopHandle,
    mut local: impl FnMut(&mut std::task::Context<'_>) -> bool,
) -> Result<(), Error> {
    let (mut renewal, mut serving) = (pin!(renewal), pin!(serving));
    let mut renewing = true;
    let mut failure = None;
    poll_fn(|task| {
        let session_ended = local(task);
        if renewing && let Poll::Ready(outcome) = renewal.as_mut().poll(task) {
            renewing = false;
            failure = outcome.err();
            stop.request();
        }
        stop.register(task.waker());
        if stop.is_requested()
            && let Some(supervisor) = active.lock().ok().and_then(|slot| slot.clone())
        {
            supervisor.cancel_fast(CancelKind::User);
        }
        match serving.as_mut().poll(task) {
            Poll::Ready(result) => Poll::Ready(failure.take().map_or(result, Err)),
            Poll::Pending => {
                if session_ended && !stop.is_requested() {
                    // Wakes this task: the next turn fences and drains.
                    stop.request();
                }
                Poll::Pending
            }
        }
    })
    .await
}

struct Share<'a> {
    options: &'a Options,
    runtime: &'a asupersync::runtime::RuntimeHandle,
    api: &'a LocalApi,
    identity: &'a fr_tailnet::NativeServerIdentity,
    policy: Option<&'a crate::host_policy::live::Handle>,
    host_boot: HostBootId,
    stop: Arc<StopHandle>,
    active: Arc<Mutex<Option<Cx>>>,
    report: &'a Reporter,
    seat: Seat,
    lifetime: Option<&'a session_monitor::Control>,
    /// Some only with `--input-agent`: the probed grantable operations.
    control: Option<Capabilities>,
    /// Immutable for the run; policy refresh or a native failure cannot switch it.
    encoder: Encoder,
    approval: Option<&'a approval::Configuration>,
    quality: WorkstationProfile,
}
/// How ingress is enforced, the node addresses served, and the tunnel interface.
type IngressPlan = (ingress::Enforcement, Vec<std::net::IpAddr>, String);

/// Native QUIC and browser TCP protect the same installed-node snapshot before
/// either binds. Protocol choice cannot select another ingress authority.
#[allow(clippy::unused_async)] // macOS/Windows inspect the kernel asynchronously.
async fn ingress_plan(
    options: &Options,
    report: &Reporter,
    broker: &Cx,
    addresses: &[std::net::IpAddr],
) -> Result<IngressPlan, Error> {
    if addresses.is_empty() || addresses.len() > native_accept::MAX_ADDRESSES {
        return Err(Error::NoTailnetAddress);
    }
    // Linux: every node address, behind an nft rule on the configured TUN.
    // Without CAP_NET_ADMIN the root frd ingress-helper owns the rule.
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (report, broker);
        let helper = Path::new(ingress::helper::DEFAULT_SOCKET);
        Ok((
            ingress::Enforcement::detect(helper),
            addresses.to_vec(),
            options.interface.clone(),
        ))
    }
    // macOS/Windows: only families whose packets the kernel already drops
    // unless they arrive on the address's own interface. The tunnel holding
    // those addresses (utun/Wintun) is discovered unless one was named.
    #[cfg(any(target_os = "macos", windows))]
    {
        use ingress::strong_host;
        let protected = protected_addresses(addresses, report, |ipv6| {
            strong_host::enforced(broker, ipv6)
        })
        .await?;
        let first = *protected
            .first()
            .ok_or(Error::Ingress(ingress::Error::StrongHostOff))?;
        let interface = if options.interface.is_empty() {
            strong_host::tunnel_interface(broker, first)
                .await
                .map_err(Error::Ingress)?
        } else {
            options.interface.clone()
        };
        Ok((ingress::Enforcement::StrongHost, protected, interface))
    }
}

/// An unavailable kernel read is terminal. Only an explicit negative result
/// may omit a family, and it must be visible to the local operator.
#[cfg(any(target_os = "macos", windows, test))]
async fn protected_addresses<F: Future<Output = Result<bool, ingress::Error>>>(
    addresses: &[std::net::IpAddr],
    report: &Reporter,
    mut enforced: impl FnMut(bool) -> F,
) -> Result<Vec<std::net::IpAddr>, Error> {
    let mut protected = Vec::with_capacity(addresses.len());
    for &ip in addresses {
        if enforced(ip.is_ipv6()).await.map_err(Error::Ingress)? {
            protected.push(ip);
        } else {
            report(Event::FamilyNotServed { ipv6: ip.is_ipv6() });
        }
    }
    if protected.is_empty() {
        return Err(Error::Ingress(ingress::Error::StrongHostOff));
    }
    Ok(protected)
}

impl Share<'_> {
    fn cx(&self) -> Result<Cx, Error> {
        self.runtime
            .try_request_cx_with_budget(Budget::INFINITE)
            .map_err(|_| Error::Runtime)
    }

    async fn prepare_bind(
        &self,
        broker: &Cx,
    ) -> Result<(fr_tailnet::NodeIdentity, Vec<ingress::Configuration>), Error> {
        if let Some(cause) = session_ended(self.lifetime) {
            return Err(Error::SessionEnded(cause));
        }
        let node = self
            .api
            .node_identity(broker)
            .await
            .map_err(Error::Tailnet)?;
        let (enforcement, addresses, interface) =
            ingress_plan(self.options, self.report, broker, node.addresses()).await?;
        // Metadata and interface qualification can wait. Their successful
        // result cannot renew the original local session's evidence.
        if let Some(cause) = session_ended(self.lifetime) {
            return Err(Error::SessionEnded(cause));
        }
        let mut configurations = Vec::with_capacity(addresses.len());
        for ip in addresses {
            let address = SocketAddr::new(ip, self.options.port);
            let ingress =
                ingress::Configuration::new(address, &interface).map_err(Error::Ingress)?;
            #[cfg(unix)]
            let ingress = match &self.options.ingress_tools {
                Some((nft, ip)) => ingress.executables(nft, ip).map_err(Error::Ingress)?,
                None => ingress,
            };
            configurations.push(
                ingress
                    .enforcement(enforcement.clone())
                    .map_err(Error::Ingress)?,
            );
        }
        self.api.check_node(broker, &node).map_err(Error::Tailnet)?;
        Ok((node, configurations))
    }

    async fn bind_prepared(
        &self,
        broker: &Cx,
        node: fr_tailnet::NodeIdentity,
        configurations: Vec<ingress::Configuration>,
    ) -> Result<LinuxServer, Error> {
        let mut server = Server::new(self.api.clone(), self.identity.clone())
            .with_directory(self.options.directory);
        if let Some(policy) = self.policy {
            server = server.with_live_policy(policy.clone());
        }
        server
            .bind_node_addresses(
                broker,
                Some(node),
                configurations,
                native_accept::Configuration::default(),
            )
            .await
            .map_err(|e| Error::Listener(Box::new(e)))
    }

    fn driver(
        &self,
        source: &Cx,
        os_session: u32,
        audio_retired: &Arc<Mutex<Option<Retirement>>>,
    ) -> Result<dispatch::Driver, Error> {
        let fps = self.options.fps;
        let interval = capture_interval(fps).ok_or(Error::Configuration)?;
        let mut agent = SessionAgent::new(
            ApprovalMode::Unattended,
            host_platform(),
            os_session,
            InputBounds::new(DesktopPoint { x: 0, y: 0 }, 8192, 8192)
                .ok_or(Error::Configuration)?,
        );
        // X11 has no capture consent prompt: access to the display (and its
        // XAUTHORITY) chosen locally by the operator IS the permission here.
        agent
            .permissions_mut()
            .set_permission(PermissionKind::ScreenCapture, PermissionStatus::Granted);
        // macOS input needs the Accessibility grant. The startup probe ran the
        // executor's own check of it in this login session and refused
        // control without it, so a probed executor IS that evidence.
        if cfg!(target_os = "macos") && self.control.is_some() {
            agent.permissions_mut().set_permission(
                PermissionKind::AccessibilityInput,
                PermissionStatus::Granted,
            );
        }
        if let (Some(input_agent), Some(capabilities)) = (&self.options.input_agent, self.control) {
            let profile = ControlProfile::new(
                input_agent,
                &self.options.display,
                self.options.xauthority.as_deref(),
                self.seat.clone(),
                capabilities,
                fps,
                self.options.bitrate,
                self.encoder.backend(),
            )
            .map_err(|_| Error::Configuration)?;
            let profile = if self.options.adaptive_capture {
                profile
                    .with_adaptive_capture_profile(self.quality)
                    .map_err(|_| Error::Configuration)?
            } else {
                profile
            };
            let profile = if self.options.clipboard {
                profile.with_clipboard()
            } else {
                profile
            };
            let profile = match &self.options.microphone {
                Some(microphone) => profile.with_microphone(microphone::profile(
                    self.options,
                    microphone,
                    random_nonzero_u128()?,
                )?),
                None => profile,
            };
            let profile = match &self.options.files {
                Some(directory) => profile.with_files(directory.clone()),
                None => profile,
            };
            agent = agent.with_control(match &self.options.file_send {
                Some(selection) => profile.with_file_download(selection.clone()),
                None => profile,
            });
        }
        if let Some(options) = &self.options.audio {
            agent = agent.with_audio(audio::profile(
                self.options,
                options,
                audio_retired.clone(),
            )?);
        }
        let entropy: shared_viewers::Entropy = Arc::new(|| random_nonzero_u128().map_err(|_| ()));
        let (_, driver) = agent
            .native_incoming(
                source.clone(),
                shared_viewers::Policy::default(),
                interval,
                entropy,
            )
            .map_err(Error::Desktop)?;
        if self.options.adaptive_capture {
            driver
                .with_shared_adaptive_capture_profile(
                    interval.max(Duration::from_millis(200)),
                    self.quality,
                )
                .map_err(Error::Desktop)
        } else {
            Ok(driver)
        }
    }

    /// The source is created only after consent and media negotiation, and its
    /// launch receipt is retained for the fixed cleanup order.
    fn factory(
        &self,
        source: Cx,
        retained: Arc<Mutex<Option<Retirement>>>,
    ) -> impl FnOnce() -> std::pin::Pin<Box<dyn Future<Output = Result<Setup, ()>> + Send>> + Send
    {
        let worker = self.options.worker.clone();
        let display = self.options.display.clone();
        let xauthority = self.options.xauthority.clone();
        move || {
            Box::pin(async move {
                let mut authority = SessionAuthority::new(
                    RemoteSessionId::from_raw(random_nonzero_u128().map_err(|_| ())?),
                    AuthorityPolicy::plan_defaults(),
                );
                authority.mark_capabilities_checked().map_err(|_| ())?;
                authority
                    .authorize_observation(host_now(&source).map_err(|_| ())?)
                    .map_err(|_| ())?;
                let control = ObservationControl::new(source, authority).map_err(|_| ())?;
                let (launch, retirement) = capture_launch(
                    &worker,
                    &display,
                    xauthority.as_deref(),
                    random_nonzero_u128().map_err(|_| ())?,
                )
                .and_then(Launch::retain_cleanup)
                .map_err(|_| ())?;
                *retained.lock().map_err(|_| ())? = Some(retirement);
                Ok(Setup {
                    control,
                    launch,
                    pool: SharedFramePool::new(
                        ProtocolLimits::ABSOLUTE,
                        32 * 1024 * 1024,
                        SHARED_POOL_PICTURES,
                    )
                    .map_err(|_| ())?,
                })
            })
        }
    }

    /// Fixed cleanup order: the source child, then its launch receipt, then the
    /// firewall owner (refused while a transport still holds its lease).
    async fn cleanup(
        &self,
        driver: &mut dispatch::Driver,
        retirement: &Mutex<Option<Retirement>>,
        audio_retired: &Mutex<Option<Retirement>>,
        linux: &mut LinuxServer,
    ) -> Result<(), Error> {
        let cleanup = self.cx()?;
        // Each stage has its own bound, so a slow source cannot spend the
        // launch and firewall stages' time. A hardware encoder's worker can
        // take seconds to tear down: ~3.8 s measured live for NVENC (GTX 1070,
        // host load ~75), past the former shared 3 s.
        let deadline =
            Deadline::after(&cleanup, Duration::from_secs(5)).map_err(|_| Error::Runtime)?;
        let source = driver.reap(&cleanup, deadline).await;
        if source.is_err() {
            // The failed reap aborted the worker. Release the desktop so its
            // transports drop their ingress leases; otherwise the firewall
            // owner refuses removal (InUse) and the rule outlives the run, and
            // eight such runs lock the host out (ResidualRuleLimit).
            driver.release();
        }
        let deadline =
            Deadline::after(&cleanup, Duration::from_secs(3)).map_err(|_| Error::Runtime)?;
        let pending = retirement.lock().ok().and_then(|mut slot| slot.take());
        let launch = match pending {
            Some(mut retirement) => Some(retirement.reap(&cleanup, deadline).await),
            None => None,
        };
        let mut failure = match source_retirement(source, launch) {
            Ok(SourceRetirement::Complete) => None,
            Ok(SourceRetirement::Forced) => {
                (self.report)(Event::SourceForcedRetirement);
                None
            }
            Err(_) => {
                (self.report)(Event::CleanupFailed { stage: "source" });
                Some(Error::Cleanup("source"))
            }
        };
        if launch.is_some_and(|result| result.is_err()) {
            (self.report)(Event::CleanupFailed { stage: "launch" });
            failure.get_or_insert(Error::Cleanup("launch"));
        }
        // The share's last audio child (already killed with the share).
        // A slow source launch collection must not spend audio's own bound.
        let deadline =
            Deadline::after(&cleanup, Duration::from_secs(3)).map_err(|_| Error::Runtime)?;
        let pending = audio_retired.lock().ok().and_then(|mut slot| slot.take());
        if let Some(mut retirement) = pending
            && retirement.reap(&cleanup, deadline).await.is_err()
        {
            (self.report)(Event::CleanupFailed { stage: "audio" });
            failure.get_or_insert(Error::Cleanup("audio"));
        }
        if linux.stop(&cleanup).await.is_err() {
            (self.report)(Event::CleanupFailed { stage: "ingress" });
            failure.get_or_insert(Error::Cleanup("ingress"));
        }
        // Attempt every cleanup stage, but never launch a replacement share
        // after one failed. Restrictive residue is not successful retirement.
        failure.map_or(Ok(()), Err)
    }

    /// Outer error: fatal to the host. `Failed`: this share had a host fault
    /// followed by confirmed cleanup (retried with backoff by the caller).
    /// `Peer`: its viewer ended it.
    async fn serve(self, broker: &Cx) -> Result<Ended, Error> {
        let epoch = policy::lease_with_approval(self.policy, self.approval.is_some())?;
        let required = approval::required(epoch.as_ref())?;
        let mut consent =
            approval::Owner::new(if required { self.approval } else { None }, self.options);
        let result = self.serve_with_consent(broker, epoch, &mut consent).await;
        let cleanup = consent.finish(&self.cx()?).await;
        if cleanup.is_err() {
            (self.report)(Event::CleanupFailed { stage: "approval" });
        }
        cleanup.and(result)
    }

    #[allow(clippy::too_many_lines)] // One consent-gated serve loop; its fences stay in order in one place.
    async fn serve_with_consent(
        &self,
        broker: &Cx,
        epoch: Option<crate::host_policy::live::Lease>,
        consent: &mut approval::Owner,
    ) -> Result<Ended, Error> {
        use fr_tailnet::Error::{Busy, Expired, Timeout};

        if let Some(cause) = session_ended(self.lifetime) {
            return Ok(Ended::Session(cause));
        }
        if self.stop.is_requested() {
            return Ok(Ended::Served);
        }
        // Planning owns no sockets or ingress rules. A slow or busy LocalAPI can
        // therefore spend the normal restart allowance without replaying setup.
        let plan = self.prepare_bind(broker).await;
        if let Some(cause) = session_ended(self.lifetime) {
            return Ok(Ended::Session(cause));
        }
        if self.stop.is_requested() {
            return Ok(Ended::Served);
        }
        let (node, configurations) = match plan {
            Ok(plan) => plan,
            Err(error @ Error::Tailnet(Busy | Expired | Timeout)) => {
                return Ok(Ended::Failed(error));
            }
            Err(error) => return Err(error),
        };
        let certificate_name = node.certificate_name().to_owned();
        let mut linux = self.bind_prepared(broker, node, configurations).await?;
        // Binding itself awaits native ingress work. Retire it before reporting
        // Listening if the original login or local run ended during that wait.
        let ended = session_ended(self.lifetime)
            .map(Ended::Session)
            .or_else(|| self.stop.is_requested().then_some(Ended::Served));
        if let Some(ended) = ended {
            if linux.stop(broker).await.is_err() {
                (self.report)(Event::CleanupFailed { stage: "ingress" });
                return Err(Error::Cleanup("ingress"));
            }
            return Ok(ended);
        }
        let addresses = linux.addresses();
        for &address in &addresses {
            (self.report)(Event::Listening { address });
        }
        if let Some(url) = machine_link::for_listeners(&certificate_name, &addresses) {
            (self.report)(Event::MachineLink { url });
        }
        let source = self.cx()?;
        let supervisor = self.cx()?;
        if let Ok(mut slot) = self.active.lock() {
            *slot = Some(supervisor.clone());
        }
        if self.stop.is_requested() {
            supervisor.cancel_fast(CancelKind::User);
        }
        let os_session = random_nonzero_u32()?;
        let audio_retired = Arc::new(Mutex::new(None));
        let mut driver = self.driver(&source, os_session, &audio_retired)?;
        let retirement = Arc::new(Mutex::new(None));
        let factory = self.factory(source, retirement.clone());
        let (fps, bitrate) = (self.options.fps, self.options.bitrate);
        let encoder = self.encoder;
        let (host_boot, scope) = (self.host_boot, self.options.sharing);
        let control = (
            self.control,
            self.options.clipboard,
            self.options.files.is_some(),
            self.options
                .file_send
                .as_ref()
                .is_some_and(crate::native_files::HostSelection::is_available),
            self.options.microphone.is_some(),
        );
        let audio = self.options.audio.is_some();
        let adaptive_capture = self.options.adaptive_capture;
        let folder_sync = self
            .options
            .file_send
            .as_ref()
            .and_then(crate::native_files::HostSelection::sync_job_mode);
        let folder_sync_upload = self
            .options
            .files
            .as_ref()
            .and_then(crate::native_files::Directory::sync_job_mode);
        // Preserve the capability slots of the established hardware profiles.
        let scales = scales_pictures(encoder);
        let report = self.report.clone();
        let stop = self.stop.clone();
        let source_epoch = epoch.clone();
        let lifetime = self.lifetime.cloned();
        let notify = consent.notify();
        let require_approval = consent.enabled();
        let end = linux
            .serve_desktop(
                &mut driver,
                supervisor,
                self.runtime.clone(),
                serial::Policy::default(),
                Connections {
                    request: move |attempt| {
                        let mut request = request(
                            attempt,
                            host_boot,
                            os_session,
                            scope,
                            control,
                            audio,
                            adaptive_capture,
                        )?;
                        if require_approval {
                            approval::require(&mut request);
                        }
                        request.session.offer = finish_runtime_offer(
                            request.session.offer,
                            adaptive_capture,
                            scales,
                            folder_sync,
                            folder_sync_upload,
                        )?;
                        // X11 can fit the selected monitor during color conversion.
                        // Preserve every feature already offered by full profiles.
                        #[cfg(target_os = "linux")]
                        if request.session.offer.capabilities.len()
                            < fr_wire::negotiation::MAX_CAPABILITIES
                        {
                            request.session.offer =
                                fr_wire::display::picture::with_capability(request.session.offer)
                                    .map_err(|_| serial::Error::Configuration)?;
                        }
                        Ok(request)
                    },
                    approval: move |original, role| notify.submit(&original, role),
                    completed: move |stats: serial::Statistics, outcome: PeerResult| {
                        // An accept window that closed before any Initial arrived
                        // had no peer; it is idle listening, not a refusal.
                        if matches!(
                            outcome,
                            Err(crate::native_connection::host::Error::Accept(
                                fr_transport::native_accept::Error::InitialTimeout
                            ))
                        ) {
                            return Ok(serial::Action::Continue);
                        }
                        report(Event::PeerFinished {
                            attempts: stats.attempts,
                            admitted: stats.admitted,
                            refused: stats.refused,
                            outcome: format!("{outcome:?}"),
                        });
                        Ok(serial::Action::Continue)
                    },
                },
                factory,
                move |catalog| choose(catalog, fps, bitrate, encoder),
                |agent, _| {
                    // Local stop, lock/logout/switch and saved-policy revision
                    // beat any delivered positive reply. Host::open independently
                    // rechecks current peer admission before authorizing pixels.
                    if let Some(cause) = session_ended(lifetime.as_ref()) {
                        agent.note_local_stop(session_stop_reason(cause));
                    }
                    Ok(consent.turn(local_action(
                        &stop,
                        lifetime.as_ref(),
                        source_epoch.as_ref(),
                    )))
                },
            )
            .await;
        // Fence outstanding consent before media/ingress cleanup can await.
        consent.close();
        (self.report)(Event::ShareEnded {
            outcome: format!("{end:?}"),
        });
        if let Ok(mut slot) = self.active.lock() {
            *slot = None;
        }
        let cleanup = self
            .cleanup(&mut driver, &retirement, &audio_retired, &mut linux)
            .await;
        self.after_cleanup(end, cleanup, epoch.as_ref())
    }

    /// A listener timeout is not retirement evidence. Only the original
    /// cleanup's successful source/launch/audio/ingress results permit another
    /// share; ingress stop refuses while any original transport retains it.
    /// Original local-session and policy evidence still take precedence.
    fn after_cleanup(
        &self,
        end: End,
        cleanup: Result<(), Error>,
        epoch: Option<&crate::host_policy::live::Lease>,
    ) -> Result<Ended, Error> {
        cleanup?;
        if let Some(cause) = session_ended(self.lifetime) {
            return Ok(Ended::Session(cause));
        }
        if let Some(epoch) = epoch {
            match epoch.check() {
                Err(crate::host_policy::live::Error::Changed) => return Ok(Ended::PolicyChanged),
                Err(error) => return Err(Error::Policy(error)),
                Ok(_) => {}
            }
        }
        match end {
            End::Listener(Err(error)) if recoverable_listener_failure(error) => {
                // The original share is fully retired. The new listener must
                // establish its own identity and ingress evidence before use.
                Ok(Ended::Failed(Error::Listener(Box::new(error))))
            }
            End::Listener(Err(error)) => Err(Error::Listener(Box::new(error))),
            End::DrainExpired => Err(Error::Cleanup("session")),
            End::Desktop(Err(error)) if error.is_geometry_changed() => {
                Ok(Ended::GeometryChanged(error))
            }
            End::Desktop(Err(error)) if error.is_peer_outcome() => Ok(Ended::Peer),
            End::Desktop(Err(error)) => Ok(Ended::Failed(Error::Desktop(error))),
            End::Desktop(Ok(_)) | End::Listener(Ok(_)) | End::Cancelled => Ok(Ended::Served),
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "host_run/retirement_tests.rs"]
mod retirement_tests;

#[cfg(test)]
#[path = "host_run/cleanup_tests.rs"]
mod cleanup_tests;

#[cfg(test)]
#[path = "host_run/permission_tests.rs"]
mod permission_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strong_host_planning_only_serves_explicitly_protected_families() {
        let addresses = [
            "100.80.0.1".parse().unwrap(),
            "fd7a:115c:a1e0::1".parse().unwrap(),
        ];
        for enabled in [[false, false], [true, false], [false, true], [true, true]] {
            let events = Arc::new(Mutex::new(Vec::new()));
            let sink = events.clone();
            let report: Reporter = Arc::new(move |event| sink.lock().unwrap().push(event));
            let mut probes = Vec::new();
            let expected: Vec<_> = addresses
                .into_iter()
                .filter(|ip: &std::net::IpAddr| enabled[usize::from(ip.is_ipv6())])
                .collect();
            let result = {
                let work = protected_addresses(&addresses, &report, |ipv6| {
                    probes.push(ipv6);
                    std::future::ready(Ok(enabled[usize::from(ipv6)]))
                });
                let mut work = pin!(work);
                let mut task = std::task::Context::from_waker(Waker::noop());
                work.as_mut().poll(&mut task)
            };
            if expected.is_empty() {
                assert_eq!(
                    result,
                    Poll::Ready(Err(Error::Ingress(ingress::Error::StrongHostOff)))
                );
            } else {
                assert_eq!(result, Poll::Ready(Ok(expected)));
            }
            assert_eq!(probes, [false, true]);
            assert_eq!(
                *events.lock().unwrap(),
                [false, true]
                    .into_iter()
                    .filter(|ipv6| !enabled[usize::from(*ipv6)])
                    .map(|ipv6| Event::FamilyNotServed { ipv6 })
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn uncertain_kernel_evidence_never_becomes_a_partial_ingress_plan() {
        let addresses = [
            "100.80.0.1".parse().unwrap(),
            "fd7a:115c:a1e0::1".parse().unwrap(),
        ];
        let report: Reporter = Arc::new(|_| panic!("uncertain evidence is not an omitted family"));
        for failed_family in [false, true] {
            let mut probes = Vec::new();
            let result = {
                let work = protected_addresses(&addresses, &report, |ipv6| {
                    probes.push(ipv6);
                    std::future::ready(if ipv6 == failed_family {
                        Err(ingress::Error::CommandUncertain)
                    } else {
                        Ok(true)
                    })
                });
                let mut work = pin!(work);
                let mut task = std::task::Context::from_waker(Waker::noop());
                work.as_mut().poll(&mut task)
            };
            assert_eq!(
                result,
                Poll::Ready(Err(Error::Ingress(ingress::Error::CommandUncertain)))
            );
            assert_eq!(probes, [false, true][..=usize::from(failed_family)]);
        }
    }

    #[test]
    fn the_shared_pool_holds_a_whole_repair_horizon_of_pictures_at_120_fps() {
        let policy = fr_media::delivery::SendPolicy::default();
        let in_flight = 120 * policy.reference_horizon_micros / 1_000_000 + 1;
        assert!(u64::try_from(SHARED_POOL_PICTURES).unwrap() >= in_flight);
        assert!(SHARED_POOL_PICTURES <= policy.max_cached_pictures);
        assert!(
            SharedFramePool::new(
                ProtocolLimits::ABSOLUTE,
                32 * 1024 * 1024,
                SHARED_POOL_PICTURES
            )
            .is_ok()
        );
    }

    #[test]
    fn geometry_restarts_are_bounded_independently_of_peer_and_fault_outcomes() {
        use asupersync::types::Time;
        let mut geometry = GeometryRestarts::default();
        let start = 100_000_000_000;
        for (offset, delay_ms) in [(0, 250), (1, 500), (2, 1000), (3, 2000), (4, 2000)] {
            assert_eq!(
                geometry.delay(Time::from_nanos(start + offset)),
                Ok(Duration::from_millis(delay_ms))
            );
        }
        assert_eq!(
            geometry.delay(Time::from_nanos(start + 29_999_999_999)),
            Err(Error::GeometryUnstable)
        );
        // A genuinely later window restores only this layout budget.
        assert_eq!(
            geometry.delay(Time::from_nanos(start + 30_000_000_000)),
            Ok(Duration::from_millis(250))
        );
        assert_eq!(Error::GeometryUnstable.code(), "display_geometry_unstable");
    }

    #[test]
    fn geometry_backoff_cannot_reset_its_budget_by_regressing_or_wrapping_time() {
        use asupersync::types::Time;
        let mut geometry = GeometryRestarts::default();
        assert!(geometry.delay(Time::from_nanos(u64::MAX - 10)).is_ok());
        assert_eq!(geometry.delay(Time::ZERO), Err(Error::Runtime));
        for tick in 1..5 {
            assert!(
                geometry
                    .delay(Time::from_nanos(u64::MAX - 10 + tick))
                    .is_ok()
            );
        }
        assert_eq!(
            geometry.delay(Time::from_nanos(u64::MAX)),
            Err(Error::GeometryUnstable)
        );
    }

    #[test]
    fn session_end_codes_name_only_what_the_evidence_names() {
        use crate::session_monitor::{Error as E, State};
        for (cause, code) in [
            (E::Native(State::Locked), "session_locked"),
            (E::Native(State::Inactive), "session_inactive"),
            (E::Native(State::Suspending), "session_suspending"),
            (E::Native(State::SessionUnavailable), "session_ended"),
            (
                E::Native(State::IdentityChanged),
                "session_identity_changed",
            ),
            (E::EvidenceExpired, "session_evidence_lost"),
            (E::ProcessExited, "session_evidence_lost"),
            (E::Native(State::Failed), "session_evidence_lost"),
        ] {
            assert_eq!(Error::SessionEnded(cause).code(), code, "{cause:?}");
        }
        assert_eq!(
            Error::SessionMonitor(E::OpeningExpired).code(),
            "session_monitor_unavailable"
        );
    }

    #[test]
    fn only_a_lock_or_a_suspend_suspends_a_controlled_lease() {
        use crate::session_monitor::{Error as E, State};
        // What the controller reads as `host_session_suspended`.
        for cause in [E::Native(State::Locked), E::Native(State::Suspending)] {
            assert_eq!(session_stop_reason(cause), StopReason::Suspended);
        }
        // Everything else ends the lease's authority (`host_session_ended`):
        // a switch or logout, a changed identity, and lost evidence, which is
        // never reported as a lock.
        for cause in [
            E::Native(State::Inactive),
            E::Native(State::SessionUnavailable),
            E::Native(State::IdentityChanged),
            E::Native(State::Failed),
            E::EvidenceExpired,
            E::ProcessExited,
        ] {
            assert_eq!(session_stop_reason(cause), StopReason::AuthorityEnded);
        }
    }

    /// A probed executor with the whole required core but no line scrolling.
    fn core() -> Capabilities {
        REQUIRED_CONTROL
            .into_iter()
            .fold(Capabilities::default(), Capabilities::with)
    }

    #[test]
    fn control_is_the_static_policy_met_with_the_probed_executor() {
        use fr_wire::control::{LINE_SCROLL_CAPABILITY, LINE_SCROLL_VERSION};
        let all = [
            Capability::Keys,
            Capability::Repeat,
            Capability::Absolute,
            Capability::Buttons,
            Capability::Relative,
            Capability::PixelScroll,
            Capability::LineScroll,
            Capability::Text,
        ];
        let everything = all
            .into_iter()
            .fold(Capabilities::default(), Capabilities::with);
        // A probe never widens the static policy.
        assert_eq!(grantable(everything), Ok(control_capabilities()));
        // Several X screens or unmapped wheel buttons: the core, no wheel.
        assert_eq!(grantable(core()), Ok(core()));
        // A missing core operation is named; a missing optional one is unoffered.
        for missing in REQUIRED_CONTROL {
            let probed = all
                .into_iter()
                .filter(|&c| c != missing)
                .fold(Capabilities::default(), Capabilities::with);
            assert_eq!(grantable(probed), Err(missing));
        }
        assert_eq!(grantable(Capabilities::default()), Err(Capability::Keys));
        // Line scrolling is offered, optionally, only when grantable.
        let wheel = grantable(core().with(Capability::LineScroll)).unwrap();
        let line_scroll = |c: &fr_wire::negotiation::Capability| c.name == LINE_SCROLL_CAPABILITY;
        let with = offer(Some(wheel), false, false, false);
        let without = offer(Some(core()), false, false, false);
        assert_eq!(with.capabilities.len(), without.capabilities.len() + 1);
        assert!(
            with.capabilities
                .iter()
                .any(|c| line_scroll(c) && c.version == LINE_SCROLL_VERSION && !c.required)
        );
        assert!(!without.capabilities.iter().any(line_scroll));
        assert!(
            !offer(None, true, true, true)
                .capabilities
                .iter()
                .any(line_scroll)
        );
        assert!(with.validate().is_ok());
        assert!(offer(Some(wheel), true, true, true).validate().is_ok());
        assert_eq!(
            Error::InputAgentUnavailable(PlatformError::Unavailable).code(),
            "input_agent_unavailable"
        );
        assert_eq!(
            Error::ControlCapabilityMissing(Capability::Keys).code(),
            "control_capability_missing"
        );
    }

    #[test]
    fn host_offer_matches_the_native_viewer_bootstrap_capabilities() {
        use fr_wire::{attachment, decoder, display, negotiation::Role};
        let observe = offer(None, false, false, false);
        assert_eq!(observe.role, Role::Observe);
        let names: Vec<_> = observe
            .capabilities
            .iter()
            .map(|c| c.name.clone())
            .collect();
        for required in [
            display::CAPABILITY,
            decoder::CAPABILITY,
            attachment::CAPABILITY,
            attachment::DELIVERY_CAPABILITY,
        ] {
            assert!(names.iter().any(|n| n == required), "{required}");
        }
        // Cursor forwarding, reference recovery and attachment credit are
        // optional; bootstrap stays mandatory. Recovery is used in both
        // modes: a controller's input stays suspended until it completes.
        assert!(observe.capabilities.iter().all(|c| c.required
            != (c.name == fr_wire::cursor::CAPABILITY
                || c.name == fr_wire::recovery_request::CAPABILITY
                || c.name == attachment::credit::CAPABILITY)));
        assert!(observe.capabilities.iter().any(|c| {
            c.name == attachment::credit::CAPABILITY && c.version == attachment::credit::VERSION
        }));
        assert!(observe.capabilities.iter().any(|c| {
            c.name == fr_wire::recovery_request::CAPABILITY
                && c.version == fr_wire::recovery_request::VERSION
        }));
        // Control boundaries are offered only with an input agent, optionally.
        let control = offer(Some(core()), false, false, false);
        assert_eq!(control.capabilities.len(), 13);
        assert!(control.capabilities.iter().any(|cap| {
            cap.name == fr_wire::input_ticket::READINESS_CAPABILITY
                && cap.version == fr_wire::input_ticket::READINESS_VERSION
                && !cap.required
        }));
        assert_eq!(
            control.capabilities.iter().filter(|c| c.required).count(),
            4
        );
        // Clipboard adds three optional boundaries and the optional bulk-record
        // extension, only with control.
        assert_eq!(offer(None, true, false, false), observe);
        let clipboard = offer(Some(core()), true, false, false);
        assert_eq!(clipboard.capabilities.len(), 17);
        assert_eq!(
            clipboard.capabilities.iter().filter(|c| c.required).count(),
            4
        );
        // The drop directory adds three optional file boundaries and the optional
        // bulk-record extension, only with control; the required set stays fixed.
        assert_eq!(offer(None, false, false, true), observe);
        let files = offer(Some(core()), false, false, true);
        assert_eq!(files.capabilities.len(), control.capabilities.len() + 4);
        assert_eq!(files.capabilities.iter().filter(|c| c.required).count(), 4);
        for (name, version) in crate::session_startup::FILE_CAPABILITIES {
            assert!(
                files
                    .capabilities
                    .iter()
                    .any(|c| c.name == name && c.version == version && !c.required),
                "{name}"
            );
        }
        assert!(files.validate().is_ok());
        for enabled in [&clipboard, &files] {
            assert!(enabled.capabilities.iter().any(|c| {
                c.name == attachment::BULK_RECORD_CAPABILITY
                    && c.version == attachment::BULK_RECORD_VERSION
                    && !c.required
            }));
        }
        assert!(
            control
                .capabilities
                .iter()
                .all(|c| c.name != attachment::BULK_RECORD_CAPABILITY)
        );
        for allowed in [
            Capability::Keys,
            Capability::Repeat,
            Capability::Absolute,
            Capability::Buttons,
            Capability::LineScroll,
            Capability::PixelScroll,
            Capability::Text,
            Capability::Relative,
        ] {
            assert!(control_capabilities().contains(allowed));
        }
    }

    #[test]
    fn pixel_scroll_is_offered_only_after_a_positive_executor_probe() {
        use fr_wire::control::{PIXEL_SCROLL_CAPABILITY, requestable, with_pixel_scroll};
        let client = with_pixel_scroll(fr_client::native::control_offer()).unwrap();
        for files in [false, true] {
            for download in [false, true] {
                for pixels in [false, true] {
                    let mut probed = core().with(Capability::LineScroll);
                    if pixels {
                        probed = probed.with(Capability::PixelScroll);
                    }
                    let granted = grantable(probed).unwrap();
                    for adaptive in [false, true] {
                        let host = selected_offer(
                            (Some(granted), false, files, download, false),
                            false,
                            adaptive,
                        )
                        .unwrap();
                        assert!(host.validate().is_ok());
                        assert_eq!(
                            host.capabilities
                                .iter()
                                .any(|c| c.name == PIXEL_SCROLL_CAPABILITY),
                            pixels
                        );
                        let selected = host.intersect(&client).unwrap();
                        assert_eq!(
                            requestable(&selected.capabilities).contains(Capability::PixelScroll),
                            pixels
                        );
                        assert!(
                            requestable(&selected.capabilities).contains(Capability::LineScroll)
                        );
                    }
                }
            }
        }
        let observe = selected_offer((None, false, false, false, false), false, false).unwrap();
        assert!(
            !observe
                .capabilities
                .iter()
                .any(|c| c.name == PIXEL_SCROLL_CAPABILITY)
        );
        // An old client omits precise scrolling without losing ordinary control.
        let host = selected_offer(
            (Some(control_capabilities()), false, false, false, false),
            false,
            false,
        )
        .unwrap();
        let selected = host.intersect(&fr_client::native::control_offer()).unwrap();
        assert!(!requestable(&selected.capabilities).contains(Capability::PixelScroll));
    }

    #[test]
    fn committed_text_is_offered_only_for_the_real_probed_executor() {
        use fr_wire::control::{TEXT_CAPABILITY, requestable, with_committed_text};
        let client = with_committed_text(fr_client::native::control_offer()).unwrap();
        for text in [false, true] {
            let probed = if text {
                core().with(Capability::Text)
            } else {
                core()
            };
            let host = selected_offer(
                (Some(grantable(probed).unwrap()), false, false, false, false),
                false,
                false,
            )
            .unwrap();
            assert_eq!(
                host.capabilities.iter().any(|c| c.name == TEXT_CAPABILITY),
                text
            );
            assert_eq!(
                requestable(&host.intersect(&client).unwrap().capabilities)
                    .contains(Capability::Text),
                text
            );
            assert!(
                !requestable(
                    &host
                        .intersect(&fr_client::native::control_offer())
                        .unwrap()
                        .capabilities
                )
                .contains(Capability::Text)
            );
        }
        let observe = selected_offer((None, false, false, false, false), false, false).unwrap();
        assert!(
            !observe
                .capabilities
                .iter()
                .any(|c| c.name == TEXT_CAPABILITY)
        );
    }

    #[test]
    fn host_audio_offer_requires_local_enable_and_preserves_the_control_extension() {
        // Audio-down is offered only with the local enable, and optionally.
        for control_offer in [false, true] {
            let without = offer(control_offer.then(core), false, false, false);
            assert!(
                without
                    .capabilities
                    .iter()
                    .all(|c| c.name != fr_wire::audio::CAPABILITY)
            );
            let with = offer(control_offer.then(core), false, true, false);
            // Control also offers the optional native-audio-control extension.
            assert_eq!(
                with.capabilities.len(),
                without.capabilities.len() + 1 + usize::from(control_offer)
            );
            assert_eq!(
                with.capabilities
                    .iter()
                    .any(|c| { c.name == fr_wire::audio_control::CAPABILITY && !c.required }),
                control_offer
            );
            assert!(with.capabilities.iter().any(|c| {
                c.name == fr_wire::audio::CAPABILITY
                    && c.version == fr_wire::audio::VERSION
                    && !c.required
            }));
            assert!(with.validate().is_ok());
        }
    }

    #[test]
    fn default_and_explicit_adaptive_requests_offer_optional_receiver_metrics() {
        for (profile, default_metrics) in [
            ((None, false, false, false, false), true),
            ((Some(core()), false, false, false, false), true),
            ((Some(core()), true, true, false, false), true),
            ((Some(core()), true, false, true, false), true),
            ((Some(core()), true, true, true, false), false),
        ] {
            for adaptive in [false, true] {
                let request = request(
                    1,
                    HostBootId::from_raw(9),
                    5,
                    Scope::OwnUser,
                    profile,
                    true,
                    adaptive,
                )
                .unwrap();
                let offer =
                    finish_runtime_offer(request.session.offer, adaptive, false, None, None)
                        .unwrap();
                offer.validate().unwrap();
                assert_eq!(offer.limits, ProtocolLimits::ABSOLUTE);
                assert_eq!(
                    offer.capabilities.iter().any(|cap| {
                        cap.name == fr_wire::receiver_metrics::CAPABILITY
                            && cap.version == fr_wire::receiver_metrics::VERSION
                            && !cap.required
                    }),
                    adaptive || default_metrics
                );
            }
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)] // Preserve the full bounded native-feature composition matrix.
    fn automatic_receiver_metrics_never_displace_valid_native_feature_profiles() {
        for options in 0u8..32 {
            let clipboard = options & 1 != 0;
            let audio = options & 2 != 0;
            let files = options & 4 != 0;
            let download = options & 8 != 0;
            let microphone = options & 16 != 0;
            for input in 0u8..8 {
                let mut capabilities = core();
                for (bit, capability) in [
                    (1, Capability::LineScroll),
                    (2, Capability::PixelScroll),
                    (4, Capability::Text),
                ] {
                    if input & bit != 0 {
                        capabilities = capabilities.with(capability);
                    }
                }
                // Recreate the previously available feature-only profile;
                // rescue may add telemetry, never turn a valid profile invalid.
                let original = (|| {
                    let base = if download {
                        let base = if files {
                            host_offer_with_duplex(true, clipboard, audio)
                        } else {
                            host_offer_with_download(true, clipboard, audio, true)
                        };
                        if capabilities.contains(Capability::LineScroll) {
                            with_line_scroll(base)
                        } else {
                            base
                        }
                    } else {
                        offer(Some(capabilities), clipboard, audio, files)
                    };
                    let base = if microphone {
                        fr_wire::audio_up::with_microphone(base)?
                    } else {
                        base
                    };
                    let base = if capabilities.contains(Capability::PixelScroll) {
                        fr_wire::control::with_pixel_scroll(base)?
                    } else {
                        base
                    };
                    let base = if capabilities.contains(Capability::Text) {
                        fr_wire::control::with_available_committed_text(base)?
                    } else {
                        base
                    };
                    base.validate()?;
                    Ok::<_, fr_wire::negotiation::Error>(base)
                })();
                let current = selected_offer(
                    (Some(capabilities), clipboard, files, download, microphone),
                    audio,
                    false,
                );
                let Ok(original) = original else {
                    assert!(current.is_err());
                    continue;
                };
                let current = current.expect("a valid existing profile must remain available");
                for scales in [false, true] {
                    for folder in [false, true] {
                        if folder && !download {
                            continue;
                        }
                        let previous = (|| {
                            let mut previous = original.clone();
                            if scales {
                                previous = fr_wire::display::picture::with_capability(previous)?;
                            }
                            if folder {
                                previous = crate::session_startup::with_folder_sync(previous)?;
                            }
                            Ok::<_, fr_wire::negotiation::Error>(previous)
                        })();
                        let actual = finish_runtime_offer(
                            current.clone(),
                            false,
                            scales,
                            folder.then_some(JobMode::Flat),
                            None,
                        );
                        if let Ok(previous) = previous {
                            let actual =
                                actual.expect("existing hardware/file profile stays available");
                            actual.validate().unwrap();
                            assert_eq!(actual.limits, previous.limits);
                            assert!(
                                actual.capabilities.len() <= fr_wire::negotiation::MAX_CAPABILITIES
                            );
                            assert!(
                                previous
                                    .capabilities
                                    .iter()
                                    .all(|cap| actual.capabilities.contains(cap))
                            );
                            assert_eq!(
                                actual
                                    .capabilities
                                    .iter()
                                    .any(|cap| cap.name == fr_wire::receiver_metrics::CAPABILITY),
                                previous.capabilities.len()
                                    < fr_wire::negotiation::MAX_CAPABILITIES
                            );
                        } else {
                            assert!(actual.is_err());
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn microphone_is_separately_offered_only_with_the_original_control_profile() {
        for adaptive in [false, true] {
            let plain =
                selected_offer((Some(core()), true, false, false, false), false, adaptive).unwrap();
            assert!(
                plain
                    .capabilities
                    .iter()
                    .all(|cap| cap.name != fr_wire::audio_up::CAPABILITY)
            );
            let enabled =
                selected_offer((Some(core()), true, false, false, true), false, adaptive).unwrap();
            assert!(
                enabled
                    .capabilities
                    .iter()
                    .any(|cap| cap.name == fr_wire::audio_up::CAPABILITY && !cap.required)
            );
            assert!(
                enabled
                    .capabilities
                    .iter()
                    .all(|cap| cap.name != fr_wire::audio::CAPABILITY)
            );
            for cap in &plain.capabilities {
                assert!(enabled.capabilities.contains(cap));
            }
            enabled.validate().unwrap();
        }
        assert!(selected_offer((None, false, false, false, true), false, false).is_err());
    }

    #[test]
    fn every_request_allocates_fresh_unpredictable_identifiers() {
        let boot = HostBootId::from_raw(9);
        let a = request(
            1,
            boot,
            5,
            Scope::OwnUser,
            (None, false, false, false, false),
            false,
            false,
        )
        .unwrap();
        let b = request(
            2,
            boot,
            5,
            Scope::OwnUser,
            (Some(core()), false, false, false, false),
            false,
            false,
        )
        .unwrap();
        let c = request(
            3,
            boot,
            5,
            Scope::OwnUser,
            (Some(core()), true, false, false, false),
            false,
            false,
        )
        .unwrap();
        let d = request(
            4,
            boot,
            5,
            Scope::OwnUser,
            (None, false, false, false, false),
            true,
            false,
        )
        .unwrap();
        let files = request(
            5,
            boot,
            5,
            Scope::OwnUser,
            (Some(core()), false, true, false, false),
            false,
            false,
        )
        .unwrap();
        assert_eq!(files.session.offer, offer(Some(core()), false, false, true));
        assert_ne!(
            a.session.binding.remote_session,
            b.session.binding.remote_session
        );
        assert_ne!(a.connection_id, b.connection_id);
        assert_eq!(a.session.binding.os_session.as_raw(), 5);
        assert!(!a.session.require_approval);
        assert_eq!(a.admission.scope, Scope::OwnUser);
        assert_eq!(a.session.offer, offer(None, false, false, false));
        assert_eq!(b.session.offer, offer(Some(core()), false, false, false));
        assert_eq!(c.session.offer, offer(Some(core()), true, false, false));
        assert_eq!(d.session.offer, offer(None, false, true, false));
    }

    #[test]
    #[allow(clippy::too_many_lines)] // One ordered list of refusals before any I/O.
    fn run_refuses_relative_worker_or_empty_display_before_any_io() {
        let options = Options {
            socket: None,
            port: 8443,
            interface: "tailscale0".into(),
            worker: PathBuf::from("fr-media-worker"),
            display: if cfg!(target_os = "macos") {
                String::new()
            } else {
                ":0".into()
            },
            xauthority: None,
            trust_roots: PathBuf::from(fr_tailnet::trust::SYSTEM_BUNDLE),
            sharing: Scope::OwnUser,
            fps: 30,
            bitrate: 8_000_000,
            adaptive_capture: false,
            ingress_tools: None,
            once: true,
            handle_signals: false,
            input_agent: None,
            clipboard: false,
            audio: None,
            microphone: None,
            files: None,
            file_send: None,
            directory: false,
            session_monitor: cfg!(target_os = "macos").then(|| session_monitor::Configuration {
                image: PathBuf::from("/unprovisioned/fr-session-monitor"),
                selection: session_monitor::Selection::macos(rustix::process::geteuid().as_raw()),
            }),
        };
        let report: Reporter = Arc::new(|_| {});
        let stop = Arc::new(StopHandle::default());
        assert_eq!(run(&options, &report, &stop), Err(Error::Configuration));
        for (fps, bitrate) in [
            (0, 8_000_000),
            (241, 8_000_000),
            (30, 9_999),
            (30, 200_000_001),
        ] {
            let mut invalid_video = options.clone();
            invalid_video.worker = PathBuf::from("/unprovisioned/fr-media-worker");
            invalid_video.input_agent = Some(PathBuf::from("/unprovisioned/fr-input-agent"));
            invalid_video.fps = fps;
            invalid_video.bitrate = bitrate;
            // Configuration refusal must precede even the local executor probe.
            assert_eq!(
                run(&invalid_video, &report, &stop),
                Err(Error::Configuration)
            );
        }
        let mut adaptive_only = options.clone();
        adaptive_only.worker = PathBuf::from("/unprovisioned/fr-media-worker");
        adaptive_only.adaptive_capture = true;
        assert_eq!(check(&adaptive_only), Ok(()));
        let mut foreign_lifetime = adaptive_only.clone();
        foreign_lifetime.session_monitor = Some(session_monitor::Configuration {
            image: PathBuf::from("/unprovisioned/fr-session-monitor"),
            selection: session_monitor::Selection::macos(rustix::process::geteuid().as_raw() ^ 1),
        });
        assert_eq!(
            check(&foreign_lifetime),
            Err(Error::SessionMonitor(session_monitor::Error::Selection))
        );
        if cfg!(target_os = "macos") {
            let mut absent_lifetime = adaptive_only.clone();
            absent_lifetime.session_monitor = None;
            assert_eq!(
                check(&absent_lifetime),
                Err(Error::SessionMonitor(session_monitor::Error::Selection))
            );
        }
        let mut relative_agent = options.clone();
        relative_agent.worker = PathBuf::from("/usr/bin/fr-media-worker");
        relative_agent.input_agent = Some(PathBuf::from("fr-input-agent"));
        assert_eq!(
            run(&relative_agent, &report, &stop),
            Err(Error::Configuration)
        );
        // A drop directory alone (no input agent, so no lease) is refused.
        let private =
            std::env::temp_dir().join(format!("fr-host-run-files-{}", std::process::id()));
        std::fs::create_dir_all(&private).unwrap();
        std::fs::set_permissions(
            &private,
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        )
        .unwrap();
        let mut files_only = options.clone();
        files_only.worker = PathBuf::from("/usr/bin/fr-media-worker");
        files_only.files = Some(
            crate::native_files::Directory::open(&private, crate::native_files::Limits::default())
                .unwrap(),
        );
        assert_eq!(run(&files_only, &report, &stop), Err(Error::Configuration));
        let _ = std::fs::remove_dir(&private);
        // The clipboard enable alone (no input agent, so no lease) is refused.
        let mut clipboard_only = options.clone();
        clipboard_only.worker = PathBuf::from("/usr/bin/fr-media-worker");
        clipboard_only.clipboard = true;
        assert_eq!(
            run(&clipboard_only, &report, &stop),
            Err(Error::Configuration)
        );
        let mut empty = options.clone();
        empty.worker = PathBuf::from("/usr/bin/fr-media-worker");
        empty.display = if cfg!(target_os = "macos") {
            ":0".into()
        } else {
            String::new()
        };
        assert_eq!(run(&empty, &report, &stop), Err(Error::Configuration));
        // A relative audio server or a hostile sink name refuses before I/O.
        for (server, sink) in [
            ("run/user/1000/pulse/native", None),
            ("/run/user/1000/pulse/native", Some("bad sink")),
            ("/run/user/1000/pulse/native", Some("@DEFAULT_SINK@")),
        ] {
            let mut audio = options.clone();
            audio.worker = PathBuf::from("/usr/bin/fr-media-worker");
            audio.audio = Some(AudioOptions::Pulse {
                server: PathBuf::from(server),
                sink: sink.map(str::to_owned),
            });
            assert_eq!(run(&audio, &report, &stop), Err(Error::Configuration));
        }
    }

    #[test]
    fn credential_termination_drains_the_share_before_returning_its_original_error() {
        use std::cell::Cell;
        for outcome in [Ok(()), Err(Error::Tailnet(fr_tailnet::Error::KeyExpired))] {
            let runtime = RuntimeBuilder::current_thread()
                .enable_platform_reactor(true)
                .build()
                .unwrap();
            let broker = runtime.request_cx_with_budget(Budget::INFINITE);
            let peer = runtime.request_cx_with_budget(Budget::INFINITE);
            let active = Mutex::new(Some(peer.clone()));
            let stop = StopHandle::default();
            let (polls, cleaned) = (Cell::new(0), Cell::new(false));
            let expected = outcome.clone();
            let result = runtime.block_on(supervise(
                poll_fn(|_| {
                    polls.set(polls.get() + 1);
                    assert_eq!(polls.get(), 1, "never repoll terminal renewal");
                    Poll::Ready(outcome.clone())
                }),
                async {
                    assert!(stop.is_requested());
                    assert!(peer.is_cancel_requested(), "fence before cleanup");
                    asupersync::time::sleep(broker.now(), Duration::from_millis(1)).await;
                    assert!(!broker.is_cancel_requested());
                    cleaned.set(true);
                    Ok(())
                },
                &active,
                &stop,
                |_| false,
            ));
            assert_eq!(result, expected);
            assert!(cleaned.get(), "credential failure must not abandon cleanup");
        }
    }

    #[test]
    fn requested_stop_preserves_cleanup_failure_instead_of_reporting_success() {
        let runtime = RuntimeBuilder::current_thread()
            .enable_platform_reactor(true)
            .build()
            .unwrap();
        let peer = runtime.request_cx_with_budget(Budget::INFINITE);
        let active = Mutex::new(Some(peer.clone()));
        let stop = StopHandle::default();
        let result = runtime.block_on(supervise(
            std::future::pending(),
            async {
                assert!(peer.is_cancel_requested());
                Err(Error::Cleanup("source"))
            },
            &active,
            &stop,
            |_| {
                stop.request();
                false
            },
        ));
        assert_eq!(result, Err(Error::Cleanup("source")));
    }

    #[test]
    fn a_session_end_reaches_the_share_before_its_supervisor_is_fenced() {
        use std::cell::Cell;
        let runtime = RuntimeBuilder::current_thread()
            .enable_platform_reactor(true)
            .build()
            .unwrap();
        let peer = runtime.request_cx_with_budget(Budget::INFINITE);
        let active = Mutex::new(Some(peer.clone()));
        let stop = StopHandle::default();
        let turns = Cell::new(0);
        let result = runtime.block_on(supervise(
            std::future::pending(),
            poll_fn(|_| {
                turns.set(turns.get() + 1);
                if turns.get() == 1 {
                    // The share's own local action runs in this turn and can
                    // name the cause: nothing has stopped or fenced it yet.
                    assert!(!stop.is_requested());
                    assert!(!peer.is_cancel_requested());
                    return Poll::Pending;
                }
                // Then the end is a stop like any other: fence before cleanup.
                assert!(stop.is_requested());
                assert!(peer.is_cancel_requested());
                Poll::Ready(Ok(()))
            }),
            &active,
            &stop,
            // The selected session's evidence has ended.
            |_| true,
        ));
        assert_eq!(result, Ok(()));
        assert_eq!(turns.get(), 2);
    }

    #[test]
    fn a_stop_during_the_certificate_fetch_ends_the_wait_without_polling_it() {
        let runtime = RuntimeBuilder::current_thread()
            .enable_platform_reactor(true)
            .build()
            .unwrap();
        let stop = StopHandle::default();
        let mut handled = (None, None);
        let mut signals = Watch::new(&mut handled);
        let done = runtime.block_on(unless_stopped(async { 7 }, &stop, &mut signals, None));
        assert_eq!(done, Some(7));
        stop.request();
        let polled = std::cell::Cell::new(false);
        let stopped = runtime.block_on(unless_stopped(
            async {
                polled.set(true);
                7
            },
            &stop,
            &mut signals,
            None,
        ));
        assert_eq!(stopped, None);
        assert!(!polled.get());
    }

    #[test]
    fn capture_pacing_never_outruns_the_encoder_frame_rate() {
        assert_eq!(capture_interval(30), Some(Duration::from_micros(33_334)));
        assert_eq!(capture_interval(15), Some(Duration::from_micros(66_667)));
        assert_eq!(capture_interval(1), Some(Duration::from_secs(1)));
        assert_eq!(capture_interval(0), None);
    }

    #[test]
    fn quality_backend_checks_cover_exact_and_resolved_hardware_choices() {
        let encoders = [
            Encoder::SoftwareExplicit,
            Encoder::Nvenc,
            Encoder::Vaapi,
            #[cfg(target_os = "macos")]
            Encoder::VideoToolbox,
            #[cfg(windows)]
            Encoder::MediaFoundation,
        ];
        for encoder in encoders {
            for adaptive in [false, true] {
                assert_eq!(
                    check_quality(adaptive, encoder.into(), WorkstationProfile::Auto),
                    Ok(())
                );
            }
            for quality in [WorkstationProfile::Text, WorkstationProfile::Motion] {
                assert_eq!(
                    check_quality(false, encoder.into(), quality),
                    Err(Error::QualityRequiresAdaptiveCapture)
                );
                let result = check_quality(true, encoder.into(), quality);
                if encoder.backend().accepts_rate_capture() {
                    assert_eq!(result, Ok(()));
                } else {
                    assert_eq!(result, Err(Error::QualityBackendUnavailable(encoder)));
                    assert_eq!(
                        result.unwrap_err().code(),
                        "quality_bitrate_backend_unavailable"
                    );
                }
            }
        }
        for quality in [WorkstationProfile::Text, WorkstationProfile::Motion] {
            // Auto selection may proceed to its real hardware probes, but the
            // winner must pass the same concrete check before any listener.
            assert_eq!(
                check_quality(true, EncoderSelection::AutomaticHardware, quality),
                Ok(())
            );
            assert_eq!(
                check_quality(true, Encoder::Vaapi.into(), quality),
                Err(Error::QualityBackendUnavailable(Encoder::Vaapi))
            );
        }
    }

    #[test]
    fn a_denied_certificate_request_has_its_own_refusal_code() {
        assert_eq!(
            Error::Tailnet(fr_tailnet::Error::LocalApiDenied).code(),
            "tailscale_permission_denied"
        );
        assert_eq!(
            Error::Tailnet(fr_tailnet::Error::LocalApiUnavailable).code(),
            "tailscale_unavailable"
        );
    }
}
