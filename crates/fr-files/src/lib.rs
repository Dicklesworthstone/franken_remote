#![forbid(unsafe_code)]
//! Transactional materialization for the desktop session's ATP file lane.
//!
//! This crate does not listen, admit peers, or grant file access. The Linux
//! storage boundary writes regular files and bounded portable file trees into a
//! locally selected directory; it never imports links or filesystem metadata.
//! All filesystem operations belong on an owned disk worker, not a reactor or
//! an authority task. Network attachment and permission remain with the session.

// Share the real UDP/TLS integration fixture with private worker-fault tests.
#[cfg(test)]
extern crate self as fr_files;

#[cfg(all(test, target_os = "linux"))]
#[allow(dead_code)]
#[path = "../tests/native_support/mod.rs"]
mod native_support;

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "ios", windows))]
mod rx;

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "ios", windows))]
pub mod receive;

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "ios", windows))]
pub mod session;

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "ios", windows))]
pub mod worker;

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "ios", windows))]
pub mod atp;

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "ios", windows))]
pub mod wire;

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "ios", windows))]
pub mod quic;

/// Bounded native file sender using locally selected descriptors.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "ios", windows))]
pub mod sender;

/// Bounded, authority-fenced ATP folder synchronization (`0x0075 SyncJobState`).
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "ios", windows))]
pub mod sync;
