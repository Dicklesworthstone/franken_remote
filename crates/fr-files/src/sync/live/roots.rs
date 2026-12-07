//! Descriptor-pinned separation for two independent standing directions.
use super::{DropDirectory, LiveError, SyncError};
use std::sync::{Arc, Mutex};

/// This source and the optional original receiving root on the same endpoint.
/// Clones retain the same guard through configuration, attachment and scanning;
/// they never recreate consent, budgets or a source-version ledger.
#[derive(Clone)]
pub struct SourceRoot {
    id: u64,
    source: DropDirectory,
    destination: Arc<Mutex<Option<(u64, DropDirectory)>>>,
}
impl std::fmt::Debug for SourceRoot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SourceRoot([pinned local roots])")
    }
}
impl SourceRoot {
    pub(super) fn new(id: u64, source: DropDirectory) -> Self {
        Self {
            id,
            source,
            destination: Arc::new(Mutex::new(None)),
        }
    }

    /// Inspect an independently consented receiving job without consuming or
    /// installing either choice. Same IDs, same roots and containment through
    /// either descriptor's parent chain are refused. No pathname is reopened
    /// and no content is read. Recursive scanning also rejects aliases of the
    /// receiving root encountered beneath its source.
    pub fn check_destination(&self, id: u64, destination: &DropDirectory) -> Result<(), LiveError> {
        if id == 0 || id == self.id {
            return Err(LiveError::InvalidConfig);
        }
        disjoint(&self.source, destination).map_err(LiveError::Source)
    }

    /// Install the original receiving root once. Repeating the same pair is
    /// allowed while owners move; a second identity cannot replace its guard.
    pub fn pair_destination(&self, id: u64, destination: &DropDirectory) -> Result<(), LiveError> {
        self.check_destination(id, destination)?;
        let mut selected = self
            .destination
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((original_id, original)) = &*selected {
            if *original_id != id || !same_root(original, destination).map_err(LiveError::Source)? {
                return Err(LiveError::InvalidConfig);
            }
        } else {
            *selected = Some((id, destination.clone()));
        }
        Ok(())
    }

    /// Disk workers recheck the actual parent chain, including after a local
    /// rename. Moving either selected root underneath the other stops scanning
    /// before another version can turn a received copy into an outgoing copy.
    pub(super) fn check(&self) -> Result<(), SyncError> {
        let destination = self
            .destination
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some((_, destination)) = destination {
            disjoint(&self.source, &destination)?;
        }
        Ok(())
    }

    /// A recursive snapshot must also reject another mount/path alias of the
    /// receiving directory encountered below its source. Parent ancestry alone
    /// cannot describe a directory mounted into more than one tree.
    #[cfg(unix)]
    pub(crate) fn check_directory(&self, directory: &std::fs::File) -> Result<(), SyncError> {
        let selected = self
            .destination
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, destination)) = &*selected {
            let received = crate::rx::fs::fstat(destination.root_fd())?;
            let current = crate::rx::fs::fstat(directory)?;
            if received.st_dev == current.st_dev && received.st_ino == current.st_ino {
                return Err(SyncError::InvalidRoot);
            }
        }
        Ok(())
    }
}

#[cfg(unix)]
fn same_root(first: &DropDirectory, second: &DropDirectory) -> Result<bool, SyncError> {
    let first = crate::rx::fs::fstat(first.root_fd())?;
    let second = crate::rx::fs::fstat(second.root_fd())?;
    Ok(first.st_dev == second.st_dev && first.st_ino == second.st_ino)
}
#[cfg(not(unix))]
fn same_root(_: &DropDirectory, _: &DropDirectory) -> Result<bool, SyncError> {
    Err(SyncError::UnsupportedPlatform)
}

#[cfg(unix)]
fn disjoint(first: &DropDirectory, second: &DropDirectory) -> Result<(), SyncError> {
    use crate::rx::{
        fd::{AsFd, BorrowedFd},
        fs::{self, Mode, OFlags},
    };
    // Descriptor ancestry is bounded independently of file count. An unknown
    // relationship is refused; it never falls back to textual path prefixes.
    fn contains(ancestor: BorrowedFd<'_>, child: BorrowedFd<'_>) -> Result<bool, SyncError> {
        let expected = fs::fstat(ancestor)?;
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut current = fs::openat(child, ".", flags, Mode::empty())?;
        for _ in 0..256 {
            let identity = fs::fstat(current.as_fd())?;
            if identity.st_dev == expected.st_dev && identity.st_ino == expected.st_ino {
                return Ok(true);
            }
            let parent = fs::openat(current.as_fd(), "..", flags, Mode::empty())?;
            let parent_identity = fs::fstat(parent.as_fd())?;
            if parent_identity.st_dev == identity.st_dev
                && parent_identity.st_ino == identity.st_ino
            {
                return Ok(false);
            }
            current = parent;
        }
        Err(SyncError::InvalidRoot)
    }
    if contains(first.root_fd(), second.root_fd())? || contains(second.root_fd(), first.root_fd())?
    {
        return Err(SyncError::InvalidRoot);
    }
    Ok(())
}
#[cfg(not(unix))]
fn disjoint(_: &DropDirectory, _: &DropDirectory) -> Result<(), SyncError> {
    Err(SyncError::UnsupportedPlatform)
}

#[cfg(all(test, unix))]
#[path = "roots/tests.rs"]
mod tests;
