use super::super::{
    InstallOptions, ServiceError, ServiceKind, ServiceListener, render_launchd_plist,
};
use crate::host_policy::{Approval, Sharing, options::RunOptions};
use std::path::PathBuf;

fn parse(args: &[&str]) -> Result<InstallOptions, ServiceError> {
    InstallOptions::parse_cli(&args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>())
}

fn emitted(options: &InstallOptions) -> RunOptions {
    let plist = render_launchd_plist(options);
    // These fixture arguments contain no XML metacharacters. XML escaping
    // has its own tests; inspect only the original ProgramArguments array.
    let arguments = plist
        .split_once("<key>ProgramArguments</key>")
        .unwrap()
        .1
        .split_once("</array>")
        .unwrap()
        .0
        .lines()
        .filter_map(|line| line.trim().strip_prefix("<string>"))
        .filter_map(|line| line.strip_suffix("</string>"))
        .skip(2)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    RunOptions::parse(&arguments).unwrap()
}

#[test]
fn macos_local_approval_survives_installation_without_losing_stop_sharing() {
    for encoder in ["videotoolbox", "auto"] {
        for controlling in [false, true] {
            let mut args = vec![
                "--user",
                "--dry-run",
                "--approval",
                "local",
                "--sharing",
                "own-user",
                "--",
                "--encoder",
                encoder,
                "--session-monitor",
                "/local/fr-session-monitor",
                "--worker",
                "/local/fr-media-worker",
                "--observation-indicator",
                "/local/fr-observation-indicator",
            ];
            if controlling {
                args.extend(["--input-agent", "/local/fr-input-agent"]);
            }
            let mut options = parse(&args).unwrap();
            options.exec_path = PathBuf::from("/local/frd");
            assert_eq!(options.kind, ServiceKind::LaunchdAgent);
            let run = emitted(&options);
            assert_eq!(run.approval, Some(Approval::Local));
            assert_eq!(run.sharing, Some(Sharing::OwnUser));
            assert_eq!(run.selected_encoder().unwrap().unwrap().as_str(), encoder);
            assert_eq!(
                run.observation_indicator,
                Some(PathBuf::from("/local/fr-observation-indicator"))
            );
            assert_eq!(
                run.session_monitor,
                Some(PathBuf::from("/local/fr-session-monitor"))
            );
            assert_eq!(run.input_agent.is_some(), controlling);
            assert_eq!(run.clipboard, controlling);
            assert!(!run.audio && !run.microphone && run.files.is_none());
            assert!(run.logind_session.is_none() && run.display.is_none() && !run.headless);
            assert_eq!(run.macos_refusal(Approval::Local), None);
            let plist = render_launchd_plist(&options);
            assert!(plist.contains("<string>Aqua</string>"));
            assert!(plist.contains("<key>SuccessfulExit</key>\n        <false/>"));
        }
    }
}

#[test]
fn macos_approval_installer_keeps_original_profile_and_explicit_policy_boundaries() {
    let base = [
        "--user",
        "--dry-run",
        "--approval",
        "local",
        "--",
        "--encoder",
        "auto",
    ];
    for tail in [
        vec!["--headless"],
        vec!["--display", ":0"],
        vec!["--logind-session", "c2"],
        vec!["--approval", "none"],
        vec!["--observation-indicator", "relative-helper"],
    ] {
        let args = base.iter().copied().chain(tail).collect::<Vec<_>>();
        assert!(parse(&args).is_err(), "{args:?}");
    }
    let mut explicit = parse(&base).unwrap();
    assert_eq!(emitted(&explicit).approval, Some(Approval::Local));
    assert!(emitted(&explicit).observation_indicator.is_none());
    // Missing override means the mandatory helper is resolved beside frd at
    // startup. Installation itself provides no native readiness or consent.
    explicit.kind = ServiceKind::LaunchdDaemon;
    assert!(matches!(
        explicit.validate(),
        Err(ServiceError::UnsupportedPlatform { .. })
    ));
    let inherited = parse(&["--user", "--dry-run", "--", "--encoder", "auto"]).unwrap();
    assert!(emitted(&inherited).approval.is_none());
    let none = parse(&[
        "--user",
        "--dry-run",
        "--approval",
        "none",
        "--",
        "--encoder",
        "auto",
    ])
    .unwrap();
    assert_eq!(emitted(&none).approval, Some(Approval::None));
}

#[test]
fn installed_playback_enable_is_preserved_without_inventing_a_pulse_source_or_microphone() {
    let base = [
        "--user",
        "--dry-run",
        "--approval",
        "local",
        "--",
        "--encoder",
        "videotoolbox",
    ];
    for enabled in [false, true] {
        let mut args = base.to_vec();
        if enabled {
            args.push("--audio");
        }
        let run = emitted(&parse(&args).unwrap());
        assert_eq!(run.audio, enabled);
        assert!(run.audio_server.is_none() && run.audio_sink.is_none());
        assert!(!run.microphone && run.input_agent.is_none());
        assert_eq!(run.approval, Some(Approval::Local));
        assert_eq!(run.macos_refusal(Approval::Local), None);
    }
    for tail in [
        ["--audio", "--audio-server", "/run/pulse/native"],
        ["--audio", "--audio-sink", "speakers"],
    ] {
        let args = base.iter().copied().chain(tail).collect::<Vec<_>>();
        assert!(matches!(
            parse(&args),
            Err(ServiceError::HostProfileUnavailable {
                code: "audio_source_unsupported",
                ..
            })
        ));
    }
}

fn browser_options(encoder: &str) -> InstallOptions {
    InstallOptions {
        kind: ServiceKind::LaunchdAgent,
        listener: ServiceListener::Browser,
        service_port: 9444,
        exec_path: PathBuf::from("/local/frd"),
        dry_run: true,
        run_args: vec!["--encoder".into(), encoder.into()],
        ..InstallOptions::default()
    }
}

fn assert_browser_bundle_gate(options: &InstallOptions) {
    let result = options.validate();
    if crate::broker::browser_assets::BrowserAssets::bundled() {
        result.unwrap();
    } else {
        assert!(matches!(
            result,
            Err(ServiceError::HostProfileUnavailable {
                code: "browser_client_unavailable",
                ..
            })
        ));
    }
}

#[test]
fn macos_browser_agent_keeps_consent_playback_and_original_helper_choices() {
    for (encoder, mode, audio, helpers) in [
        ("auto", "", false, false),
        ("videotoolbox", "none", false, false),
        ("auto", "local", false, false),
        ("videotoolbox", "local", true, false),
        ("auto", "local", true, true),
        ("videotoolbox", "none", false, true),
    ] {
        let mut options = browser_options(encoder);
        options.approval_mode = mode.into();
        options.sharing_scope = "own-user".into();
        if audio {
            options.run_args.push("--audio".into());
        }
        if helpers {
            options.run_args.extend(
                [
                    "--worker",
                    "/local/fr-media-worker",
                    "--session-monitor",
                    "/local/fr-session-monitor",
                    "--observation-indicator",
                    "/local/fr-observation-indicator",
                ]
                .map(str::to_owned),
            );
        }
        let run = emitted(&options);
        assert_eq!(run.browser_port, Some(9444));
        assert!(run.port.is_none());
        assert_eq!(run.selected_encoder().unwrap().unwrap().as_str(), encoder);
        assert_eq!(run.sharing, Some(Sharing::OwnUser));
        assert_eq!(
            run.approval,
            match mode {
                "local" => Some(Approval::Local),
                "none" => Some(Approval::None),
                _ => None,
            }
        );
        assert_eq!(run.audio, audio);
        assert!(run.audio_server.is_none() && run.audio_sink.is_none());
        assert!(!run.control && !run.clipboard && !run.microphone);
        assert!(!run.headless && run.display.is_none() && run.logind_session.is_none());
        assert_eq!(run.session_monitor.is_some(), helpers);
        assert_eq!(run.observation_indicator.is_some(), helpers);
        // Explicit test availability exercises the profile only. The actual
        // installer below must inspect its own embedded bundle, even in dry run.
        assert_eq!(options.validate_browser_run(&run, true), Ok(()));
        assert_eq!(run.macos_refusal(Approval::Local), None);
        if mode == "local" {
            options.validate_local_approval().unwrap();
        }
        assert_browser_bundle_gate(&options);
    }
}

#[test]
fn macos_browser_install_cli_requires_its_real_bundle_and_an_explicit_encoder() {
    let parsed = parse(&[
        "--user",
        "--dry-run",
        "--browser-port",
        "9444",
        "--approval",
        "local",
        "--",
        "--encoder",
        "auto",
    ]);
    if crate::broker::browser_assets::BrowserAssets::bundled() {
        let options = parsed.unwrap();
        assert_eq!(options.kind, ServiceKind::LaunchdAgent);
        assert_eq!(options.listener, ServiceListener::Browser);
        assert_eq!(emitted(&options).approval, Some(Approval::Local));
        assert_eq!(emitted(&options).browser_port, Some(9444));
        let report = crate::service_install::install(&options).unwrap();
        assert_eq!(report.kind, ServiceKind::LaunchdAgent);
        assert!(
            report
                .unit_content
                .contains("<string>--browser-port</string>")
        );
        assert!(
            report
                .next_steps
                .iter()
                .any(|step| step.contains("active macOS graphical login"))
        );
        assert!(
            report
                .next_steps
                .iter()
                .all(|step| !step.contains("logind") && !step.contains("journal"))
        );
    } else {
        assert!(matches!(
            parsed,
            Err(ServiceError::HostProfileUnavailable {
                code: "browser_client_unavailable",
                ..
            })
        ));
    }
    let mut missing = browser_options("auto");
    missing.run_args.clear();
    let expected = if crate::broker::browser_assets::BrowserAssets::bundled() {
        "hardware_hevc_unavailable"
    } else {
        "browser_client_unavailable"
    };
    assert!(matches!(
        missing.validate(),
        Err(ServiceError::HostProfileUnavailable { code, .. }) if code == expected
    ));
    let mut contradictory = browser_options("videotoolbox");
    contradictory.software_explicit = true;
    assert_eq!(contradictory.validate(), Err(ServiceError::InvalidOptions));
}

#[test]
fn macos_browser_agents_refuse_other_services_and_smuggled_listener_authority() {
    for kind in [ServiceKind::SystemdUser, ServiceKind::SystemdSystem] {
        let mut options = browser_options("auto");
        options.kind = kind;
        assert!(matches!(
            options.validate(),
            Err(ServiceError::HostProfileUnavailable {
                code: "browser_host_unsupported",
                ..
            })
        ));
    }
    for kind in [ServiceKind::LaunchdDaemon, ServiceKind::WindowsService] {
        let mut options = browser_options("auto");
        options.kind = kind;
        assert!(matches!(
            options.validate(),
            Err(ServiceError::UnsupportedPlatform { .. })
        ));
    }
    for tail in [
        vec!["--port", "8443"],
        vec!["--browser-port", "8445"],
        vec!["--approval", "none"],
        vec!["--sharing", "tailnet"],
        vec!["--once"],
    ] {
        let mut options = browser_options("auto");
        options.run_args.extend(tail.into_iter().map(str::to_owned));
        assert_eq!(options.validate(), Err(ServiceError::InvalidOptions));
    }
    for args in [
        ["--browser-port", "9444", "--port", "8443"],
        ["--port", "8443", "--browser-port", "9444"],
    ] {
        assert_eq!(parse(&args).err(), Some(ServiceError::InvalidOptions));
    }
}

#[test]
fn macos_browser_agents_keep_graphical_lifecycle_and_view_only_refusals() {
    for (tail, expected) in [
        (&["--headless"][..], "browser_session_monitor_required"),
        (
            &["--input-agent", "/local/fr-input-agent"][..],
            "browser_feature_unsupported",
        ),
        (&["--clipboard"][..], "browser_feature_unsupported"),
        (
            &["--microphone", "--input-agent", "/local/fr-input-agent"][..],
            "browser_feature_unsupported",
        ),
    ] {
        let mut options = browser_options("auto");
        options
            .run_args
            .extend(tail.iter().map(|value| (*value).to_owned()));
        assert!(matches!(
            options.validate_browser_run(&emitted(&options), true),
            Err(ServiceError::HostProfileUnavailable { code, .. }) if code == expected
        ));
        assert!(matches!(
            options.validate(),
            Err(ServiceError::HostProfileUnavailable { code, .. }) if code == expected
        ));
    }
    for (tail, expected) in [
        (&["--display", ":0"][..], "no_display"),
        (
            &["--logind-session", "c2"][..],
            "session_monitor_unavailable",
        ),
        (
            &["--audio", "--audio-server", "/run/pulse/native"][..],
            "audio_source_unsupported",
        ),
    ] {
        let mut options = browser_options("auto");
        options
            .run_args
            .extend(tail.iter().map(|value| (*value).to_owned()));
        assert_eq!(
            emitted(&options)
                .macos_refusal(Approval::None)
                .map(|(code, _)| code),
            Some(expected)
        );
        // The bundle may refuse first in a development build; neither result
        // can install a profile whose actual macOS startup is unavailable.
        assert!(options.validate().is_err());
    }
}
