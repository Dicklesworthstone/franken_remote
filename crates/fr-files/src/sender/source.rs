//! Locally selected descriptors, disk-only hashing/reads, one outstanding result.
// Exercises a Linux drop directory end to end (see receive::directory).
#[cfg(all(test, target_os = "linux"))]
mod cleanup_tests;
#[cfg(all(test, unix))]
mod custody_tests;
#[cfg(all(test, unix))]
mod scope_tests;
#[cfg(unix)]
mod snapshot_cache;
#[cfg(all(test, unix))]
mod snapshot_tests;
#[cfg(unix)]
pub(crate) use snapshot_cache::{SourceSnapshotCache, snapshot_selected_cached};
#[cfg(all(test, unix))]
mod tests;
mod tree;
#[cfg(unix)]
use super::ExpectedSource;
use super::{Error, Policy, SourceScope};
use crate::receive::MAX_CHUNK_BYTES;
use crate::rx::MetadataExt;
use asupersync::{
    cx::Cx,
    net::atp::{
        transport_common::{
            EntryDigest, EntryMetadata, FileKind, StagedEntryReceive,
            flat_merkle_root_from_digests, hex_encode, metadata_commitment,
        },
        transport_tcp::{ManifestEntry, TransferManifest},
    },
    time::TimerDriverHandle,
};
use std::{
    fs::{File, Metadata},
    io::{Read, Seek},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

pub(super) enum Event {
    Prepared(Box<TransferManifest>),
    Chunk {
        index: u32,
        offset: u64,
        bytes: Vec<u8>,
    },
    End,
}
struct Gate {
    stop: Arc<AtomicBool>,
    cx: Cx,
    clock: TimerDriverHandle,
    deadline: u64,
    scope: Option<SourceScope>,
    owner_scope: Option<SourceScope>,
}
impl Gate {
    fn check(&self) -> Result<(), Error> {
        if self.stop.load(Ordering::Acquire) || self.cx.is_cancel_requested() {
            return Err(Error::Cancelled);
        }
        let now = self.clock.now().as_nanos() / 1000;
        if now >= self.deadline {
            return Err(Error::Expired);
        }
        if let Some(scope) = &self.owner_scope {
            scope.check(now)?;
        }
        if let Some(scope) = &self.scope {
            scope.check(now)?;
        }
        if self.clock.now().as_nanos() / 1000 >= self.deadline {
            return Err(Error::Expired);
        }
        Ok(())
    }
}

pub(super) struct Source {
    command: SyncSender<usize>,
    result: Receiver<Result<Event, Error>>,
    stop: Arc<AtomicBool>,
    failure: Arc<Mutex<Option<Error>>>,
    thread: Option<JoinHandle<()>>,
    pending: bool,
}
impl Source {
    pub(super) fn spawn(
        cx: Cx,
        file: File,
        name: String,
        policy: Policy,
        deadline: u64,
    ) -> Result<Self, Error> {
        Self::spawn_selected(
            cx,
            SelectedSource {
                file,
                name,
                directory: false,
                expected_bytes: None,
            },
            policy,
            deadline,
            None,
            None,
        )
    }
    pub(super) fn spawn_directory(
        cx: Cx,
        file: File,
        name: String,
        policy: Policy,
        deadline: u64,
    ) -> Result<Self, Error> {
        Self::spawn_selected(
            cx,
            SelectedSource {
                file,
                name,
                directory: true,
                expected_bytes: None,
            },
            policy,
            deadline,
            None,
            None,
        )
    }
    pub(super) fn spawn_selected(
        cx: Cx,
        selected: SelectedSource,
        policy: Policy,
        deadline: u64,
        scope: Option<SourceScope>,
        owner_scope: Option<SourceScope>,
    ) -> Result<Self, Error> {
        if selected
            .expected_bytes
            .is_some_and(|size| size > policy.max_file_bytes)
        {
            return Err(Error::Limits);
        }
        let clock = cx.timer_driver().ok_or(Error::Clock)?;
        let (send, command) = mpsc::sync_channel(1);
        let (reply, result) = mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let failure = Arc::new(Mutex::new(None));
        let worker_failure = failure.clone();
        let gate = Gate {
            stop: stop.clone(),
            cx,
            clock,
            deadline,
            scope,
            owner_scope,
        };
        let thread = thread::Builder::new()
            .name("fr-file-source".into())
            .spawn(move || {
                if let Err(error) = run(selected, policy, &gate, &command, &reply) {
                    // Independent scope/deadline checks can end the source while
                    // Prepared or Chunk still occupies its one result slot.
                    // Retain the original failure separately: a stalled parent
                    // must not turn it into stale data or a generic disconnect.
                    record_failure(error, &worker_failure, &reply);
                }
            })
            .map_err(|_| Error::Spawn)?;
        Ok(Self {
            command: send,
            result,
            stop,
            failure,
            thread: Some(thread),
            pending: true,
        })
    }
    pub(super) fn poll(&mut self) -> Result<Option<Event>, Error> {
        if let Err(error) = self.check_failure() {
            self.pending = false;
            // At most one unpublished result is retained. A terminal source
            // never hands that payload back to its original network owner.
            let _ = self.result.try_recv();
            return Err(error);
        }
        if !self.pending {
            return Ok(None);
        }
        match self.result.try_recv() {
            Ok(event) => {
                self.pending = false;
                self.check_failure()?;
                event.map(Some)
            }
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => {
                self.check_failure()?;
                Err(Error::Worker)
            }
        }
    }
    pub(super) fn request(&mut self, maximum: usize) -> Result<(), Error> {
        self.check_failure()?;
        if self.pending {
            return Err(Error::Busy);
        }
        if !(1..=MAX_CHUNK_BYTES).contains(&maximum) {
            return Err(Error::Limits);
        }
        if self.command.try_send(maximum).is_err() {
            self.check_failure()?;
            return Err(Error::Worker);
        }
        self.pending = true;
        Ok(())
    }
    fn check_failure(&self) -> Result<(), Error> {
        let failure = self.failure.lock().map_err(|_| Error::Worker)?;
        (*failure).map_or(Ok(()), Err)
    }
    pub(super) fn pending(&self) -> bool {
        self.pending
    }
    pub(super) fn stop(&self) {
        self.stop.store(true, Ordering::Release);
    }
    pub(super) fn finished(&self) -> bool {
        self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }
    pub(super) fn reap(&mut self) -> Option<Result<(), Error>> {
        if !self.finished() {
            return None;
        }
        self.thread
            .take()
            .map(|thread| thread.join().map_err(|_| Error::Worker))
    }
}
impl Drop for Source {
    fn drop(&mut self) {
        self.stop();
    }
}

fn record_failure(
    error: Error,
    failure: &Mutex<Option<Error>>,
    reply: &SyncSender<Result<Event, Error>>,
) {
    if let Ok(mut failure) = failure.lock() {
        failure.get_or_insert(error);
    }
    let _ = reply.try_send(Err(error));
}

#[derive(PartialEq, Eq)]
struct Identity(u64, u64, u64, i64, i64, i64, i64);
fn identity(m: &Metadata) -> Identity {
    Identity(
        m.dev(),
        m.ino(),
        m.len(),
        m.mtime(),
        m.mtime_nsec(),
        m.ctime(),
        m.ctime_nsec(),
    )
}
fn unchanged(file: &File, original: &Identity) -> Result<(), Error> {
    if identity(&file.metadata().map_err(Error::from)?) != *original {
        return Err(Error::SourceChanged);
    }
    Ok(())
}
// Some proc-style regular files report zero length while returning data. Never
// silently send an empty/truncated file based only on the metadata size.
fn eof(file: &mut File) -> Result<(), Error> {
    if file.read(&mut [0_u8; 1]).map_err(Error::from)? != 0 {
        return Err(Error::SourceChanged);
    }
    Ok(())
}
pub(super) struct SelectedSource {
    pub(super) file: File,
    pub(super) name: String,
    pub(super) directory: bool,
    pub(super) expected_bytes: Option<u64>,
}

fn run(
    selected: SelectedSource,
    policy: Policy,
    gate: &Gate,
    command: &Receiver<usize>,
    reply: &SyncSender<Result<Event, Error>>,
) -> Result<(), Error> {
    let SelectedSource {
        file,
        name,
        directory,
        expected_bytes,
    } = selected;
    let maximum = expected_bytes.map_or(policy.max_file_bytes, |expected| {
        expected.min(policy.max_file_bytes)
    });
    let mut check = || gate.check();
    // A scanned selection cannot grow into the ordinary sender's larger byte
    // allowance while being independently rehashed. Empty versions keep a
    // zero-byte ceiling. Kind/shape or size changes refuse before content reads.
    let mut selected =
        tree::Selection::new(file, &name, directory, maximum, &mut check).map_err(|error| {
            if expected_bytes.is_some() && matches!(error, Error::Source | Error::Limits) {
                Error::SourceChanged
            } else {
                error
            }
        })?;
    let (manifest, expected) = prepare(&mut selected, name, directory, &mut check)?;
    reply
        .try_send(Ok(Event::Prepared(Box::new(manifest))))
        .map_err(|_| Error::Worker)?;
    let mut index = 0;
    let mut offset = 0;
    let mut verification = StagedEntryReceive::new(PathBuf::new());
    loop {
        gate.check()?;
        let maximum = match command.recv_timeout(Duration::from_millis(10)) {
            Ok(maximum) => maximum,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
        };
        selected.check(&mut check)?;
        // Finish zero-byte entries too, without manufacturing empty data frames.
        while let Some(entry) = selected.entries.get_mut(index) {
            if offset != entry.size() {
                break;
            }
            if let tree::Contents::File { file, original } = &mut entry.contents {
                eof(file)?;
                unchanged(file, original)?;
            }
            let (actual, _, _) = verification.finalize(entry.path.clone());
            if actual.content_sha256 != expected[index] {
                return Err(Error::SourceChanged);
            }
            verification = StagedEntryReceive::new(PathBuf::new());
            index += 1;
            offset = 0;
        }
        if index == selected.entries.len() {
            selected.check(&mut check)?;
            reply.try_send(Ok(Event::End)).map_err(|_| Error::Worker)?;
            return Ok(());
        }
        let entry = &mut selected.entries[index];
        let tree::Contents::File { file, original } = &mut entry.contents else {
            return Err(Error::Protocol);
        };
        let n = usize::try_from((original.2 - offset).min(maximum as u64))
            .map_err(|_| Error::Limits)?;
        let mut bytes = vec![0; n];
        file.read_exact(&mut bytes)?;
        verification.update_with_chunk(&bytes);
        gate.check()?;
        unchanged(file, original)?;
        reply
            .try_send(Ok(Event::Chunk {
                index: u32::try_from(index).map_err(|_| Error::Limits)?,
                offset,
                bytes,
            }))
            .map_err(|_| Error::Worker)?;
        offset += n as u64;
    }
}

fn prepare(
    selected: &mut tree::Selection,
    name: String,
    directory: bool,
    check: &mut impl FnMut() -> Result<(), Error>,
) -> Result<(TransferManifest, Vec<[u8; 32]>), Error> {
    let (manifest, digests) =
        prepare_digests(selected, name, directory, check, &mut |_, _| Ok(None))?;
    Ok((
        manifest,
        digests.iter().map(|digest| digest.content_sha256).collect(),
    ))
}

/// Preserve ATP's complete canonical digest, including its content identifier.
/// Only folder inspection supplies a reuse callback. The actual sender always
/// enters through `prepare` above and independently reads every selected byte.
fn prepare_digests<F>(
    selected: &mut tree::Selection,
    name: String,
    directory: bool,
    check: &mut F,
    reuse: &mut impl FnMut(&tree::Selected, &mut F) -> Result<Option<EntryDigest>, Error>,
) -> Result<(TransferManifest, Vec<EntryDigest>), Error>
where
    F: FnMut() -> Result<(), Error>,
{
    let mut digests = Vec::with_capacity(selected.entries.len());
    let mut entries = Vec::with_capacity(selected.entries.len());
    let mut buffer = vec![0_u8; MAX_CHUNK_BYTES];
    for (index, entry) in selected.entries.iter_mut().enumerate() {
        check()?;
        let size = entry.size();
        let digest = match reuse(entry, check)? {
            Some(digest) => digest,
            None => hash_entry(entry, &mut buffer, check)?,
        };
        let metadata = if matches!(&entry.contents, tree::Contents::Directory) {
            Some(EntryMetadata {
                file_kind: FileKind::Directory,
                ..EntryMetadata::default()
            })
        } else {
            None
        };
        check()?;
        entries.push(ManifestEntry {
            index: u32::try_from(index).map_err(|_| Error::Limits)?,
            rel_path: entry.path.clone(),
            size,
            sha256_hex: hex_encode(&digest.content_sha256),
            metadata,
            members: Vec::new(),
        });
        digests.push(digest);
    }
    selected.check(check)?;
    let root = flat_merkle_root_from_digests(&digests);
    // The pinned ATP commitment includes every entry, using bare Regular
    // metadata for files. Omitting those files would commit a different graph.
    let bare = EntryMetadata::default();
    let pairs = entries
        .iter()
        .map(|entry| {
            (
                entry.rel_path.as_str(),
                entry.metadata.as_ref().unwrap_or(&bare),
            )
        })
        .collect::<Vec<_>>();
    let metadata_root_hex = metadata_commitment(&pairs);
    if directory {
        match &metadata_root_hex {
            Some(metadata_root) => crate::receive::DirectoryManifest::with_metadata(
                name.clone(),
                selected.total_bytes(),
                entries.clone(),
                root.clone(),
                metadata_root.clone(),
            ),
            None => crate::receive::DirectoryManifest::new(
                name.clone(),
                selected.total_bytes(),
                entries.clone(),
                root.clone(),
            ),
        }
        .map_err(|_| Error::Source)?;
    }
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(|_| Error::Source)?;
    let manifest = TransferManifest {
        transfer_id: hex_encode(&random),
        root_name: name,
        is_directory: directory,
        total_bytes: selected.total_bytes(),
        merkle_root_hex: root,
        metadata_root_hex,
        directory_metadata: None,
        delta_manifest: None,
        entries,
    };
    Ok((manifest, digests))
}

/// The canonical full-read path for every transfer and every uncached entry.
fn hash_entry(
    entry: &mut tree::Selected,
    buffer: &mut [u8],
    check: &mut impl FnMut() -> Result<(), Error>,
) -> Result<EntryDigest, Error> {
    let size = entry.size();
    let mut hash = StagedEntryReceive::new(PathBuf::new());
    if let tree::Contents::File { file, original } = &mut entry.contents {
        file.rewind()?;
        let mut offset = 0;
        while offset < size {
            check()?;
            let n = usize::try_from((size - offset).min(MAX_CHUNK_BYTES as u64))
                .map_err(|_| Error::Limits)?;
            // An early EOF is a changed version, eligible for the original
            // bounded pre-offer retry; a persistent I/O fault stays distinct.
            file.read_exact(&mut buffer[..n]).map_err(|error| {
                if error.kind() == std::io::ErrorKind::UnexpectedEof {
                    Error::SourceChanged
                } else {
                    Error::from(error)
                }
            })?;
            check()?;
            hash.update_with_chunk(&buffer[..n]);
            offset += n as u64;
        }
        buffer.fill(0);
        eof(file)?;
        unchanged(file, original)?;
        file.rewind()?;
    }
    check()?;
    Ok(hash.finalize(entry.path.clone()).0)
}

/// A bounded version fingerprint produced by the same walker and canonical ATP
/// manifest builder used by the actual sender. It conveys no file authority.
#[cfg(unix)]
pub(crate) struct SourceSnapshot {
    pub(crate) version: ExpectedSource,
    /// Descendants only. The enclosing folder scanner charges the selected
    /// root entry once; a regular selected file contributes no descendants.
    pub(crate) inspected_entries: usize,
}

/// Inspect one already pinned selection under the original scanner's callback.
/// All traversal descriptors close before returning. A later sender must still
/// independently prepare and match this exact version before offering any bytes.
#[cfg(all(test, unix))]
pub(crate) fn snapshot_selected(
    file: File,
    name: &str,
    directory: bool,
    maximum_bytes: u64,
    maximum_nodes: usize,
    check: &mut impl FnMut() -> Result<(), Error>,
) -> Result<SourceSnapshot, Error> {
    snapshot_selected_with_roots(
        file,
        name,
        directory,
        maximum_bytes,
        maximum_nodes,
        None,
        check,
    )
}

/// A standing job keeps its paired receiving directory out of every recursive
/// snapshot, including aliases reached through a nested mount.
#[cfg(all(test, unix))]
pub(crate) fn snapshot_selected_with_roots(
    file: File,
    name: &str,
    directory: bool,
    maximum_bytes: u64,
    maximum_nodes: usize,
    roots: Option<&crate::sync::SourceRoot>,
    check: &mut impl FnMut() -> Result<(), Error>,
) -> Result<SourceSnapshot, Error> {
    check()?;
    if name.len() > 255
        || name.starts_with(".fr-part-")
        || asupersync::atp::safety::validate_portable_path_component(name).is_err()
    {
        return Err(Error::Name);
    }
    let mut selected = tree::Selection::with_node_limit_and_roots(
        file,
        name,
        directory,
        maximum_bytes,
        maximum_nodes,
        roots,
        check,
    )?;
    let (manifest, _) = prepare(&mut selected, name.to_owned(), directory, check)?;
    let version = ExpectedSource::from_manifest(&manifest)?;
    check()?;
    Ok(SourceSnapshot {
        version,
        inspected_entries: selected.inspected_entries(),
    })
}
