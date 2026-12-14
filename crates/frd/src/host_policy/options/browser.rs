//! Browser startup policy. Native helper resolution and ingress enforcement
//! still run before listening; passing this check supplies neither permission.
use super::{Approval, RunOptions};

#[derive(Clone, Copy)]
pub(super) enum Host {
    Linux,
    MacOs,
    Unsupported,
}
impl Host {
    const fn current() -> Self {
        if cfg!(target_os = "linux") {
            Self::Linux
        } else if cfg!(all(target_os = "macos", host_stack)) {
            Self::MacOs
        } else {
            Self::Unsupported
        }
    }
}

impl RunOptions {
    /// The first browser-profile refusal, before opening files, the desktop,
    /// `LocalAPI`, or a listener. Each requested effect must have an owner.
    #[must_use]
    pub fn browser_refusal(
        &self,
        approval: Approval,
        bundled: bool,
    ) -> Option<(&'static str, &'static str)> {
        self.browser_refusal_for(approval, bundled, Host::current())
    }

    pub(super) fn browser_refusal_for(
        &self,
        _approval: Approval,
        bundled: bool,
        host: Host,
    ) -> Option<(&'static str, &'static str)> {
        self.browser_port?;
        // Linux names its logind session and indicator explicitly. macOS
        // resolves mandatory packaged helpers and the actual graphical login
        // in macos_run before host_indicator starts this same browser service.
        let linux = matches!(host, Host::Linux);
        let refusals = [
            (
                matches!(host, Host::Unsupported),
                "browser_host_unsupported",
                "The installed browser desktop requires a Linux X11 or macOS host.",
            ),
            (
                self.port.is_some(),
                "browser_profile_conflict",
                "--browser-port selects a browser-only listener; omit the native --port.",
            ),
            (
                self.input_agent.is_some()
                    || self.control
                    || self.clipboard
                    || self.microphone
                    || self.files.is_some()
                    || !self.send.is_empty()
                    || self.send_control.is_some()
                    || self.sync_source.is_some()
                    || self.sync_destination.is_some()
                    || self.directory,
                "browser_feature_unsupported",
                "The browser desktop supports viewing and explicitly enabled playback audio; control, clipboard, microphone, files and directory options are unavailable in this profile.",
            ),
            (
                self.headless || (linux && self.logind_session.is_none()),
                "browser_session_monitor_required",
                "Browser hosting requires a monitored graphical login. On Linux supply --logind-session; omit --headless on every host.",
            ),
            (
                linux && self.observation_indicator.is_none(),
                "browser_indicator_required",
                "Supply --observation-indicator /absolute/path/fr-observation-indicator so Stop sharing remains visible.",
            ),
            (
                !bundled,
                "browser_client_unavailable",
                "This frd build has no Rust/WASM browser client; build it with scripts/build-browser-host.cjs or install a browser-enabled host package.",
            ),
        ];
        refusals
            .into_iter()
            .find_map(|(refused, code, detail)| refused.then_some((code, detail)))
    }
}
