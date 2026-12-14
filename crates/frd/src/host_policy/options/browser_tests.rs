//! Browser CLI boundaries: requested native effects are refused before startup.
use super::browser::Host;
use super::*;
use std::path::PathBuf;

fn selected() -> RunOptions {
    RunOptions {
        browser_port: Some(8444),
        logind_session: Some("3".to_owned()),
        observation_indicator: Some(PathBuf::from("/usr/libexec/fr-observation-indicator")),
        ..RunOptions::default()
    }
}
fn code(options: &RunOptions, approval: Approval, bundled: bool) -> Option<&'static str> {
    options
        .browser_refusal_for(approval, bundled, Host::Linux)
        .map(|(code, _)| code)
}

#[test]
fn macos_browser_uses_the_native_helper_resolution_path() {
    let mut options = RunOptions {
        browser_port: Some(8444),
        ..RunOptions::default()
    };
    for approval in [Approval::None, Approval::Local] {
        assert_eq!(
            options.browser_refusal_for(approval, true, Host::MacOs),
            None
        );
        assert_eq!(
            options
                .browser_refusal_for(approval, false, Host::MacOs)
                .map(|(code, _)| code),
            Some("browser_client_unavailable"),
        );
    }
    assert!(options.session_monitor.is_none());
    assert!(options.observation_indicator.is_none());
    options.audio = true;
    assert_eq!(
        options.browser_refusal_for(Approval::Local, true, Host::MacOs),
        None
    );
    options.headless = true;
    assert_eq!(
        options
            .browser_refusal_for(Approval::Local, true, Host::MacOs)
            .map(|(code, _)| code),
        Some("browser_session_monitor_required"),
    );
}

#[test]
fn macos_browser_keeps_native_effects_and_listener_conflicts_explicit() {
    let mut options = RunOptions {
        browser_port: Some(8444),
        ..RunOptions::default()
    };
    let changes: [fn(&mut RunOptions); 10] = [
        |o| o.input_agent = Some(PathBuf::from("/private/fr-input-agent")),
        |o| o.control = true,
        |o| o.clipboard = true,
        |o| o.microphone = true,
        |o| o.files = Some(PathBuf::from("/private/drop")),
        |o| o.send.push(PathBuf::from("/private/file")),
        |o| o.send_control = Some("live".into()),
        |o| o.sync_source = Some(PathBuf::from("/private/source")),
        |o| o.sync_destination = Some(PathBuf::from("/private/destination")),
        |o| o.directory = true,
    ];
    for change in changes {
        let mut selected = RunOptions {
            browser_port: Some(8444),
            ..RunOptions::default()
        };
        change(&mut selected);
        assert_eq!(
            selected
                .browser_refusal_for(Approval::None, true, Host::MacOs)
                .map(|(code, _)| code),
            Some("browser_feature_unsupported"),
        );
    }
    options.port = Some(8443);
    assert_eq!(
        options
            .browser_refusal_for(Approval::None, true, Host::MacOs)
            .map(|(code, _)| code),
        Some("browser_profile_conflict"),
    );
}

#[test]
fn unimplemented_host_platform_cannot_be_enabled_by_a_bundle_or_audio() {
    let mut options = selected();
    options.audio = true;
    for approval in [Approval::None, Approval::Local] {
        assert_eq!(
            options
                .browser_refusal_for(approval, true, Host::Unsupported)
                .map(|(code, _)| code),
            Some("browser_host_unsupported"),
        );
    }
    options.browser_port = None;
    assert_eq!(
        options.browser_refusal_for(Approval::Local, false, Host::Unsupported),
        None
    );
}

#[test]
fn browser_port_requires_one_nonzero_value() {
    for args in [
        vec!["--browser-port"],
        vec!["--browser-port", "0"],
        vec!["--browser-port", "65536"],
        vec!["--browser-port", "8444", "--browser-port", "8445"],
    ] {
        assert!(
            RunOptions::parse(&args.into_iter().map(str::to_owned).collect::<Vec<_>>()).is_err()
        );
    }
    let options = RunOptions::parse(&[
        "--browser-port".into(),
        "8444".into(),
        "--no-clipboard".into(),
    ])
    .unwrap();
    assert_eq!(options.browser_port, Some(8444));
    assert!(!options.clipboard);
}

#[test]
fn complete_view_only_profile_preserves_approval_and_requires_a_bundle() {
    let options = selected();
    assert_eq!(code(&options, Approval::None, true), None);
    assert_eq!(code(&options, Approval::Local, true), None);
    assert_eq!(
        code(&options, Approval::None, false),
        Some("browser_client_unavailable"),
    );
    assert_eq!(
        options.approval, None,
        "validation never changes saved or explicit policy"
    );
}

#[test]
fn browser_adaptation_preserves_explicit_quality_and_local_approval() {
    for quality in [
        WorkstationProfile::Auto,
        WorkstationProfile::Text,
        WorkstationProfile::Motion,
    ] {
        let mut options = selected();
        options.adaptive_capture = true;
        options.quality = Some(quality);
        assert_eq!(options.quality_profile(), Ok(quality));
        assert_eq!(code(&options, Approval::None, true), None);
        assert_eq!(code(&options, Approval::Local, true), None);
        assert_eq!(
            code(&options, Approval::Local, false),
            Some("browser_client_unavailable")
        );
        options.control = true;
        assert_eq!(
            code(&options, Approval::Local, true),
            Some("browser_feature_unsupported")
        );
    }
    let mut options = selected();
    options.quality = Some(WorkstationProfile::Text);
    assert!(options.quality_profile().is_err());
}

#[test]
fn login_and_visible_stop_are_required_independently() {
    let mut options = selected();
    options.logind_session = None;
    assert_eq!(
        code(&options, Approval::None, true),
        Some("browser_session_monitor_required"),
    );
    options.logind_session = Some("3".into());
    options.observation_indicator = None;
    assert_eq!(
        code(&options, Approval::None, true),
        Some("browser_indicator_required"),
    );
}

#[test]
fn every_unimplemented_effect_is_refused_instead_of_silently_ignored() {
    let changes: [fn(&mut RunOptions); 10] = [
        |o| o.input_agent = Some(PathBuf::from("/usr/libexec/fr-input-agent")),
        |o| o.control = true,
        |o| o.clipboard = true,
        |o| o.microphone = true,
        |o| o.files = Some(PathBuf::from("/private/drop")),
        |o| o.send.push(PathBuf::from("/private/file")),
        |o| o.send_control = Some("live".into()),
        |o| o.sync_source = Some(PathBuf::from("/private/source")),
        |o| o.sync_destination = Some(PathBuf::from("/private/destination")),
        |o| o.directory = true,
    ];
    for change in changes {
        let mut options = selected();
        change(&mut options);
        assert_eq!(
            code(&options, Approval::None, true),
            Some("browser_feature_unsupported"),
        );
    }
}

#[test]
fn native_and_browser_listener_selectors_cannot_be_ambiguous() {
    let mut options = selected();
    options.port = Some(8443);
    assert_eq!(
        code(&options, Approval::None, true),
        Some("browser_profile_conflict"),
    );
}

#[test]
fn native_profile_keeps_its_existing_approval_and_feature_owners() {
    let mut options = selected();
    options.browser_port = None;
    options.control = true;
    options.audio = true;
    assert_eq!(code(&options, Approval::Local, false), None);
}

#[test]
fn browser_playback_requires_explicit_local_enable_and_keeps_approval() {
    let mut options = selected();
    assert!(!options.audio);
    options.audio = true;
    assert_eq!(code(&options, Approval::None, true), None);
    assert_eq!(code(&options, Approval::Local, true), None);
    assert_eq!(
        code(&options, Approval::Local, false),
        Some("browser_client_unavailable")
    );
    options.microphone = true;
    assert_eq!(
        code(&options, Approval::Local, true),
        Some("browser_feature_unsupported")
    );
}
