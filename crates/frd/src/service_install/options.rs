//! Strict installer parsing. Omitted authority flags inherit saved startup
//! policy; explicit `none` and `own-user` MUST remain in the service definition.
use super::{InstallOptions, ServiceError, ServiceKind, ServiceListener};
use std::{
    collections::BTreeSet,
    path::{Component, Path, PathBuf},
};

impl InstallOptions {
    /// Parse arguments after `install`, rejecting ambiguous requests before I/O.
    pub fn parse_cli(args: &[String]) -> Result<Self, ServiceError> {
        let mut options = Self::default();
        let mut seen = BTreeSet::new();
        let mut iter = args.iter();
        while let Some(flag) = iter.next() {
            if flag == "--" {
                // Everything after `--` is for `frd run` (validated below).
                options.run_args = iter.by_ref().cloned().collect();
                break;
            }
            let key = match flag.as_str() {
                "--user" | "--system" => "service-kind",
                "--port" | "--browser-port" => "listener-port",
                other => other,
            };
            if !seen.insert(key) {
                return Err(ServiceError::InvalidOptions);
            }
            match flag.as_str() {
                "--json" => {}
                "--dry-run" => options.dry_run = true,
                "--user" => options.kind = ServiceKind::default_for_platform(),
                "--system" => options.kind = system_kind(),
                "--port" | "--browser-port" => {
                    options.service_port = value(&mut iter)?
                        .parse()
                        .map_err(|_| ServiceError::InvalidOptions)?;
                    options.listener = if flag == "--browser-port" {
                        ServiceListener::Browser
                    } else {
                        ServiceListener::Native
                    };
                }
                "--socket" => options.socket_path = Some(PathBuf::from(value(&mut iter)?)),
                "--config" => options.config_path = Some(PathBuf::from(value(&mut iter)?)),
                "--approval" => {
                    options.approval_mode = match value(&mut iter)? {
                        "unattended" => "none".into(),
                        value => value.to_owned(),
                    }
                }
                "--sharing" => value(&mut iter)?.clone_into(&mut options.sharing_scope),
                "--software-explicit" => options.software_explicit = true,
                _ => return Err(ServiceError::InvalidOptions),
            }
        }
        options.validate()?;
        Ok(options)
    }

    /// No untrusted value is silently replaced by a more permissive default.
    /// This validates programmatic callers as well as the CLI, even for dry runs.
    pub fn validate(&self) -> Result<(), ServiceError> {
        if self.service_port == 0
            || !matches!(self.approval_mode.as_str(), "" | "local" | "none")
            || !matches!(self.sharing_scope.as_str(), "" | "own-user" | "tailnet")
        {
            return Err(ServiceError::InvalidOptions);
        }
        for path in std::iter::once(&self.exec_path)
            .chain(self.socket_path.iter())
            .chain(self.config_path.iter())
            .chain(self.custom_unit_dir.iter())
        {
            validate_path(path)?;
        }
        if self.config_path.is_some()
            && !matches!(
                self.kind,
                ServiceKind::SystemdUser | ServiceKind::SystemdSystem
            )
        {
            return Err(ServiceError::UnsupportedPlatform {
                detail: "saved host policy is currently supported only by the Linux host".into(),
            });
        }
        if self.kind == ServiceKind::WindowsService {
            return Err(windows_service_unavailable());
        }
        // Capture and input belong to a login session's window server; a
        // daemon has none, so it could only refuse at every start.
        if self.kind == ServiceKind::LaunchdDaemon {
            return Err(ServiceError::UnsupportedPlatform {
                detail: "a LaunchDaemon runs outside every login session, where macOS allows no screen capture or input; install the per-user LaunchAgent (frd install --user)".into(),
            });
        }
        if self.listener == ServiceListener::Browser
            && (!cfg!(host_stack)
                || self.kind != ServiceKind::default_for_platform()
                || !matches!(
                    self.kind,
                    ServiceKind::SystemdUser | ServiceKind::LaunchdAgent
                ))
        {
            return Err(ServiceError::HostProfileUnavailable {
                code: "browser_host_unsupported",
                detail: "browser hosting requires a Linux graphical user service or a macOS host LaunchAgent in the current graphical login",
            });
        }
        let encoder_selected = self.validate_run_args()?;
        if matches!(
            self.kind,
            ServiceKind::SystemdUser | ServiceKind::SystemdSystem | ServiceKind::LaunchdAgent
        ) {
            // Reject missing/contradictory selection, not a hardware choice
            // merely because the CPU legacy flag is absent. Native hardware
            // availability still has to be established by the actual worker.
            if !self.software_explicit && !encoder_selected {
                return Err(ServiceError::HostProfileUnavailable {
                    code: "hardware_hevc_unavailable",
                    detail: if self.kind == ServiceKind::LaunchdAgent {
                        "frd run needs an explicit encoder: pass -- --encoder videotoolbox (or auto); software is never an automatic fallback"
                    } else {
                        "frd run needs an explicit encoder: pass --software-explicit or pass -- --encoder auto|nvenc|vaapi|software; auto probes hardware only"
                    },
                });
            }
            if self.approval_mode == "local" {
                self.validate_local_approval()?;
            }
        }
        Ok(())
    }
}
impl InstallOptions {
    /// A user service can carry the same explicit desktop selection as a
    /// foreground host. Installation supplies no consent or lifecycle evidence:
    /// startup still requires the original monitor and packaged approval UI.
    fn validate_local_approval(&self) -> Result<(), ServiceError> {
        let unavailable = || ServiceError::HostProfileUnavailable {
            code: "local_approval_unavailable",
            detail: if self.kind == ServiceKind::LaunchdAgent {
                "local approval needs a macOS host build and a per-user LaunchAgent in the selected console session; startup revalidates that session and the packaged approval UI"
            } else {
                "local approval needs a user service with -- --logind-session ID for the shared graphical desktop, without --headless; only a browser service may select its approval/Stop sharing image with --observation-indicator; startup revalidates the session and UI"
            },
        };
        #[cfg(target_os = "linux")]
        if self.kind == ServiceKind::SystemdUser {
            let run = crate::host_policy::options::RunOptions::parse(&self.run_args)
                .map_err(|_| ServiceError::InvalidOptions)?;
            if run.logind_session.is_some()
                && !run.headless
                && (run.observation_indicator.is_none()
                    || self.listener == ServiceListener::Browser)
            {
                return Ok(());
            }
        }
        #[cfg(all(target_os = "macos", host_stack))]
        if self.kind == ServiceKind::LaunchdAgent {
            let run = crate::host_policy::options::RunOptions::parse(&self.run_args)
                .map_err(|_| ServiceError::InvalidOptions)?;
            if run.logind_session.is_none() && !run.headless && run.display.is_none() {
                return Ok(());
            }
        }
        Err(unavailable())
    }

    /// Parse carried flags with the real host parser and return whether they
    /// explicitly select an encoder. The renderer retains those original args;
    /// this never inserts a software flag, changes authority policy or probes GPU
    /// availability at installation time.
    fn validate_run_args(&self) -> Result<bool, ServiceError> {
        if self.run_args.is_empty() && self.listener == ServiceListener::Native {
            return Ok(false);
        }
        #[cfg(not(host_stack))]
        return Err(ServiceError::UnsupportedPlatform {
            detail: if cfg!(target_os = "macos") {
                "this frd was built without the macos-host feature, so it cannot validate (or run) frd run options"
            } else {
                "frd run options are currently supported only by the Linux and macOS hosts"
            }
            .into(),
        });
        #[cfg(host_stack)]
        self.validate_host_run_args()
    }

    #[cfg(host_stack)]
    fn validate_host_run_args(&self) -> Result<bool, ServiceError> {
        use crate::host_policy::options::RunOptions;
        let supported = if cfg!(target_os = "macos") {
            self.kind == ServiceKind::LaunchdAgent
        } else {
            matches!(
                self.kind,
                ServiceKind::SystemdUser | ServiceKind::SystemdSystem
            )
        };
        if !supported {
            return Err(ServiceError::UnsupportedPlatform {
                detail:
                    "frd run options are supported only by this platform's host service (a systemd unit on Linux, the per-user LaunchAgent on macOS)"
                        .into(),
            });
        }
        let mut run =
            RunOptions::parse(&self.run_args).map_err(|_| ServiceError::InvalidOptions)?;
        let encoder_selected = run
            .selected_encoder()
            .map_err(|_| ServiceError::InvalidOptions)?
            .is_some();
        // Set by the installer's own flags; a service never runs `--once`.
        // `--encoder` is the explicit host-side alternative to the legacy
        // installer software flag, never permission to emit both selectors.
        if run.port.is_some()
            || run.browser_port.is_some()
            || run.socket.is_some()
            || run.config.is_some()
            || run.approval.is_some()
            || run.sharing.is_some()
            || run.software_explicit
            || run.once
            || (self.software_explicit && encoder_selected)
        {
            return Err(ServiceError::InvalidOptions);
        }
        if self.listener == ServiceListener::Browser {
            run.browser_port = Some(self.service_port);
            self.validate_browser_run(
                &run,
                crate::broker::browser_assets::BrowserAssets::bundled(),
            )?;
        }
        if run.clipboard && run.input_agent.is_none() {
            return Err(ServiceError::HostProfileUnavailable {
                code: "clipboard_requires_input_agent",
                detail: "--clipboard follows the controller's lease; it needs --input-agent",
            });
        }
        if run.files.is_some() && run.input_agent.is_none() {
            return Err(ServiceError::HostProfileUnavailable {
                code: "files_requires_input_agent",
                detail: "--files receives the controller's sends; it needs --input-agent",
            });
        }
        if self.kind == ServiceKind::SystemdSystem && !run.headless {
            return Err(ServiceError::HostProfileUnavailable {
                code: "system_service_requires_headless",
                detail: "a system unit has no user's X display; install a user unit, or pass -- --headless",
            });
        }
        // The same platform refusals `frd run` makes at every start on macOS.
        #[cfg(target_os = "macos")]
        {
            let approval = if self.approval_mode == "local" {
                crate::host_policy::Approval::Local
            } else {
                crate::host_policy::Approval::None
            };
            if let Some((code, detail)) = run.macos_refusal(approval) {
                return Err(ServiceError::HostProfileUnavailable { code, detail });
            }
        }
        for path in [
            &run.worker,
            &run.input_agent,
            &run.files,
            &run.session_monitor,
            &run.observation_indicator,
            &run.audio_server,
            &run.trust_roots,
        ]
        .into_iter()
        .flatten()
        {
            validate_path(path)?;
        }
        Ok(encoder_selected)
    }

    #[cfg(host_stack)]
    fn validate_browser_run(
        &self,
        run: &crate::host_policy::options::RunOptions,
        bundled: bool,
    ) -> Result<(), ServiceError> {
        let approval = if self.approval_mode == "local" {
            crate::host_policy::Approval::Local
        } else {
            // An omitted override remains omitted in the service. Startup
            // resolves saved policy and rechecks the actual consent backend.
            crate::host_policy::Approval::None
        };
        if let Some((code, detail)) = run.browser_refusal(approval, bundled) {
            return Err(ServiceError::HostProfileUnavailable { code, detail });
        }
        Ok(())
    }
}
fn value<'a>(iter: &mut std::slice::Iter<'a, String>) -> Result<&'a str, ServiceError> {
    iter.next()
        .map(String::as_str)
        .filter(|v| !v.is_empty() && !v.starts_with('-'))
        .ok_or(ServiceError::InvalidOptions)
}
fn validate_path(path: &Path) -> Result<(), ServiceError> {
    let text = path.to_str().ok_or(ServiceError::InvalidOptions)?;
    if !path.is_absolute()
        || text.len() > 4096
        || text.chars().any(char::is_control)
        || path.components().any(|c| matches!(c, Component::ParentDir))
    {
        return Err(ServiceError::InvalidOptions);
    }
    Ok(())
}
/// frd has no Service Control Manager registration yet. Writing a definition
/// file would report an install that `sc start frd` could never run, so every
/// Windows service request refuses, dry runs included.
pub(super) fn windows_service_unavailable() -> ServiceError {
    ServiceError::UnsupportedPlatform {
        detail: "frd cannot register a Windows service yet; run `frd run` in your signed-in Windows session instead".into(),
    }
}

const fn system_kind() -> ServiceKind {
    if cfg!(target_os = "macos") {
        ServiceKind::LaunchdDaemon
    } else if cfg!(target_os = "windows") {
        ServiceKind::WindowsService
    } else {
        ServiceKind::SystemdSystem
    }
}

#[cfg(all(test, target_os = "linux"))]
mod encoder_tests;
#[cfg(test)]
mod tests;

#[cfg(all(test, target_os = "linux"))]
mod file_conflict_tests;

#[cfg(all(test, target_os = "linux"))]
mod local_approval_tests;

#[cfg(all(test, target_os = "linux"))]
mod browser_tests;

#[cfg(all(test, target_os = "macos", host_stack))]
mod macos_approval_tests;
