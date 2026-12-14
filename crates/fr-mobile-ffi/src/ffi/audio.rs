//! Additive host-playback ABI. Preferences are local and never grant a stream,
//! input control, microphone access or a new native output lifetime.
use super::{
    FR_CLOSED, FR_DISPLAY_CHOOSE, FR_DISPLAY_PRIMARY, FR_INVALID, FR_OK, FR_STALE, FR_UNSUPPORTED,
    FrConfig, FrHandle, download, lookup, start_with_audio,
};
use crate::{playback_state, session::DisplayChoice};

pub const FR_AUDIO_NONE: u32 = playback_state::NONE;
pub const FR_AUDIO_NOT_SELECTED: u32 = playback_state::NOT_SELECTED;
pub const FR_AUDIO_STOPPED: u32 = playback_state::STOPPED;
pub const FR_AUDIO_FAILED: u32 = playback_state::FAILED;
pub const FR_AUDIO_EXPIRED: u32 = playback_state::EXPIRED;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent native receipts and local preferences"
)]
pub struct FrAudioStatus {
    pub requested: bool,
    pub enabled: bool,
    pub acknowledged: bool,
    pub active: bool,
    pub cleanup_complete: bool,
    pub muted: bool,
    pub reserved: u16,
    pub volume_percent: u32,
    pub reason: u32,
    /// PCM frames accepted by the native output, never proof of audibility.
    pub submitted: u64,
    pub dropped_packets: u64,
    pub resets: u64,
    pub expired_generations: u64,
    pub failed_generations: u64,
}
impl From<playback_state::Status> for FrAudioStatus {
    fn from(status: playback_state::Status) -> Self {
        Self {
            requested: status.requested,
            enabled: status.enabled,
            acknowledged: status.acknowledged,
            active: status.active,
            cleanup_complete: status.cleanup_complete,
            muted: status.muted,
            reserved: 0,
            volume_percent: status.volume_percent,
            reason: status.reason,
            submitted: status.counts.submitted,
            dropped_packets: status.counts.dropped_packets,
            resets: status.counts.resets,
            expired_generations: status.counts.expired_generations,
            failed_generations: status.counts.failed_generations,
        }
    }
}

/// Explicit host playback in either role, with the existing optional clipboard
/// and file choices. A nonzero destination is spent on EVERY call, including
/// invalid arguments, an unsupported platform or failed session creation.
/// Existing starts and setup-code viewing retain their audio-free behavior.
///
/// # Safety
/// As `fr_session_start_with_display`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fr_session_start_with_playback(
    config: *const FrConfig,
    mode: u32,
    upload: bool,
    destination: u64,
    clipboard: bool,
    audio: bool,
    out: *mut FrHandle,
) -> i32 {
    let receive = if destination == 0 {
        None
    } else {
        match download::take_destination(destination) {
            Ok(owner) => Some(owner),
            Err(error) => return error,
        }
    };
    let display = match mode {
        FR_DISPLAY_PRIMARY => DisplayChoice::Primary,
        FR_DISPLAY_CHOOSE => DisplayChoice::ChooseIfMultiple,
        _ => return FR_INVALID,
    };
    // SAFETY: forwarded configuration/string/output contract.
    unsafe {
        start_with_audio(
            config, display, upload, receive, clipboard, false, audio, out,
        )
    }
}

/// Content-free state of the original session, including retained cleanup.
/// A stale handle or a null output returns false without changing the output.
///
/// # Safety
/// `out` is NULL or writable for one `FrAudioStatus`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fr_session_audio_status(
    handle: FrHandle,
    out: *mut FrAudioStatus,
) -> bool {
    if out.is_null() {
        return false;
    }
    let Some(session) = lookup(handle) else {
        return false;
    };
    let status = session.shared().playback_control().map_or_else(
        playback_state::Status::default,
        playback_state::Control::status,
    );
    // SAFETY: non-null and writable per the caller's contract.
    unsafe { out.write(status.into()) };
    true
}

#[unsafe(no_mangle)]
pub extern "C" fn fr_session_set_audio_volume(handle: FrHandle, percent: u32) -> i32 {
    let Some(session) = lookup(handle) else {
        return FR_STALE;
    };
    if percent > 100 {
        return FR_INVALID;
    }
    let Some(control) = session.shared().playback_control() else {
        return FR_UNSUPPORTED;
    };
    if session.shared().finished() || !control.set_volume(percent) {
        FR_CLOSED
    } else {
        FR_OK
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn fr_session_set_audio_muted(handle: FrHandle, muted: bool) -> i32 {
    let Some(session) = lookup(handle) else {
        return FR_STALE;
    };
    let Some(control) = session.shared().playback_control() else {
        return FR_UNSUPPORTED;
    };
    if session.shared().finished() || !control.set_muted(muted) {
        FR_CLOSED
    } else {
        FR_OK
    }
}

/// Permanently fence this original session's sound, synchronously and without
/// waiting for a protocol/native callback. This never closes desktop viewing
/// or affects another session. It is not a claim of completed native disposal.
#[unsafe(no_mangle)]
pub extern "C" fn fr_session_stop_audio(handle: FrHandle) -> i32 {
    let Some(session) = lookup(handle) else {
        return FR_STALE;
    };
    let Some(control) = session.shared().playback_control() else {
        return FR_UNSUPPORTED;
    };
    control.stop();
    FR_OK
}
