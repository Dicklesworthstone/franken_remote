//! Bounded command-line options shared by Windows and portable regression tests.
#![forbid(unsafe_code)]

use std::{net::IpAddr, num::NonZeroU16, path::PathBuf};

/// The desktop app's launch-scoped command. A port is an endpoint choice, not
/// a remembered preference or authority to connect before a machine is chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AppCommand {
    Picker {
        port: NonZeroU16,
        actual_pixels: bool,
    },
    Install {
        quiet: bool,
    },
    Uninstall {
        quiet: bool,
    },
}

impl AppCommand {
    pub(crate) fn parse(mut args: &[String], default_port: u16) -> Option<Self> {
        let mut port = None;
        let mut quiet = false;
        let mut actual_pixels = false;
        let mut installation = None;
        loop {
            match args {
                [] => break,
                [flag, tail @ ..] if flag == "--quiet" && !quiet => {
                    quiet = true;
                    args = tail;
                }
                [flag, tail @ ..] if flag == "--actual-pixels" && !actual_pixels => {
                    actual_pixels = true;
                    args = tail;
                }
                [flag, value, tail @ ..] if flag == "--port" && port.is_none() => {
                    port = Some(parse_port(value)?);
                    args = tail;
                }
                [flag, tail @ ..]
                    if (flag == "--install" || flag == "--uninstall") && installation.is_none() =>
                {
                    installation = Some(flag == "--install");
                    args = tail;
                }
                _ => return None,
            }
        }
        match installation {
            Some(_) if port.is_some() || actual_pixels => None,
            Some(true) => Some(Self::Install { quiet }),
            Some(false) => Some(Self::Uninstall { quiet }),
            None => Some(Self::Picker {
                port: port.or_else(|| NonZeroU16::new(default_port))?,
                actual_pixels,
            }),
        }
    }

    /// Relaunching the installed GUI preserves this invocation's endpoint;
    /// the Start menu shortcut and later launches retain their usual default.
    pub(crate) fn picker_args(port: NonZeroU16, actual_pixels: bool) -> Vec<String> {
        let mut args = vec!["--port".to_owned(), port.to_string()];
        if actual_pixels {
            args.push("--actual-pixels".to_owned());
        }
        args
    }
}

/// One bounded decimal service-port grammar shared by the GUI and the CLI.
fn parse_port(value: &str) -> Option<NonZeroU16> {
    if value.is_empty() || value.len() > 5 || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    NonZeroU16::new(value.parse().ok()?)
}

#[cfg(test)]
#[path = "options/app_tests.rs"]
mod app_tests;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Family {
    #[default]
    Automatic,
    Ipv4,
    Ipv6,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DisplayChoice {
    #[default]
    Primary,
    Only,
    Choose,
    Handle(u128),
}

impl DisplayChoice {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "primary" => Some(Self::Primary),
            "only" => Some(Self::Only),
            "choose" => Some(Self::Choose),
            value if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) => value
                .parse()
                .ok()
                .filter(|handle| *handle != 0)
                .map(Self::Handle),
            _ => None,
        }
    }
}

/// Which local HEVC decode path a viewing command may use.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decoder {
    /// GPU (DXVA) decode when the system decoder accepts this PC's device,
    /// otherwise the decoder's CPU path with GPU presentation.
    #[default]
    Automatic,
    /// Refuse the session unless the GPU decodes.
    Hardware,
    /// CPU decode, GPU presentation (for comparison or a faulty driver).
    Software,
}

impl Decoder {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Automatic),
            "hardware" => Some(Self::Hardware),
            "software" => Some(Self::Software),
            _ => None,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReceiveConflict {
    #[default]
    Reject,
    KeepBoth,
}

/// Explicit local destination consent. Native validation pins the directory
/// before connecting; these options cannot select a path on the host.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ReceiveOptions {
    pub directory: PathBuf,
    pub max_file_bytes: Option<u64>,
    pub max_session_bytes: Option<u64>,
    pub conflict: ReceiveConflict,
}

/// Explicit local playback preferences; receiving audio never grants input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AudioOptions {
    pub volume: u8,
    pub muted: bool,
}
impl Default for AudioOptions {
    fn default() -> Self {
        Self {
            volume: 100,
            muted: false,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent command-line flags"
)]
pub(crate) struct Options {
    pub port: u16,
    /// Optional complete authenticated address-set constraint, not a DNS override.
    pub addresses: Vec<IpAddr>,
    pub family: Family,
    pub control: bool,
    /// With `--control`, share text with a host that also enables clipboard.
    /// Defaults on; `--no-clipboard` disables it for this command.
    pub clipboard: bool,
    /// Receive the host's explicitly enabled playback stream.
    pub audio: Option<AudioOptions>,
    pub seconds: Option<u64>,
    pub display: DisplayChoice,
    /// Explicit regular files; one bounded batch on the original control grant.
    pub send: Vec<PathBuf>,
    /// Receive host-selected files only under this command's original grant.
    pub receive: Option<ReceiveOptions>,
    /// Local decode path (`--decoder auto|hardware|software`).
    pub decoder: Decoder,
    /// `--fullscreen`: a borderless window over the whole monitor, so the
    /// host is asked for exactly this screen's pixel size (no local scaling).
    pub fullscreen: bool,
    /// Request native host pixels, with local Fit/Actual pixels and pan
    /// controls. This launch choice is never inferred from a window resize.
    pub actual_pixels: bool,
    /// While controlling, send Windows shortcuts (Win, Alt+Tab, Ctrl+Esc...)
    /// to the host. Defaults on; `--no-shortcuts` keeps them local.
    pub shortcuts: bool,
}

/// A missing viewing destination requests one local native machine choice.
/// Directory queries retain their explicit destination and never open a UI.
#[cfg(any(windows, test))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ConnectionCommand<'a> {
    pub view: bool,
    pub selection: Option<Destination<'a>>,
    pub options: Options,
}

#[cfg(any(windows, test))]
#[path = "options/destination.rs"]
mod destination;
#[cfg(any(windows, test))]
pub(crate) use destination::Destination;

#[cfg(any(windows, test))]
impl<'a> ConnectionCommand<'a> {
    pub(crate) fn parse(args: &'a [String], default_port: u16) -> Option<Self> {
        let (view, rest) = match args {
            [] => (true, args),
            [command, rest @ ..] if command == "view" => (true, rest),
            [command, rest @ ..] if command == "directory" => (false, rest),
            _ => return None,
        };
        let (selection, rest) = match rest {
            [selection, rest @ ..] if !selection.is_empty() && !selection.starts_with('-') => {
                (Some(Destination::parse(selection)?), rest)
            }
            _ if view => (None, rest),
            _ => return None,
        };
        let link = match &selection {
            Some(Destination::Link(link)) => Some(link),
            _ => None,
        };
        let port = link.map_or(default_port, fr_tailnet::MachineLink::port);
        let mut options = Options::parse_flags(rest, view, port, link.is_some())?;
        if let Some(link) = link {
            options.family = destination::family(link, options.family)?;
        }
        Some(Self {
            view,
            selection,
            options,
        })
    }
}

impl Options {
    #[cfg(test)]
    fn parse(rest: &[String], view: bool, default_port: u16) -> Option<Self> {
        Self::parse_flags(rest, view, default_port, false)
    }

    #[allow(clippy::too_many_lines, reason = "one bounded command parser")]
    fn parse_flags(
        mut rest: &[String],
        view: bool,
        default_port: u16,
        fixed_endpoint: bool,
    ) -> Option<Self> {
        let mut options = Self {
            port: default_port,
            addresses: Vec::new(),
            family: Family::Automatic,
            control: false,
            clipboard: true,
            audio: None,
            seconds: None,
            display: DisplayChoice::Primary,
            send: Vec::new(),
            receive: None,
            decoder: Decoder::Automatic,
            fullscreen: false,
            actual_pixels: false,
            shortcuts: true,
        };
        let mut audio_volume = None;
        let mut audio_muted = false;
        let mut port_set = false;
        let mut decoder_set = false;
        let mut display_set = false;
        let mut receive_directory = None;
        let mut receive_max_file_bytes = None;
        let mut receive_max_session_bytes = None;
        let mut receive_conflict = None;
        loop {
            match rest {
                [] => {
                    if let Some(audio) = &mut options.audio {
                        audio.volume = audio_volume.unwrap_or(100);
                        audio.muted = audio_muted;
                    } else if audio_volume.is_some() || audio_muted {
                        return None;
                    }
                    if let Some(directory) = receive_directory {
                        if receive_max_file_bytes
                            .zip(receive_max_session_bytes)
                            .is_some_and(|(file, session)| session < file)
                        {
                            return None;
                        }
                        options.receive = Some(ReceiveOptions {
                            directory,
                            max_file_bytes: receive_max_file_bytes,
                            max_session_bytes: receive_max_session_bytes,
                            conflict: receive_conflict.unwrap_or_default(),
                        });
                    } else if receive_max_file_bytes.is_some()
                        || receive_max_session_bytes.is_some()
                        || receive_conflict.is_some()
                    {
                        return None;
                    }
                    return ((options.send.is_empty() && options.receive.is_none())
                        || options.control)
                        .then_some(options);
                }
                [flag, tail @ ..] if view && flag == "--audio" && options.audio.is_none() => {
                    options.audio = Some(AudioOptions::default());
                    rest = tail;
                }
                [flag, tail @ ..] if view && flag == "--audio-muted" && !audio_muted => {
                    audio_muted = true;
                    rest = tail;
                }
                [flag, tail @ ..] if view && flag == "--control" && !options.control => {
                    options.control = true;
                    rest = tail;
                }
                [flag, tail @ ..] if view && flag == "--no-clipboard" && options.clipboard => {
                    options.clipboard = false;
                    rest = tail;
                }
                [flag, tail @ ..] if view && flag == "--fullscreen" && !options.fullscreen => {
                    options.fullscreen = true;
                    rest = tail;
                }
                [flag, tail @ ..]
                    if view && flag == "--actual-pixels" && !options.actual_pixels =>
                {
                    options.actual_pixels = true;
                    rest = tail;
                }
                [flag, tail @ ..] if view && flag == "--no-shortcuts" && options.shortcuts => {
                    options.shortcuts = false;
                    rest = tail;
                }
                [flag, tail @ ..]
                    if (flag == "--ipv4" || flag == "--ipv6")
                        && options.family == Family::Automatic =>
                {
                    options.family = if flag == "--ipv4" {
                        Family::Ipv4
                    } else {
                        Family::Ipv6
                    };
                    rest = tail;
                }
                [flag, value, tail @ ..] => {
                    match flag.as_str() {
                        "--audio-volume" if view && audio_volume.is_none() => {
                            audio_volume = Some(value.parse::<u8>().ok().filter(|v| *v <= 100)?);
                        }
                        "--port" if !fixed_endpoint && !port_set => {
                            options.port = parse_port(value)?.get();
                            port_set = true;
                        }
                        "--address" if !fixed_endpoint && options.addresses.len() < 8 => {
                            let address: IpAddr = value.parse().ok()?;
                            if address.is_unspecified()
                                || address.is_loopback()
                                || address.is_multicast()
                                || matches!(address, IpAddr::V6(v) if v.to_ipv4_mapped().is_some())
                                || options.addresses.contains(&address)
                            {
                                return None;
                            }
                            options.addresses.push(address);
                        }
                        "--seconds" if view && options.seconds.is_none() => {
                            options.seconds = Some(value.parse().ok().filter(|s| *s != 0)?);
                        }
                        "--display" if view && !display_set => {
                            options.display = DisplayChoice::parse(value)?;
                            display_set = true;
                        }
                        "--decoder" if view && !decoder_set => {
                            options.decoder = Decoder::parse(value)?;
                            decoder_set = true;
                        }
                        "--send"
                            if view
                                && options.send.len() < crate::file_choice::MAX_SELECTED_FILES
                                && !value.is_empty() =>
                        {
                            let path = PathBuf::from(value);
                            if options.send.contains(&path) {
                                return None;
                            }
                            options.send.push(path);
                        }
                        "--receive" if view && receive_directory.is_none() && !value.is_empty() => {
                            receive_directory = Some(PathBuf::from(value));
                        }
                        "--receive-max-file-bytes" if view && receive_max_file_bytes.is_none() => {
                            receive_max_file_bytes = Some(byte_limit(value)?);
                        }
                        "--receive-max-session-bytes"
                            if view && receive_max_session_bytes.is_none() =>
                        {
                            receive_max_session_bytes = Some(byte_limit(value)?);
                        }
                        "--receive-conflict" if view && receive_conflict.is_none() => {
                            receive_conflict = Some(match value.as_str() {
                                "reject" => ReceiveConflict::Reject,
                                "keep-both" => ReceiveConflict::KeepBoth,
                                _ => return None,
                            });
                        }
                        _ => return None,
                    }
                    rest = tail;
                }
                [_] => return None,
            }
        }
    }
}

fn byte_limit(value: &str) -> Option<u64> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok().filter(|limit| *limit != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str], view: bool) -> Option<Options> {
        Options::parse(
            &args
                .iter()
                .map(|value| (*value).to_owned())
                .collect::<Vec<_>>(),
            view,
            47819,
        )
    }

    #[test]
    fn a_native_machine_choice_preserves_explicit_connection_options() {
        for args in [vec![], vec!["view"]] {
            let args: Vec<String> = args.into_iter().map(str::to_owned).collect();
            let command = ConnectionCommand::parse(&args, 8443).unwrap();
            assert!(command.view);
            assert_eq!(command.selection, None);
            assert!(!command.options.control);
        }
        let args = [
            "view",
            "--control",
            "--no-clipboard",
            "--ipv6",
            "--display",
            "choose",
        ]
        .map(str::to_owned);
        let command = ConnectionCommand::parse(&args, 8443).unwrap();
        assert_eq!(command.selection, None);
        assert!(command.options.control);
        assert!(!command.options.clipboard);
        assert_eq!(command.options.family, Family::Ipv6);
        assert_eq!(command.options.display, DisplayChoice::Choose);
    }

    #[test]
    fn the_decoder_preference_is_explicit_unique_and_viewing_only() {
        assert_eq!(parse(&[], true).unwrap().decoder, Decoder::Automatic);
        for (value, decoder) in [
            ("auto", Decoder::Automatic),
            ("hardware", Decoder::Hardware),
            ("software", Decoder::Software),
        ] {
            assert_eq!(parse(&["--decoder", value], true).unwrap().decoder, decoder);
        }
        for args in [
            vec!["--decoder", "gpu"],
            vec!["--decoder", ""],
            vec!["--decoder"],
            vec!["--decoder", "auto", "--decoder", "software"],
        ] {
            assert_eq!(parse(&args, true), None, "{args:?}");
        }
        assert_eq!(parse(&["--decoder", "software"], false), None);
    }

    #[test]
    fn explicit_destinations_keep_the_existing_view_and_directory_paths() {
        for (verb, view) in [("view", true), ("directory", false)] {
            let args = [verb, "host.tail.ts.net", "--port", "9443", "--ipv4"].map(str::to_owned);
            let command = ConnectionCommand::parse(&args, 8443).unwrap();
            assert_eq!(command.view, view);
            assert_eq!(
                command.selection,
                Some(Destination::Peer("host.tail.ts.net"))
            );
            assert_eq!(command.options.port, 9443);
            assert_eq!(command.options.family, Family::Ipv4);
        }
    }

    #[test]
    fn malformed_commands_do_not_silently_open_the_machine_picker() {
        for args in [
            vec!["directory"],
            vec!["directory", "--ipv6"],
            vec!["view", ""],
            vec!["view", "--unknown"],
            vec!["view", "--port"],
            vec!["view", "one.tail.ts.net", "two.tail.ts.net"],
            vec!["hosts", "--control"],
            vec!["--control"],
            vec!["unknown"],
        ] {
            let args: Vec<String> = args.into_iter().map(str::to_owned).collect();
            assert!(ConnectionCommand::parse(&args, 8443).is_none(), "{args:?}");
        }
    }

    #[test]
    fn discovery_backed_connection_defaults_to_both_authenticated_families() {
        assert_eq!(
            parse(&[], true),
            Some(Options {
                port: 47819,
                addresses: Vec::new(),
                family: Family::Automatic,
                control: false,
                clipboard: true,
                audio: None,
                seconds: None,
                display: DisplayChoice::Primary,
                decoder: Decoder::Automatic,
                send: Vec::new(),
                receive: None,
                fullscreen: false,
                actual_pixels: false,
                shortcuts: true,
            })
        );
        assert_eq!(parse(&[], false), parse(&[], true));
    }

    #[test]
    fn native_pixels_are_explicit_unique_and_survive_machine_selection() {
        assert!(!parse(&[], true).unwrap().actual_pixels);
        for selection in [None, Some("nHOST1")] {
            let mut args = vec!["view".to_owned()];
            args.extend(selection.map(str::to_owned));
            args.extend(["--actual-pixels", "--fullscreen", "--control"].map(str::to_owned));
            let parsed = ConnectionCommand::parse(&args, 8443).unwrap();
            assert_eq!(parsed.selection, selection.map(Destination::Peer));
            assert!(
                parsed.options.actual_pixels && parsed.options.fullscreen && parsed.options.control
            );
        }
        assert!(parse(&["--actual-pixels", "--actual-pixels"], true).is_none());
        assert!(parse(&["--actual-pixels"], false).is_none());
        assert!(parse(&["--actual-pixels=true"], true).is_none());
    }

    #[test]
    fn fullscreen_is_opt_in_and_shortcuts_default_on() {
        let plain = parse(&["--control"], true).unwrap();
        assert!(!plain.fullscreen && plain.shortcuts);
        let chosen = parse(&["--control", "--fullscreen", "--no-shortcuts"], true).unwrap();
        assert!(chosen.fullscreen && !chosen.shortcuts);
        for args in [
            vec!["--fullscreen", "--fullscreen"],
            vec!["--no-shortcuts", "--no-shortcuts"],
        ] {
            assert!(parse(&args, true).is_none(), "{args:?}");
        }
        // Window choices exist only for viewing, not for directory queries.
        assert!(parse(&["--fullscreen"], false).is_none());
        assert!(parse(&["--no-shortcuts"], false).is_none());
    }

    #[test]
    fn clipboard_defaults_on_for_control_and_explicit_off_is_order_independent() {
        assert!(parse(&["--control"], true).unwrap().clipboard);
        for args in [
            ["--control", "--no-clipboard"],
            ["--no-clipboard", "--control"],
        ] {
            let options = parse(&args, true).unwrap();
            assert!(options.control);
            assert!(!options.clipboard);
        }
        assert!(!parse(&["--no-clipboard"], true).unwrap().clipboard);
        assert!(parse(&["--no-clipboard", "--no-clipboard"], true).is_none());
        assert!(parse(&["--no-clipboard"], false).is_none());
    }

    #[test]
    fn a_single_explicit_file_requires_control_in_either_option_order() {
        for args in [
            vec!["--control", "--send", "C:\\Users\\me\\draft.txt"],
            vec!["--send", "C:\\Users\\me\\draft.txt", "--control"],
        ] {
            let options = parse(&args, true).unwrap();
            assert!(options.control);
            assert_eq!(
                options.send,
                vec![PathBuf::from("C:\\Users\\me\\draft.txt")]
            );
        }
        let unicode = "C:\\Users\\me\\Résumé final.txt";
        assert_eq!(
            parse(&["--control", "--send", unicode], true).unwrap().send,
            vec![PathBuf::from(unicode)]
        );
        for args in [
            vec!["--send", "file.txt"],
            vec!["--control", "--send"],
            vec!["--control", "--send", ""],
            vec!["--control", "--send", "a", "--send", "a"],
        ] {
            assert!(parse(&args, true).is_none());
        }
        assert!(parse(&["--send", "file.txt"], false).is_none());
    }

    #[test]
    fn repeated_sends_form_one_bounded_explicit_selection() {
        let paths: Vec<_> = (0..crate::file_choice::MAX_SELECTED_FILES)
            .map(|index| format!("C:\\Users\\me\\item-{index}.txt"))
            .collect();
        let mut args = vec!["--control".to_owned()];
        for path in &paths {
            args.extend(["--send".to_owned(), path.clone()]);
        }
        let options = Options::parse(&args, true, 8443).unwrap();
        assert_eq!(
            options.send,
            paths.iter().map(PathBuf::from).collect::<Vec<_>>()
        );
        assert!(options.control);
        assert!(Options::parse(&args, false, 8443).is_none());
        assert!(Options::parse(&args[1..], true, 8443).is_none());
        args.extend(["--send".to_owned(), "C:\\Users\\me\\ninth.txt".to_owned()]);
        assert!(Options::parse(&args, true, 8443).is_none());
    }

    #[test]
    fn receiving_is_explicit_local_consent_and_composes_with_uploads() {
        let directory = "C:\\Users\\me\\Documents\\Reçus";
        for args in [
            vec!["--control", "--receive", directory],
            vec!["--receive", directory, "--control"],
        ] {
            let options = parse(&args, true).unwrap();
            assert!(options.control);
            assert_eq!(options.send, [] as [PathBuf; 0]);
            assert_eq!(
                options.receive,
                Some(ReceiveOptions {
                    directory: PathBuf::from(directory),
                    max_file_bytes: None,
                    max_session_bytes: None,
                    conflict: ReceiveConflict::Reject,
                })
            );
        }
        let args = [
            "view",
            "--receive-conflict",
            "keep-both",
            "--receive-max-session-bytes",
            "300",
            "--receive",
            directory,
            "--control",
            "--send",
            "C:\\Users\\me\\draft.txt",
            "--receive-max-file-bytes",
            "100",
            "--no-clipboard",
        ]
        .map(str::to_owned);
        let command = ConnectionCommand::parse(&args, 8443).unwrap();
        assert_eq!(command.selection, None);
        assert!(!command.options.clipboard);
        assert_ne!(command.options.send, [] as [PathBuf; 0]);
        assert_eq!(
            command.options.receive,
            Some(ReceiveOptions {
                directory: PathBuf::from(directory),
                max_file_bytes: Some(100),
                max_session_bytes: Some(300),
                conflict: ReceiveConflict::KeepBoth,
            })
        );
    }

    #[test]
    fn receive_settings_cannot_enable_authority_or_silently_change_conflict_policy() {
        for args in [
            vec!["--receive", "C:\\Drop"],
            vec!["--control", "--receive"],
            vec!["--control", "--receive", ""],
            vec!["--control", "--receive", "C:\\One", "--receive", "C:\\Two"],
            vec!["--control", "--receive-max-file-bytes", "1"],
            vec!["--control", "--receive-max-session-bytes", "1"],
            vec!["--control", "--receive-conflict", "keep-both"],
            vec![
                "--control",
                "--receive",
                "C:\\Drop",
                "--receive-conflict",
                "overwrite",
            ],
            vec![
                "--control",
                "--receive",
                "C:\\Drop",
                "--receive-conflict",
                "reject",
                "--receive-conflict",
                "keep-both",
            ],
            vec![
                "--control",
                "--receive",
                "C:\\Drop",
                "--receive-max-file-bytes",
                "2",
                "--receive-max-session-bytes",
                "1",
            ],
        ] {
            assert!(parse(&args, true).is_none(), "{args:?}");
        }
        for flag in [
            "--receive",
            "--receive-max-file-bytes",
            "--receive-max-session-bytes",
            "--receive-conflict",
        ] {
            assert!(parse(&[flag, "1"], false).is_none());
        }
    }

    #[test]
    fn receive_byte_limits_reject_zero_overflow_and_duplicate_budgets() {
        for flag in ["--receive-max-file-bytes", "--receive-max-session-bytes"] {
            for value in ["0", "-1", "+1", "1MiB", " 1", "", "18446744073709551616"] {
                assert!(
                    parse(&["--control", "--receive", "C:\\Drop", flag, value], true).is_none()
                );
            }
            assert!(
                parse(
                    &["--control", "--receive", "C:\\Drop", flag, "1", flag, "2"],
                    true
                )
                .is_none()
            );
            let options = parse(
                &[
                    "--control",
                    "--receive",
                    "C:\\Drop",
                    flag,
                    "18446744073709551615",
                ],
                true,
            )
            .unwrap();
            let receive = options.receive.unwrap();
            let limit = if flag == "--receive-max-file-bytes" {
                receive.max_file_bytes
            } else {
                receive.max_session_bytes
            };
            assert_eq!(limit, Some(u64::MAX));
        }
    }

    #[test]
    fn exact_addresses_and_explicit_family_choices_are_retained() {
        let options = parse(
            &[
                "--control",
                "--port",
                "54321",
                "--address",
                "fd7a:115c:a1e0::2",
                "--address",
                "100.64.0.2",
                "--ipv6",
                "--seconds",
                "30",
            ],
            true,
        )
        .unwrap();
        assert_eq!(options.port, 54321);
        assert_eq!(options.family, Family::Ipv6);
        assert!(options.control);
        assert_eq!(options.seconds, Some(30));
        assert_eq!(
            options.addresses,
            [
                "fd7a:115c:a1e0::2".parse::<IpAddr>().unwrap(),
                "100.64.0.2".parse::<IpAddr>().unwrap(),
            ]
        );
        assert_eq!(parse(&["--ipv4"], false).unwrap().family, Family::Ipv4);
    }

    #[test]
    fn conflicting_duplicate_and_malformed_options_refuse() {
        for args in [
            vec!["--ipv4", "--ipv6"],
            vec!["--ipv4", "--ipv4"],
            vec!["--control", "--control"],
            vec!["--port", "1", "--port", "2"],
            vec!["--seconds", "1", "--seconds", "2"],
            vec!["--address", "100.64.0.2", "--address", "100.64.0.2"],
            vec!["--port", "0"],
            vec!["--port", "65536"],
            vec!["--port", "one"],
            vec!["--seconds", "0"],
            vec!["--seconds", "-1"],
            vec!["--address", "host.fixture.ts.net"],
            vec!["--address", "0.0.0.0"],
            vec!["--address", "127.0.0.1"],
            vec!["--address", "224.0.0.1"],
            vec!["--address", "::"],
            vec!["--address", "::1"],
            vec!["--address", "ff02::1"],
            vec!["--address", "::ffff:100.64.0.2"],
            vec!["--unknown"],
            vec!["--port"],
            vec!["--address"],
            vec!["--seconds"],
        ] {
            assert!(parse(&args, true).is_none(), "{args:?}");
        }
        assert!(parse(&["--control"], false).is_none());
        assert!(parse(&["--seconds", "1"], false).is_none());
    }

    #[test]
    fn address_constraints_have_the_same_eight_address_bound_as_local_metadata() {
        let mut args = Vec::new();
        for last in 1..=8 {
            args.push("--address".to_owned());
            args.push(format!("100.64.0.{last}"));
        }
        assert_eq!(
            Options::parse(&args, false, 47819).unwrap().addresses.len(),
            8
        );
        args.extend(["--address".to_owned(), "100.64.0.9".to_owned()]);
        assert!(Options::parse(&args, false, 47819).is_none());
    }

    #[test]
    fn display_choice_is_explicit_and_does_not_change_control_or_address_policy() {
        for (value, expected) in [
            ("primary", DisplayChoice::Primary),
            ("only", DisplayChoice::Only),
            ("choose", DisplayChoice::Choose),
            ("7", DisplayChoice::Handle(7)),
            (
                "340282366920938463463374607431768211455",
                DisplayChoice::Handle(u128::MAX),
            ),
        ] {
            let options = parse(&["--display", value, "--control", "--ipv6"], true).unwrap();
            assert_eq!(options.display, expected);
            assert!(options.control);
            assert_eq!(options.family, Family::Ipv6);
            assert_eq!(options.addresses, [] as [IpAddr; 0]);
            assert!(parse(&["--display", value], false).is_none());
        }
        for args in [
            vec!["--display"],
            vec!["--display", "0"],
            vec!["--display", "-1"],
            vec!["--display", "+1"],
            vec!["--display", "1.0"],
            vec!["--display", "0x1"],
            vec!["--display", "first"],
            vec!["--display", "340282366920938463463374607431768211456"],
            vec!["--display", "primary", "--display", "only"],
            vec!["--display", "choose", "--display", "choose"],
        ] {
            assert!(parse(&args, true).is_none(), "{args:?}");
        }
    }
}

#[cfg(test)]
mod playback_options_tests {
    use super::*;
    fn parse(args: &[&str], view: bool) -> Option<Options> {
        Options::parse(
            &args.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>(),
            view,
            8443,
        )
    }
    #[test]
    fn playback_is_explicit_and_independent_of_input_control() {
        assert_eq!(parse(&[], true).unwrap().audio, None);
        let view = parse(&["--audio"], true).unwrap();
        assert!(!view.control);
        assert_eq!(view.audio, Some(AudioOptions::default()));
        let control = parse(
            &[
                "--audio-muted",
                "--control",
                "--audio-volume",
                "35",
                "--audio",
            ],
            true,
        )
        .unwrap();
        assert!(control.control);
        assert_eq!(
            control.audio,
            Some(AudioOptions {
                volume: 35,
                muted: true
            })
        );
        assert_eq!(
            parse(&["--audio", "--audio-volume", "0"], true)
                .unwrap()
                .audio
                .unwrap()
                .volume,
            0
        );
    }
    #[test]
    fn no_implicit_playback_from_preferences_or_directory_queries() {
        for args in [
            vec!["--audio-muted"],
            vec!["--audio-volume", "50"],
            vec!["--audio", "--audio"],
            vec!["--audio", "--audio-muted", "--audio-muted"],
            vec!["--audio", "--audio-volume", "101"],
            vec!["--audio", "--audio-volume", "-1"],
            vec!["--audio", "--audio-volume", "1.5"],
            vec!["--audio", "--audio-volume", "20", "--audio-volume", "30"],
        ] {
            assert!(parse(&args, true).is_none(), "{args:?}");
        }
        assert!(parse(&["--audio"], false).is_none());
    }
}
