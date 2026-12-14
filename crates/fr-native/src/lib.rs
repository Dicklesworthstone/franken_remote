//! Native media adapters. `FFmpeg` and X11 stay behind this named FFI boundary.
#![deny(unsafe_op_in_unsafe_fn)]

// Shared native-output tests reuse the same private Pulse fixture as integration tests.
#[cfg(all(test, target_os = "linux", feature = "linux-audio"))]
extern crate self as fr_native;

#[cfg(any(feature = "cli", feature = "native-audio-output"))]
pub mod audio_output;

#[cfg(any(test, feature = "macos-host-audio", feature = "windows-host-audio"))]
pub mod host_audio_batch;
#[cfg(all(
    any(target_os = "linux", target_os = "macos", target_os = "ios", windows),
    feature = "opus"
))]
pub mod opus;

#[cfg(any(
    test,
    all(target_os = "macos", feature = "macos-host-audio"),
    all(windows, feature = "windows-audio-capture")
))]
// Portable packer tests do not construct the native owner that uses the
// read budget, close operation and native-only errors.
#[cfg_attr(
    not(any(
        all(target_os = "macos", feature = "macos-host-audio"),
        all(windows, feature = "windows-audio-capture")
    )),
    allow(dead_code)
)]
#[path = "macos_audio_capture_policy.rs"]
mod host_audio_capture_policy;
#[cfg(all(target_os = "macos", feature = "macos-audio"))]
pub mod macos_audio;
// iOS and macOS retain the exact same Rust Audio Queue owner and deadlines;
// only the OS route/session boundary differs.
#[cfg(all(target_os = "ios", feature = "ios-audio"))]
#[path = "macos_audio.rs"]
pub mod ios_audio;
#[cfg(all(target_os = "ios", feature = "ios-audio"))]
#[path = "pulse/playout.rs"]
pub mod ios_audio_playout;
#[cfg(all(target_os = "macos", feature = "macos-host-audio"))]
pub mod macos_audio_capture;
#[cfg(any(
    test,
    all(target_os = "macos", feature = "macos-audio"),
    all(target_os = "ios", feature = "ios-audio"),
    all(windows, feature = "windows-audio-device")
))]
// Test-only builds (every platform) compile the policy without the native
// Core Audio owner that constructs most of its errors.
#[cfg_attr(
    not(any(
        all(target_os = "macos", feature = "macos-audio"),
        all(target_os = "ios", feature = "ios-audio"),
        all(windows, feature = "windows-audio-device")
    )),
    allow(dead_code)
)]
mod macos_audio_policy;
#[cfg(all(windows, feature = "windows-audio-device"))]
pub mod windows_audio;
#[cfg(all(windows, feature = "windows-audio-capture"))]
pub mod windows_audio_capture;
#[cfg(any(test, all(windows, feature = "windows-audio-capture")))]
#[cfg_attr(not(all(windows, feature = "windows-audio-capture")), allow(dead_code))]
mod windows_audio_capture_policy;
#[cfg(all(windows, feature = "windows-audio"))]
#[path = "pulse/playout.rs"]
pub mod windows_audio_playout;
#[cfg(any(test, all(windows, feature = "windows-audio-device")))]
#[cfg_attr(not(all(windows, feature = "windows-audio-device")), allow(dead_code))]
mod windows_audio_policy;
// Both native devices use the same original Opus/ACK/playout owner.
#[cfg(all(target_os = "macos", feature = "macos-audio"))]
#[path = "pulse/playout.rs"]
pub mod macos_audio_playout;

#[cfg(all(target_os = "linux", feature = "linux-pulse-playback"))]
pub mod pulse;

#[cfg(any(
    all(target_os = "linux", feature = "linux-microphone-process"),
    all(target_os = "macos", feature = "macos-microphone-process")
))]
pub mod audio_process;
#[cfg(all(target_os = "macos", feature = "macos-microphone"))]
pub mod macos_microphone;
#[cfg(all(target_os = "macos", feature = "macos-microphone-process"))]
pub mod macos_microphone_capture;
#[cfg(any(test, all(target_os = "macos", feature = "macos-microphone")))]
#[cfg_attr(
    not(all(target_os = "macos", feature = "macos-microphone")),
    allow(dead_code)
)]
mod macos_microphone_policy;
// Core Audio input and output share the same exact local device UID syntax.
#[cfg(any(test, feature = "microphone-process", feature = "cli"))]
pub mod microphone_selection;

#[cfg(all(target_os = "linux", feature = "linux-pipewire-mic"))]
pub mod pipewire_mic;

#[cfg(all(target_os = "linux", feature = "linux-media"))]
pub mod cursor;
#[cfg(all(target_os = "linux", feature = "linux-media"))]
mod damage;
#[cfg(all(target_os = "linux", feature = "linux-media"))]
mod linux;
#[cfg(all(target_os = "linux", feature = "linux-media"))]
pub use linux::*;

#[cfg(any(
    all(
        target_os = "linux",
        any(feature = "linux-media", feature = "linux-input-monitors")
    ),
    all(
        target_os = "macos",
        any(feature = "macos-desktop", feature = "macos-media")
    ),
    all(
        windows,
        any(feature = "windows-media", feature = "windows-opus-process")
    )
))]
mod error;
#[cfg(any(
    all(
        target_os = "linux",
        any(feature = "linux-media", feature = "linux-input-monitors")
    ),
    all(
        target_os = "macos",
        any(feature = "macos-desktop", feature = "macos-media")
    ),
    all(
        windows,
        any(feature = "windows-media", feature = "windows-opus-process")
    )
))]
pub use error::NativeError;

// macOS client presentation and input capture (fr-5a4w).
#[cfg(all(target_os = "macos", feature = "macos-desktop"))]
pub mod macos;
#[cfg(all(target_os = "macos", feature = "macos-media"))]
pub mod macos_capture;
#[cfg(all(target_os = "macos", feature = "macos-clipboard"))]
pub mod macos_clipboard;
#[cfg(any(test, all(target_os = "macos", feature = "macos-clipboard")))]
mod macos_clipboard_privacy;
#[cfg(any(test, all(target_os = "macos", feature = "macos-clipboard")))]
mod macos_clipboard_state;
#[cfg(any(test, all(target_os = "macos", feature = "macos-desktop")))]
#[cfg_attr(
    not(all(target_os = "macos", feature = "macos-desktop")),
    allow(dead_code)
)]
mod macos_shortcuts;
#[cfg(any(test, all(target_os = "macos", feature = "macos-desktop")))]
mod macos_snapshot;
// Windows host capture: Desktop Duplication into Media Foundation HEVC.
#[cfg(all(windows, feature = "windows-media"))]
pub mod windows_capture;
// The real encoder's event and allocation bounds are exercised on every host.
#[cfg(any(test, all(windows, feature = "windows-media")))]
#[path = "windows_capture/bounds.rs"]
mod windows_encoder_bounds;
// Pure keycode data: compiled for tests everywhere so ordinary CI checks it.
#[cfg(any(
    test,
    all(
        target_os = "macos",
        any(feature = "macos-desktop", feature = "macos-input")
    )
))]
pub mod macos_keys;
// Display geometry the capture catalog and the input executor share.
#[cfg(any(
    test,
    all(
        target_os = "macos",
        any(feature = "macos-media", feature = "macos-input")
    )
))]
pub mod macos_display;
// macOS host input injection for the per-lease executor (never frd).
#[cfg(all(target_os = "macos", feature = "macos-input"))]
pub mod macos_input;
#[cfg(any(test, all(target_os = "macos", feature = "macos-input")))]
pub mod macos_input_state;
// Independent native session evidence; no capture, input, clipboard or UI grant.
#[cfg(all(target_os = "macos", feature = "macos-session-monitor"))]
pub mod macos_session;
#[cfg(any(test, all(target_os = "macos", feature = "macos-session-monitor")))]
mod macos_session_policy;
// Visible host-lifetime stop surface; never constructs an input executor.
#[cfg(all(target_os = "macos", feature = "macos-observation-indicator"))]
pub mod macos_approval;
#[cfg(any(
    test,
    all(target_os = "macos", feature = "macos-observation-indicator")
))]
mod macos_approval_policy;
#[cfg(all(target_os = "macos", feature = "macos-observation-indicator"))]
pub mod macos_observation;
#[cfg(any(
    test,
    all(target_os = "macos", feature = "macos-observation-indicator")
))]
mod macos_observation_policy;
#[cfg(any(test, all(target_os = "macos", feature = "macos-desktop")))]
mod macos_sizing;
// Invocation consent and native key gestures are portable policy, not AppKit.
#[cfg(any(test, all(target_os = "macos", feature = "macos-desktop")))]
mod macos_control;
#[cfg(any(test, all(target_os = "macos", feature = "macos-desktop")))]
mod macos_file_choice;
#[cfg(any(test, all(target_os = "macos", feature = "macos-desktop")))]
mod macos_file_pacing;
#[cfg(any(test, all(target_os = "macos", feature = "macos-desktop")))]
pub mod macos_input_receipts;
#[cfg(any(test, all(target_os = "macos", feature = "macos-desktop")))]
pub mod macos_live_observation;
#[cfg(any(test, all(target_os = "macos", feature = "macos-desktop")))]
mod macos_observe_once;
#[cfg(any(test, all(target_os = "macos", feature = "macos-desktop")))]
mod macos_resize;
#[cfg(any(test, all(target_os = "macos", feature = "macos-desktop")))]
mod macos_scroll;
#[cfg(any(test, all(target_os = "macos", feature = "macos-desktop")))]
mod macos_switch;
#[cfg(any(test, all(target_os = "macos", feature = "macos-desktop")))]
mod macos_text;
// File selection/one-use consent uses the real portable frd owners. Exercise
// it in Linux CI as well as in the native Mac desktop build.
#[cfg(all(test, target_os = "linux", feature = "linux-desktop"))]
#[path = "macos/files.rs"]
pub mod macos_files;

#[cfg(all(target_os = "linux", feature = "linux-directory-picker"))]
pub mod directory_picker;

// One bounded local-drop parser and selection worker for both native desktops.
// These contain no window-system calls or alternate transfer implementation.
#[cfg(any(
    test,
    all(target_os = "linux", feature = "linux-viewer-window"),
    all(target_os = "linux", feature = "linux-directory-picker"),
    all(target_os = "macos", feature = "macos-desktop")
))]
// Picker-only builds reuse URI parsing; the window-owned drop inbox is dormant.
// Keep its normal dead-code checks in desktop builds and all test builds.
#[cfg_attr(
    all(
        not(test),
        target_os = "linux",
        feature = "linux-directory-picker",
        not(feature = "linux-viewer-window")
    ),
    allow(dead_code)
)]
#[path = "viewer_window/file_drop.rs"]
pub(crate) mod file_drop;
#[cfg(any(
    all(target_os = "linux", feature = "linux-viewer-window"),
    all(target_os = "macos", feature = "macos-desktop")
))]
#[path = "viewer_window/file_send.rs"]
pub mod file_selection;
#[cfg(any(
    all(test, target_os = "linux", feature = "linux-desktop"),
    all(target_os = "macos", feature = "macos-desktop")
))]
#[path = "macos/file_drop.rs"]
mod macos_file_drop;

#[cfg(all(target_os = "linux", feature = "linux-media"))]
pub mod capture;

// The original dual-clock rate bound is shared by software, VideoToolbox and
// Media Foundation capture. Compile its pure policy tests on every host.
#[cfg(any(
    test,
    all(target_os = "linux", feature = "linux-media"),
    all(target_os = "macos", feature = "macos-media"),
    all(windows, feature = "windows-media")
))]
#[path = "capture/rate.rs"]
mod capture_rate;

#[cfg(all(
    target_os = "linux",
    any(feature = "linux-media", feature = "linux-desktop")
))]
pub mod host_picker;

#[cfg(all(target_os = "linux", feature = "linux-media"))]
pub mod image_transfer;

#[cfg(all(
    target_os = "linux",
    any(
        feature = "linux-media",
        feature = "linux-input",
        feature = "linux-session-ui",
        feature = "opus-process",
        feature = "linux-microphone-process"
    )
))]
mod parent;
#[cfg(all(target_os = "linux", feature = "linux-media"))]
pub use parent::bind_worker_parent;
#[cfg(all(
    target_os = "linux",
    any(
        feature = "linux-media",
        feature = "linux-input",
        feature = "linux-session-ui",
        feature = "opus-process",
        feature = "linux-microphone-process"
    )
))]
pub use parent::{ParentUnbound, bind_parent};

#[cfg(any(
    all(target_os = "ios", feature = "ios-audio"),
    all(
        target_os = "linux",
        any(
            feature = "linux-input",
            feature = "linux-audio",
            feature = "linux-microphone-capture",
            feature = "linux-microphone-playout"
        )
    ),
    all(
        target_os = "macos",
        any(
            test,
            feature = "macos-input",
            feature = "macos-audio",
            feature = "macos-host-audio",
            feature = "macos-microphone-process",
            feature = "macos-clipboard",
            feature = "macos-session-monitor",
            feature = "macos-observation-indicator"
        )
    )
))]
pub mod clock;

#[cfg(all(target_os = "linux", feature = "linux-input"))]
pub mod input;
#[cfg(all(target_os = "linux", feature = "linux-input"))]
mod keyboard;

#[cfg(all(target_os = "linux", feature = "linux-input-agent"))]
pub mod input_agent;
#[cfg(all(
    target_os = "linux",
    any(
        feature = "linux-media",
        feature = "linux-input",
        feature = "linux-viewer-input"
    )
))]
pub mod xlib;

#[cfg(all(
    target_os = "linux",
    any(feature = "linux-displays", feature = "linux-input-monitors")
))]
pub mod displays;

#[cfg(all(target_os = "linux", feature = "linux-clipboard"))]
pub mod clipboard;

#[cfg(all(target_os = "linux", feature = "linux-clipboard"))]
pub mod clipboard_observation;

#[cfg(all(
    target_os = "linux",
    any(feature = "linux-session-ui", feature = "linux-input")
))]
pub mod sharing_indicator;

#[cfg(all(
    target_os = "linux",
    any(feature = "linux-input", feature = "linux-viewer-input")
))]
mod key_names;

#[cfg(all(target_os = "linux", feature = "linux-viewer-input"))]
pub mod viewer_input;

#[cfg(all(target_os = "linux", feature = "linux-viewer-input"))]
pub mod viewer_cursor;

#[cfg(all(target_os = "linux", feature = "linux-viewer-window"))]
pub mod viewer_window;

#[cfg(all(target_os = "linux", feature = "linux-viewer-window"))]
mod linux_observation;

#[cfg(all(target_os = "linux", feature = "linux-desktop"))]
pub mod desktop;

#[cfg(all(target_os = "linux", feature = "linux-viewer-window"))]
pub mod display_picker;

#[cfg(all(target_os = "linux", feature = "linux-logind"))]
pub mod logind;

// Positive decisions remain confined to the supervised native session child.
#[cfg(all(
    target_os = "linux",
    any(feature = "linux-input", feature = "linux-session-ui")
))]
pub mod approval_surface;

#[cfg(all(target_os = "linux", feature = "linux-desktop"))]
pub mod file_progress;

#[cfg(all(target_os = "macos", feature = "cli"))]
pub mod tailnet_macos;
