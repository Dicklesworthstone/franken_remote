//! Descriptor-bound digest reuse during recursive folder inspection only.
//!
//! Current traversal still opens and checks every node and applies the original
//! byte/name/node bounds. Cached content never authorizes a sender: production
//! transfer preparation independently hashes all selected bytes again.
use super::{
    EntryDigest, Error, ExpectedSource, File, Identity, SourceSnapshot, prepare_digests, tree,
    unchanged,
};
use crate::rx::MetadataExt;
use std::collections::BTreeMap;

const MAX_RETAINED_HANDLES: usize = 64;

struct CachedDigest {
    // Keeping the original inode open prevents reuse after pathname replacement.
    file: File,
    original: Identity,
    digest: EntryDigest,
}

/// No plaintext or transfer authority is retained. The caller supplies one
/// shared handle budget across the entire source and bounds verification age.
/// A directory spends one handle on its root; regular files need no second
/// root handle. Empty caches own no descriptors.
pub(crate) struct SourceSnapshotCache {
    root: Option<File>,
    name: String,
    directory: bool,
    entries: BTreeMap<String, CachedDigest>,
}
impl SourceSnapshotCache {
    pub(crate) fn retained_handles(&self) -> usize {
        self.entries.len() + usize::from(self.root.is_some())
    }

    fn matches(&self, file: &File, name: &str, directory: bool) -> Result<bool, Error> {
        if self.name != name || self.directory != directory || self.entries.is_empty() {
            return Ok(false);
        }
        let retained = self
            .root
            .as_ref()
            .or_else(|| self.entries.first_key_value().map(|(_, entry)| &entry.file))
            .ok_or(Error::Source)?;
        let original = retained.metadata()?;
        let current = file.metadata()?;
        Ok(original.dev() == current.dev()
            && original.ino() == current.ino()
            && original.is_dir() == directory
            && current.is_dir() == directory)
    }

    fn digest<F>(&self, entry: &tree::Selected, check: &mut F) -> Result<Option<EntryDigest>, Error>
    where
        F: FnMut() -> Result<(), Error>,
    {
        let tree::Contents::File { file, original } = &entry.contents else {
            return Ok(None);
        };
        let Some(cached) = self.entries.get(&entry.path) else {
            return Ok(None);
        };
        if cached.original != *original || !eligible(original) {
            return Ok(None);
        }
        // Both the old retained descriptor and the new no-follow open must
        // still name this exact version around every authority callback.
        check()?;
        unchanged(file, original)?;
        unchanged(&cached.file, &cached.original)?;
        check()?;
        unchanged(file, original)?;
        unchanged(&cached.file, &cached.original)?;
        Ok(Some(cached.digest.clone()))
    }
}

fn eligible(original: &Identity) -> bool {
    // Empty/proc-style files always retain the actual EOF probe. Coarse or
    // unknown timestamp evidence cannot avoid content reads.
    original.2 != 0
        && original.3 > 0
        && original.5 > 0
        && (1..1_000_000_000).contains(&original.4)
        && (1..1_000_000_000).contains(&original.6)
}

/// Return the canonical source version, its current bounded cache and whether
/// any digest avoided a read. The folder owner forces a full read by passing
/// `None`; this function never restarts or extends that verification interval.
#[allow(
    clippy::too_many_arguments,
    reason = "Keep the selected root, traversal bounds, paired-root guard and shared cache budget explicit."
)]
pub(crate) fn snapshot_selected_cached(
    file: File,
    name: &str,
    directory: bool,
    maximum_bytes: u64,
    maximum_nodes: usize,
    roots: Option<&crate::sync::SourceRoot>,
    maximum_cached_handles: usize,
    previous: Option<&SourceSnapshotCache>,
    check: &mut impl FnMut() -> Result<(), Error>,
) -> Result<(SourceSnapshot, SourceSnapshotCache, bool), Error> {
    check()?;
    if name.len() > 255
        || name.starts_with(".fr-part-")
        || asupersync::atp::safety::validate_portable_path_component(name).is_err()
    {
        return Err(Error::Name);
    }
    let previous = match previous {
        Some(previous) if previous.matches(&file, name, directory)? => Some(previous),
        _ => None,
    };
    let mut selected = tree::Selection::with_node_limit_and_roots(
        file,
        name,
        directory,
        maximum_bytes,
        maximum_nodes,
        roots,
        check,
    )?;
    let mut reused = false;
    let (manifest, digests) = prepare_digests(
        &mut selected,
        name.to_owned(),
        directory,
        check,
        &mut |entry, check| {
            let digest = match previous {
                Some(previous) => previous.digest(entry, check)?,
                None => None,
            };
            reused |= digest.is_some();
            Ok(digest)
        },
    )?;
    let version = ExpectedSource::from_manifest(&manifest)?;
    let inspected_entries = selected.inspected_entries();
    selected.check(check)?;
    let (entries, root) = selected.into_entries_and_root();
    let maximum_files = maximum_cached_handles
        .min(MAX_RETAINED_HANDLES)
        .saturating_sub(usize::from(directory));
    let mut cache = SourceSnapshotCache {
        root: None,
        name: name.to_owned(),
        directory,
        entries: BTreeMap::new(),
    };
    // Consume already-open descriptors after the complete checked snapshot.
    // At no point do cache construction and traversal own cloned file sets.
    for (entry, digest) in entries.into_iter().zip(digests) {
        if cache.entries.len() == maximum_files {
            continue;
        }
        let tree::Contents::File { file, original } = entry.contents else {
            continue;
        };
        if !eligible(&original) {
            continue;
        }
        if cache
            .entries
            .insert(
                entry.path,
                CachedDigest {
                    file,
                    original,
                    digest,
                },
            )
            .is_some()
        {
            return Err(Error::SourceChanged);
        }
    }
    if !cache.entries.is_empty() {
        cache.root = root;
    }
    Ok((
        SourceSnapshot {
            version,
            inspected_entries,
        },
        cache,
        reused,
    ))
}

#[cfg(test)]
mod tests;
