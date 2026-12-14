//! The C ABI as the app calls it: header and Rust agree, bad arguments are
//! refused without touching outputs, and a real session (system resolver,
//! real thread and runtime) ends with a typed, content-free reason.
use super::*;
use crate::events::{Event, kind, state};
use crate::session::end;
use core::mem::{offset_of, size_of};
use std::ffi::CString;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

const HEADER: &str = include_str!("../../include/fr_mobile.h");

#[test]
fn precise_scroll_requires_a_live_handle_and_does_not_imply_line_emulation() {
    assert!(!fr_session_supports_pixel_scroll(0));
    assert!(!fr_session_supports_pixel_scroll(u64::MAX));
    assert_eq!(fr_session_scroll_pixels(0, 0.5, -0.25, 0.0, 0.0), FR_STALE);
    assert_eq!(
        fr_session_scroll_pixels(u64::MAX, 0.5, -0.25, 0.0, 0.0),
        FR_STALE
    );
    assert!(HEADER.contains("bool fr_session_supports_pixel_scroll(FrHandle session);"));
    assert!(HEADER.contains("int32_t fr_session_scroll_pixels(FrHandle session, double dx, double dy, double x, double y);"));
}

#[test]
fn host_link_abi_never_truncates_an_endpoint_or_partially_accepts_it() {
    let url = CString::new("fr://WORK.tailnet.ts.net:9443").unwrap();
    let mut name = [0; 64];
    let mut port = 0_u16;
    // SAFETY: the input is NUL-terminated and the two outputs are disjoint.
    unsafe {
        assert!(!fr_host_link_parse(
            url.as_ptr(),
            name.as_mut_ptr(),
            3,
            &mut port,
        ));
        assert_eq!(name, [0; 64]);
        assert_eq!(port, 0);
        assert!(!fr_host_link_parse(
            url.as_ptr(),
            name.as_mut_ptr(),
            name.len(),
            core::ptr::null_mut(),
        ));
        assert_eq!(name, [0; 64]);
        assert!(fr_host_link_parse(
            url.as_ptr(),
            name.as_mut_ptr(),
            name.len(),
            &mut port,
        ));
        assert_eq!(
            CStr::from_ptr(name.as_ptr()).to_bytes(),
            b"work.tailnet.ts.net"
        );
        assert_eq!(port, 9443);
    }
}

/// `#define NAME value` lines of the header, values parsed as integers.
fn defines() -> Vec<(String, i64)> {
    HEADER
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("#define ")?;
            let mut parts = rest.split_whitespace();
            let name = parts.next()?;
            let value = parts.next()?.trim_matches(|c| c == '(' || c == ')');
            Some((name.to_owned(), value.parse().ok()?))
        })
        .collect()
}

#[test]
fn every_header_constant_matches_the_rust_value() {
    let mut expected: Vec<(String, i64)> = Vec::new();
    for (name, value) in STATUS {
        expected.push((name.to_owned(), value.into()));
    }
    for (name, value) in [
        ("FR_AUDIO_NONE", FR_AUDIO_NONE),
        ("FR_AUDIO_NOT_SELECTED", FR_AUDIO_NOT_SELECTED),
        ("FR_AUDIO_STOPPED", FR_AUDIO_STOPPED),
        ("FR_AUDIO_FAILED", FR_AUDIO_FAILED),
        ("FR_AUDIO_EXPIRED", FR_AUDIO_EXPIRED),
        ("FR_DISPLAY_PRIMARY", FR_DISPLAY_PRIMARY),
        ("FR_DISPLAY_CHOOSE", FR_DISPLAY_CHOOSE),
        ("FR_EVENT_STATE", kind::STATE),
        ("FR_EVENT_PIN", kind::PIN),
        ("FR_EVENT_VIDEO", kind::VIDEO),
        ("FR_EVENT_ENDED", kind::ENDED),
        ("FR_EVENT_OVERFLOW", kind::OVERFLOW),
        ("FR_STATE_CONNECTING", state::CONNECTING),
        ("FR_STATE_AUTHENTICATED", state::AUTHENTICATED),
        ("FR_STATE_AWAITING_APPROVAL", state::AWAITING_APPROVAL),
        ("FR_STATE_VIEWING", state::VIEWING),
        ("FR_STATE_REQUESTING_CONTROL", state::REQUESTING_CONTROL),
        ("FR_STATE_CONTROLLED", state::CONTROLLED),
        ("FR_STATE_RECONNECTING", state::RECONNECTING),
        ("FR_STATE_CLOSING", state::CLOSING),
        ("FR_STATE_CONTROL_ENDED", state::CONTROL_ENDED),
        ("FR_END_OK", end::OK),
        ("FR_END_HOST_CLOSED", end::HOST_CLOSED),
        ("FR_END_NAME_UNRESOLVED", end::NAME_UNRESOLVED),
        ("FR_END_OUTSIDE_TAILNET", end::OUTSIDE_TAILNET),
        ("FR_END_IDENTITY_CHANGED", end::IDENTITY_CHANGED),
        ("FR_END_TLS_REFUSED", end::TLS_REFUSED),
        ("FR_END_UNREACHABLE", end::UNREACHABLE),
        ("FR_END_HOST_REFUSED", end::HOST_REFUSED),
        ("FR_END_SESSION_FAILED", end::SESSION_FAILED),
        ("FR_END_CANCELLED", end::CANCELLED),
        ("FR_END_INTERNAL", end::INTERNAL),
        ("FR_END_CONTROL_STOPPED", end::CONTROL_STOPPED),
        ("FR_END_HOST_BUSY", end::HOST_BUSY),
    ] {
        expected.push((name.to_owned(), value.into()));
    }
    expected.push((
        "FR_MAX_DISPLAYS".into(),
        i64::try_from(FR_MAX_DISPLAYS).unwrap(),
    ));
    expected.push((
        "FR_UPLOAD_STATUS_MAX_BYTES".into(),
        i64::try_from(FR_UPLOAD_STATUS_MAX_BYTES).unwrap(),
    ));
    expected.push((
        "FR_DOWNLOAD_STATUS_MAX_BYTES".into(),
        i64::try_from(FR_DOWNLOAD_STATUS_MAX_BYTES).unwrap(),
    ));
    let mut found = defines();
    found.sort();
    expected.sort();
    assert_eq!(found, expected);
    // Planted negative: the parser sees a changed value.
    let changed = HEADER.replace("#define FR_END_INTERNAL 10", "#define FR_END_INTERNAL 11");
    assert!(changed != HEADER && changed.contains("FR_END_INTERNAL 11"));
}

#[test]
fn receive_bridge_refuses_stale_handles_and_invalid_destinations_without_writes() {
    let relative = CString::new("relative").unwrap();
    let mut token = 91;
    let mut output = [7_i8; 8];
    // SAFETY: all pointers name the live local values or are explicitly NULL.
    unsafe {
        assert_eq!(
            fr_download_destination_prepare(core::ptr::null(), 8, 8, &raw mut token),
            FR_INVALID
        );
        assert_eq!(
            fr_download_destination_prepare(relative.as_ptr(), 8, 8, &raw mut token),
            FR_INVALID
        );
        assert_eq!(
            fr_download_destination_prepare(relative.as_ptr(), 8, 4, &raw mut token),
            FR_INVALID
        );
        assert_eq!(
            fr_download_destination_prepare(relative.as_ptr(), 8, 8, core::ptr::null_mut()),
            FR_INVALID
        );
        assert_eq!(token, 91);
        assert_eq!(
            fr_session_copy_download_status(0, output.as_mut_ptr(), output.len()),
            0
        );
        assert_eq!(output[0], 0);
        assert_eq!(&output[1..], &[7; 7]);
    }
    assert_eq!(fr_download_destination_discard(0), FR_STALE);
    assert_eq!(fr_session_cancel_download(0), FR_STALE);
    assert!(!fr_session_download_cleanup_complete(0));
}

#[test]
fn a_receive_destination_is_spent_even_when_start_refuses_the_role_or_mode() {
    use std::os::unix::fs::PermissionsExt;
    let _serial = REGISTRY_TESTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
        "fr-ffi-receive-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir(&root).unwrap();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = CString::new(root.to_str().unwrap()).unwrap();
    let host = CString::new("mac.tailtest.ts.net").unwrap();
    let view_only = config(&host, 18443, None);
    for (clipboard, mode) in [
        (false, FR_DISPLAY_CHOOSE),
        (false, u32::MAX),
        (true, FR_DISPLAY_CHOOSE),
        (true, u32::MAX),
    ] {
        let start = if clipboard {
            fr_session_start_with_clipboard
        } else {
            fr_session_start_with_files
        };
        let refused = if clipboard && !cfg!(target_os = "ios") {
            FR_UNSUPPORTED
        } else {
            FR_INVALID
        };
        let mut token = 0;
        let mut handle = 91;
        // SAFETY: all strings and output pointers remain valid for each call.
        unsafe {
            assert_eq!(
                fr_download_destination_prepare(path.as_ptr(), 8, 16, &raw mut token),
                FR_OK
            );
            assert_ne!(token, 0);
            assert_eq!(
                start(&raw const view_only, mode, false, token, &raw mut handle),
                refused
            );
            assert_eq!(handle, 91);
            assert_eq!(
                start(&raw const view_only, mode, false, token, &raw mut handle),
                FR_STALE
            );
        }
        assert_eq!(fr_download_destination_discard(token), FR_STALE);
    }
    let mut token = 0;
    let mut handle = 91;
    // SAFETY: the original local path and outputs remain valid. Invalid mode
    // prevents session construction, but cannot leave receive consent reusable.
    unsafe {
        assert_eq!(
            fr_download_destination_prepare(path.as_ptr(), 8, 16, &raw mut token),
            FR_OK
        );
        assert_eq!(
            fr_session_start_with_playback(
                &raw const view_only,
                u32::MAX,
                false,
                token,
                false,
                true,
                &raw mut handle,
            ),
            FR_INVALID
        );
        assert_eq!(handle, 91);
        assert_eq!(
            fr_session_start_with_playback(
                &raw const view_only,
                FR_DISPLAY_CHOOSE,
                false,
                token,
                false,
                true,
                &raw mut handle,
            ),
            FR_STALE
        );
    }
    assert_eq!(fr_download_destination_discard(token), FR_STALE);
}

#[test]
fn audio_bridge_keeps_stale_handles_and_invalid_starts_from_changing_outputs() {
    let mut status = FrAudioStatus {
        submitted: 91,
        volume_percent: 37,
        ..FrAudioStatus::default()
    };
    let original = status;
    let mut handle = 92;
    // SAFETY: every output is a live local or NULL; no valid session is named.
    unsafe {
        assert!(!fr_session_audio_status(0, &raw mut status));
        assert!(!fr_session_audio_status(u64::MAX, core::ptr::null_mut()));
        assert_eq!(
            fr_session_start_with_playback(
                core::ptr::null(),
                FR_DISPLAY_CHOOSE,
                false,
                0,
                false,
                true,
                &raw mut handle,
            ),
            FR_INVALID
        );
    }
    assert_eq!(status, original);
    assert_eq!(handle, 92);
    assert_eq!(fr_session_set_audio_volume(0, 50), FR_STALE);
    assert_eq!(fr_session_set_audio_muted(0, true), FR_STALE);
    assert_eq!(fr_session_stop_audio(0), FR_STALE);
}

#[test]
fn clipboard_bridge_refuses_stale_handles_without_mutating_the_output() {
    let mut status = FrClipboardStatus {
        received_submitted: 7,
        received_unknown: 2,
        ..FrClipboardStatus::default()
    };
    let original = status;
    // SAFETY: the output is writable or explicitly NULL; no valid owner exists.
    unsafe {
        assert!(!fr_session_clipboard_status(0, &raw mut status));
        assert!(!fr_session_clipboard_status(
            u64::MAX,
            core::ptr::null_mut()
        ));
    }
    assert_eq!(status, original);
    assert_eq!(fr_session_clipboard_presence(0, true), FR_STALE);
    assert_eq!(fr_session_clipboard_presence(u64::MAX, false), FR_STALE);
    assert_eq!(fr_session_stop_clipboard(0), FR_STALE);
    assert_eq!(fr_session_stop_clipboard(u64::MAX), FR_STALE);
}

#[test]
fn struct_layouts_match_the_headers_static_assertions() {
    assert_eq!(size_of::<FrAudioStatus>(), 56);
    assert_eq!(offset_of!(FrAudioStatus, cleanup_complete), 4);
    assert_eq!(offset_of!(FrAudioStatus, volume_percent), 8);
    assert_eq!(offset_of!(FrAudioStatus, reason), 12);
    assert_eq!(offset_of!(FrAudioStatus, submitted), 16);
    // The same numbers src/abi_check.c asserts against the header at build.
    assert_eq!(size_of::<FrHandle>(), 8);
    assert_eq!(size_of::<FrClipboardStatus>(), 40);
    assert_eq!(offset_of!(FrClipboardStatus, received_submitted), 16);
    assert_eq!(size_of::<Event>(), 32);
    assert_eq!(offset_of!(Event, picture_height), 24);
    assert_eq!(size_of::<FrFrameInfo>(), 32);
    assert_eq!(offset_of!(FrFrameInfo, full_range), 24);
    assert_eq!(size_of::<FrStats>(), 56);
    assert_eq!(offset_of!(FrStats, hardware), 40);
    assert_eq!(offset_of!(FrStats, end), 48);
    assert_eq!(size_of::<FrCursor>(), 32);
    assert_eq!(offset_of!(FrCursor, visible), 24);
    assert_eq!(size_of::<FrConfig>(), 32);
    assert_eq!(offset_of!(FrConfig, port), 8);
    assert_eq!(offset_of!(FrConfig, control), 10);
    assert_eq!(offset_of!(FrConfig, direct), 11);
    assert_eq!(offset_of!(FrConfig, pin), 16);
    assert_eq!(offset_of!(FrConfig, picture_width), 24);
    assert_eq!(offset_of!(FrConfig, picture_height), 28);
    assert_eq!(size_of::<FrDisplayRequest>(), 16);
    assert_eq!(offset_of!(FrDisplayRequest, count), 8);
    assert_eq!(size_of::<FrDisplayInfo>(), 40);
    assert_eq!(offset_of!(FrDisplayInfo, x), 16);
    assert_eq!(offset_of!(FrDisplayInfo, scale_numerator), 24);
    assert_eq!(offset_of!(FrDisplayInfo, rotation), 32);
}

#[test]
fn display_bridge_rejects_bad_handles_and_modes_without_changing_outputs() {
    let mut request = FrDisplayRequest {
        token: 91,
        count: 3,
        reserved: 7,
    };
    let original = request;
    let mut info = FrDisplayInfo {
        x: -1920,
        rotation: 2,
        ..FrDisplayInfo::default()
    };
    let original_info = info;
    let host = CString::new("mac.tailtest.ts.net").unwrap();
    let config = config(&host, 18443, None);
    let mut handle = 91;
    // SAFETY: outputs are valid or NULL; the config and its string are valid.
    unsafe {
        assert!(!fr_session_display_request(0, &raw mut request));
        assert!(!fr_session_display_request(0, core::ptr::null_mut()));
        assert!(!fr_session_display_info(0, 91, 0, &raw mut info));
        assert!(!fr_session_display_info(
            0,
            91,
            u32::MAX,
            core::ptr::null_mut()
        ));
        assert_eq!(
            fr_session_start_with_display(&raw const config, u32::MAX, &raw mut handle),
            FR_INVALID
        );
        assert_eq!(
            fr_session_start_with_display(core::ptr::null(), FR_DISPLAY_CHOOSE, &raw mut handle),
            FR_INVALID
        );
        assert_eq!(
            fr_session_start_with_display(
                &raw const config,
                FR_DISPLAY_CHOOSE,
                core::ptr::null_mut()
            ),
            FR_INVALID
        );
    }
    assert_eq!(request, original);
    assert_eq!(info, original_info);
    assert_eq!(handle, 91);
    assert_eq!(fr_session_select_display(0, 91, 0), FR_STALE);
    assert_eq!(fr_session_cancel_display(0, 91), FR_STALE);
    assert_eq!(fr_session_reopen_status(0), FR_STALE);
}

#[test]
fn upload_bridge_refuses_stale_choices_and_invalid_start_without_changing_outputs() {
    let host = CString::new("mac.tailtest.ts.net").unwrap();
    let mut config = config(&host, 18443, None);
    config.control = false;
    let mut handle = 91;
    let mut token = 92;
    let mut buffer = [0x55 as c_char; 4];
    // SAFETY: inputs and outputs are live or explicitly NULL. No valid session
    // or file path is supplied, so none of these calls starts a source.
    unsafe {
        assert_eq!(
            fr_session_start_with_upload(&raw const config, FR_DISPLAY_CHOOSE, &raw mut handle),
            FR_INVALID,
        );
        assert_eq!(
            fr_session_start_with_upload(&raw const config, u32::MAX, &raw mut handle),
            FR_INVALID,
        );
        assert_eq!(
            fr_session_start_with_upload(core::ptr::null(), FR_DISPLAY_CHOOSE, &raw mut handle),
            FR_INVALID,
        );
        assert_eq!(
            fr_session_begin_upload_selection(0, &raw mut token),
            FR_STALE
        );
        assert_eq!(
            fr_session_begin_upload_selection(0, core::ptr::null_mut()),
            FR_INVALID
        );
        assert_eq!(
            fr_session_prepare_upload(0, 92, core::ptr::null()),
            FR_STALE
        );
        assert_eq!(
            fr_session_copy_upload_status(0, buffer.as_mut_ptr(), buffer.len()),
            0
        );
        assert_eq!(
            fr_session_copy_upload_status(0, core::ptr::null_mut(), 0),
            0
        );
    }
    assert_eq!((handle, token), (91, 92));
    assert_eq!(buffer[0], 0);
    assert_eq!(buffer[1], 0x55 as c_char);
    assert_eq!(fr_session_discard_upload_selection(0, 92), FR_STALE);
    assert_eq!(fr_session_send_upload(0, 92), FR_STALE);
    assert_eq!(fr_session_cancel_upload(0, 1), FR_STALE);
    assert_eq!(fr_session_pause_upload(0, 1, true), FR_STALE);
    assert_eq!(fr_session_cancel_upload(0, 0), FR_INVALID);
    assert_eq!(fr_session_pause_upload(0, 10, false), FR_INVALID);
    assert!(!fr_session_upload_sources_released(0));
}

#[test]
fn frame_display_refuses_unknown_owners_and_null_outputs_without_writing() {
    let mut width = 91;
    let mut height = 37;
    // SAFETY: outputs are writable or NULL; all handles are deliberately invalid.
    unsafe {
        for handle in [0, 1, u64::MAX] {
            assert!(!fr_session_frame_display(
                handle,
                1,
                &raw mut width,
                &raw mut height
            ));
        }
        assert!(!fr_session_frame_display(
            0,
            1,
            core::ptr::null_mut(),
            &raw mut height
        ));
        assert!(!fr_session_frame_display(
            0,
            1,
            &raw mut width,
            core::ptr::null_mut()
        ));
    }
    assert_eq!((width, height), (91, 37));
}

#[test]
fn frame_cursor_refuses_unknown_owners_and_null_outputs_without_writing() {
    let _: unsafe extern "C" fn(FrHandle, u64, u64, *mut FrCursor) -> bool =
        fr_session_frame_cursor;
    let sentinel = FrCursor {
        generation: 91,
        x: -3,
        y: 37,
        width: 11,
        height: 13,
        hotspot_x: 2,
        hotspot_y: 7,
        visible: 1,
        reserved: 19,
    };
    let mut out = sentinel;
    // SAFETY: output is writable or NULL; all handles are deliberately invalid.
    unsafe {
        for handle in [0, 1, u64::MAX] {
            for (frame, sequence) in [(0, 0), (1, 1), (u64::MAX, u64::MAX)] {
                assert!(!fr_session_frame_cursor(
                    handle,
                    frame,
                    sequence,
                    &raw mut out
                ));
                assert_eq!(out, sentinel);
            }
            assert!(!fr_session_frame_cursor(
                handle,
                1,
                1,
                core::ptr::null_mut()
            ));
        }
    }
    assert_eq!(out, sentinel);
}

#[test]
fn captured_typing_rejects_stale_handles_without_writing_or_allocating_a_token() {
    let mut token = 91;
    // SAFETY: the first output is valid; the null output is explicitly refused.
    unsafe {
        assert_eq!(fr_session_begin_typing(0, &raw mut token), FR_STALE);
        assert_eq!(
            fr_session_begin_typing(0, core::ptr::null_mut()),
            FR_INVALID
        );
    }
    assert_eq!(token, 91);
    assert_eq!(fr_session_type_captured(0, token, 0, 4, 0), FR_STALE);
    assert!(!fr_session_supports_text(0));
    fr_session_end_typing(0, token);
    fr_session_end_typing(0, token);
}

#[test]
fn host_names_are_checked_without_resolving() {
    let good = CString::new("mac-studio.tail1f21e.ts.net").unwrap();
    // DNS names are case-insensitive: typed capitals are accepted (and the
    // session uses the lowercase form).
    let capitals = CString::new("Mac-Studio.tail1f21e.TS.NET").unwrap();
    // SAFETY: NUL-terminated strings and NULL, per the contract.
    unsafe {
        assert!(fr_host_name_valid(good.as_ptr()));
        assert!(fr_host_name_valid(capitals.as_ptr()));
        assert!(!fr_host_name_valid(core::ptr::null()));
        for bad in [
            "100.89.198.71",
            "mac-studio",
            "mac-studio.example.com",
            "mac_studio.tail1f21e.ts.net",
            "-mac.tail1f21e.ts.net",
            "mac.studio.tail1f21e.ts.net",
            "mäc.tail1f21e.ts.net",
            "mac-studio.tail1f21e.ts.net.",
            "*.tail1f21e.ts.net",
        ] {
            let bad = CString::new(bad).unwrap();
            assert!(!fr_host_name_valid(bad.as_ptr()), "{bad:?}");
        }
    }
}

fn config(host: &CString, port: u16, pin: Option<&CString>) -> FrConfig {
    FrConfig {
        host: host.as_ptr(),
        port,
        control: false,
        direct: false,
        pin: pin.map_or(core::ptr::null(), |p| p.as_ptr()),
        picture_width: 0,
        picture_height: 0,
    }
}

/// Tests that start sessions share the process-wide registry.
static REGISTRY_TESTS: Mutex<()> = Mutex::new(());

fn start(host: &CString) -> (i32, FrHandle) {
    let start = config(host, 18443, None);
    let mut out: FrHandle = 0;
    // SAFETY: valid pointers per the contract.
    let status = unsafe { fr_session_start(&raw const start, &raw mut out) };
    (status, out)
}

#[test]
fn a_bad_start_is_refused_and_writes_no_handle() {
    let host = CString::new("mac.tailtest.ts.net").unwrap();
    let other_pin = CString::new("fr-pin-v1 other.tailtest.ts.net 100.64.0.9").unwrap();
    let malformed = CString::new("fr-pin-v1 mac.tailtest.ts.net 192.168.1.4").unwrap();
    let bad_host = CString::new("mac.example.com").unwrap();
    let mut out: FrHandle = 0;
    // SAFETY: valid or NULL pointers per the contract.
    unsafe {
        assert_eq!(
            fr_session_start(core::ptr::null(), &raw mut out),
            FR_INVALID
        );
        let good = config(&host, 18443, None);
        assert_eq!(
            fr_session_start(&raw const good, core::ptr::null_mut()),
            FR_INVALID
        );
        for refused in [
            config(&bad_host, 18443, None),
            config(&host, 0, None),
            config(&host, 18443, Some(&other_pin)),
            config(&host, 18443, Some(&malformed)),
            // A direct dial needs the pin it dials.
            FrConfig {
                direct: true,
                ..config(&host, 18443, None)
            },
            // A picture box is both axes or neither, each at least 64.
            FrConfig {
                picture_width: 2868,
                ..config(&host, 18443, None)
            },
            FrConfig {
                picture_width: 2868,
                picture_height: 63,
                ..config(&host, 18443, None)
            },
        ] {
            assert_eq!(
                fr_session_start(&raw const refused, &raw mut out),
                FR_INVALID
            );
            assert_eq!(out, 0);
        }
    }
}

/// Collects `fr_directory_fetch` results.
struct Results(Mutex<Vec<String>>);
unsafe extern "C" fn collect(context: *mut c_void, json: *const c_char) {
    // SAFETY: the tests pass a `Results` that outlives the fetch, and the
    // fetch passes a NUL-terminated string valid during this call.
    let (results, text) = unsafe { (&*context.cast::<Results>(), CStr::from_ptr(json)) };
    results
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(text.to_str().unwrap().to_owned());
}
/// Wait (bounded) for exactly one result, then make sure no second arrives.
fn one_result(results: &Results, within: Duration) -> serde_json::Value {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        if !results.0.lock().unwrap().is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(50));
    let seen = results.0.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "{seen:?}");
    serde_json::from_str(&seen[0]).unwrap()
}

#[test]
fn a_bad_directory_fetch_is_refused_and_never_calls_back() {
    let host = CString::new("mac.tailtest.ts.net").unwrap();
    let other_pin = CString::new("fr-pin-v1 other.tailtest.ts.net 100.64.0.9").unwrap();
    let bad_host = CString::new("mac.example.com").unwrap();
    let results = Results(Mutex::new(Vec::new()));
    let context = (&raw const results).cast_mut().cast::<c_void>();
    // SAFETY: valid or NULL pointers per the contract; `results` outlives
    // every call (none may call back).
    unsafe {
        assert_eq!(
            fr_directory_fetch(core::ptr::null(), context, Some(collect)),
            FR_INVALID
        );
        let good = config(&host, 18443, None);
        assert_eq!(
            fr_directory_fetch(&raw const good, context, None),
            FR_INVALID
        );
        for refused in [
            config(&bad_host, 18443, None),
            config(&host, 0, None),
            config(&host, 18443, Some(&other_pin)),
            FrConfig {
                direct: true,
                ..config(&host, 18443, None)
            },
        ] {
            assert_eq!(
                fr_directory_fetch(&raw const refused, context, Some(collect)),
                FR_INVALID
            );
        }
    }
    std::thread::sleep(Duration::from_millis(50));
    assert!(results.0.lock().unwrap().is_empty());
}

#[test]
fn a_directory_fetch_from_an_unresolvable_name_reports_that_once() {
    let host = CString::new("fr-ios-directory.tail00000.ts.net").unwrap();
    let results = Results(Mutex::new(Vec::new()));
    let fetch = config(&host, 18443, None);
    // SAFETY: valid pointers; `results` outlives the bounded wait below.
    let status = unsafe {
        fr_directory_fetch(
            &raw const fetch,
            (&raw const results).cast_mut().cast(),
            Some(collect),
        )
    };
    assert_eq!(status, FR_OK);
    let value = one_result(&results, Duration::from_secs(20));
    assert_eq!(value["status"], "failed");
    assert_eq!(value["via"], "fr-ios-directory.tail00000.ts.net");
    assert_eq!(value["end"], end::NAME_UNRESOLVED);
    assert!(value.get("machines").is_none(), "nothing invented");
}

#[test]
fn a_direct_directory_fetch_dials_the_pin_and_never_the_resolver() {
    // The same unresolvable name, pinned to a tailnet address where nothing
    // answers: a direct fetch must try that address (unreachable), never
    // resolve the name (which would end NAME_UNRESOLVED as above).
    let host = CString::new("fr-ios-direct.tail00000.ts.net").unwrap();
    let pin = CString::new("fr-pin-v1 fr-ios-direct.tail00000.ts.net 100.64.0.1").unwrap();
    let results = Results(Mutex::new(Vec::new()));
    let fetch = FrConfig {
        direct: true,
        ..config(&host, 9, Some(&pin))
    };
    // SAFETY: valid pointers; `results` outlives the bounded wait below.
    let status = unsafe {
        fr_directory_fetch(
            &raw const fetch,
            (&raw const results).cast_mut().cast(),
            Some(collect),
        )
    };
    assert_eq!(status, FR_OK);
    let value = one_result(&results, Duration::from_secs(40));
    assert_eq!(value["status"], "failed", "{value}");
    assert_ne!(value["end"], end::NAME_UNRESOLVED, "{value}");
    assert_eq!(value["end"], end::UNREACHABLE, "{value}");
}

#[test]
fn invented_freed_and_double_freed_handles_are_stale() {
    let _serial = REGISTRY_TESTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    for invented in [0, 1, u64::MAX, 7 << 32 | 3] {
        assert_eq!(fr_session_pointer(invented, 1.0, 1.0), FR_STALE);
        assert_eq!(fr_session_close(invented), FR_STALE);
        assert_eq!(fr_session_free(invented), FR_STALE);
        // SAFETY: NULL output pointers are allowed.
        unsafe {
            assert!(fr_session_copy_frame(invented, 0, core::ptr::null_mut()).is_null());
            assert!(!fr_session_stats(invented, core::ptr::null_mut()));
        }
    }
    let host = CString::new("fr-ios-stale.tail00000.ts.net").unwrap();
    let (status, handle) = start(&host);
    assert_eq!(status, FR_OK);
    assert_ne!(handle, 0);
    // Positive control: the live handle answers.
    assert_eq!(fr_session_pointer(handle, 1.0, 1.0), FR_NOT_CONTROLLED);
    assert_eq!(fr_session_free(handle), FR_OK);
    assert_eq!(fr_session_pointer(handle, 1.0, 1.0), FR_STALE);
    assert_eq!(fr_session_free(handle), FR_STALE, "double free");
    // The slot is reused under a new generation; the old handle stays dead.
    let (status, again) = start(&host);
    assert_eq!(status, FR_OK);
    assert_ne!(again, handle);
    assert_eq!(again & 0xffff_ffff, handle & 0xffff_ffff, "same slot");
    assert_eq!(fr_session_close(handle), FR_STALE);
    assert_eq!(fr_session_close(again), FR_OK);
    assert_eq!(fr_session_free(again), FR_OK);
}

#[test]
fn at_most_max_sessions_are_alive_at_once() {
    let _serial = REGISTRY_TESTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    // A failed native start never occupies a slot or exposes a handle.
    assert!(super::register(|| Err(std::io::Error::other("thread unavailable"))).is_none());
    let host = CString::new("fr-ios-bound.tail00000.ts.net").unwrap();
    let handles: Vec<FrHandle> = (0..MAX_SESSIONS)
        .map(|_| {
            let (status, handle) = start(&host);
            assert_eq!(status, FR_OK);
            handle
        })
        .collect();
    assert_eq!(start(&host), (FR_BUSY, 0));
    // Admission must precede native start. Otherwise a lost last-slot race
    // could leave a receive worker alive with no handle the shell can retain.
    assert!(super::register(|| panic!("full registry started a native owner")).is_none());
    assert_eq!(fr_session_free(handles[0]), FR_OK);
    let (status, replacement) = start(&host);
    assert_eq!(status, FR_OK);
    for handle in handles.iter().skip(1).chain([&replacement]) {
        assert_eq!(fr_session_free(*handle), FR_OK);
    }
}

/// Poll until the session reports its end, bounded.
fn wait_for_end(session: FrHandle, within: Duration) -> Vec<Event> {
    let deadline = Instant::now() + within;
    let mut events = Vec::new();
    while Instant::now() < deadline {
        let mut event = Event::default();
        // SAFETY: a writable event.
        while unsafe { fr_session_poll_event(session, &raw mut event) } {
            events.push(event);
            if event.kind == kind::ENDED {
                return events;
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    events
}

#[test]
fn a_name_that_does_not_resolve_ends_the_session_with_that_reason() {
    let _serial = REGISTRY_TESTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    // A syntactically valid name in a tailnet that does not exist: the
    // system resolver (MagicDNS or public DNS for ts.net) has no address.
    let host = CString::new("fr-ios-unresolvable.tail00000.ts.net").unwrap();
    let (status, out) = start(&host);
    assert_eq!(status, FR_OK);
    let events = wait_for_end(out, Duration::from_secs(20));
    let ended = events.last().copied().unwrap_or_default();
    assert_eq!(
        (ended.kind, ended.value),
        (kind::ENDED, end::NAME_UNRESOLVED),
        "{events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| e.kind == kind::STATE && e.value == state::CONNECTING),
        "{events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| e.kind == kind::PIN || e.kind == kind::VIDEO)
    );
    let mut detail = [0 as c_char; 128];
    let mut short = [0x55 as c_char; 8];
    let mut report = FrStats::default();
    // SAFETY: writable buffers of the stated sizes.
    unsafe {
        let len = fr_session_copy_detail(out, detail.as_mut_ptr(), detail.len());
        let text = CStr::from_ptr(detail.as_ptr()).to_str().unwrap();
        assert_eq!(text.len(), len);
        assert!(text.contains("NameUnresolved"), "{text}");
        // A short buffer gets a truncated, terminated copy and the full length.
        assert_eq!(
            fr_session_copy_detail(out, short.as_mut_ptr(), short.len()),
            len
        );
        assert_eq!(CStr::from_ptr(short.as_ptr()).to_bytes().len(), 7);
        assert_eq!(
            fr_session_copy_pin(out, detail.as_mut_ptr(), detail.len()),
            0
        );
        assert!(fr_session_copy_frame(out, 0, core::ptr::null_mut()).is_null());
        assert!(fr_session_stats(out, &raw mut report));
    }
    assert_eq!(fr_session_pointer(out, 1.0, 1.0), FR_NOT_CONTROLLED);
    assert_eq!(fr_session_request_control(out), FR_CLOSED);
    assert_eq!(fr_session_free(out), FR_OK);
    assert_eq!(report.end, end::NAME_UNRESOLVED);
    assert_eq!((report.presented, report.controlled), (0, 0));
}
