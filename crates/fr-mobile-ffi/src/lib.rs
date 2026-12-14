//! The `FrankenRemote` iOS client's Rust core, exported to the Swift app
//! through the hand-written C ABI in `include/fr_mobile.h`.
//!
//! The app names a host by its `MagicDNS` name (`<machine>.<tailnet>.ts.net`);
//! the session resolves it, refuses any address outside the tailnet ranges,
//! verifies the host's Let's Encrypt certificate for exactly that name against
//! the bundled ISRG roots, and pins the addresses it saw so a later connection
//! that resolves elsewhere is refused (see docs/ios-client.md). Tailscale's
//! network extension carries the packets and is the authority for which
//! machines this device may reach; frd's host policy decides whether the
//! viewer may watch or control.
//!
//! iOS links it for the app and macOS runs the host tests of the same code;
//! Windows builds the session core for its client (`windows-session`, no C
//! ABI yet). Other platforms compile an empty crate.
#![cfg_attr(
    not(any(target_os = "ios", target_os = "macos", windows)),
    allow(unused)
)]

#[cfg(all(target_os = "ios", feature = "session"))]
mod ios_clipboard;
#[cfg(any(test, target_os = "ios"))]
mod ios_clipboard_policy;

#[cfg(all(target_os = "ios", feature = "session"))]
mod ios_playback;
#[cfg(any(
    test,
    all(
        feature = "session",
        any(
            target_os = "ios",
            all(target_os = "macos", feature = "macos-session"),
            all(windows, feature = "windows-session")
        )
    )
))]
mod playback_state;

// The real bounded file-choice owner is shared with portable policy tests.
#[cfg(any(
    test,
    all(
        feature = "session",
        any(target_os = "ios", all(target_os = "macos", feature = "macos-session"))
    )
))]
mod upload_selection;

#[cfg(any(
    test,
    all(
        feature = "session",
        any(target_os = "ios", all(target_os = "macos", feature = "macos-session"))
    )
))]
mod download_selection;

#[cfg(any(target_os = "ios", target_os = "macos", windows))]
pub mod events;
#[cfg(any(test, target_os = "ios", target_os = "macos", windows))]
pub mod input;
#[cfg(any(target_os = "ios", target_os = "macos", windows))]
pub mod roots;
#[cfg(any(target_os = "ios", target_os = "macos", windows))]
pub mod video;

#[cfg(any(windows, test))]
#[path = "video/windows_contract.rs"]
mod windows_video_contract;

// The native cursor exchange is safe, platform-neutral state. Its exact
// bounds/ownership tests run on every test host; the session opts into it.
#[cfg(any(
    test,
    all(
        feature = "session",
        any(
            target_os = "ios",
            all(target_os = "macos", feature = "macos-session"),
            all(windows, feature = "windows-session")
        )
    )
))]
#[path = "session/local_cursor.rs"]
pub mod local_cursor;

// These platform-neutral policies use the real file/session types on portable
// test hosts too. No decoder substitute or alternate production path is built.
#[cfg(all(
    test,
    feature = "session",
    not(any(target_os = "ios", target_os = "macos", windows))
))]
#[path = "session/download.rs"]
mod download;
#[cfg(all(
    test,
    feature = "session",
    not(any(target_os = "ios", target_os = "macos", windows))
))]
#[path = "session/file_offer.rs"]
mod file_offer;

#[cfg(all(
    test,
    feature = "session",
    not(any(target_os = "ios", target_os = "macos", windows))
))]
#[path = "session/files.rs"]
mod files;

#[cfg(all(
    feature = "session",
    any(
        target_os = "ios",
        all(target_os = "macos", feature = "macos-session"),
        all(windows, feature = "windows-session")
    )
))]
pub mod session;

#[cfg(all(
    feature = "session",
    any(
        target_os = "ios",
        all(target_os = "macos", feature = "macos-session"),
        all(windows, feature = "windows-session")
    )
))]
pub mod directory;

#[cfg(all(
    feature = "session",
    any(target_os = "ios", all(target_os = "macos", feature = "macos-session"))
))]
pub mod ffi;
