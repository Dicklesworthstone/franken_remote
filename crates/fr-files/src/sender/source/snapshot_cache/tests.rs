use super::*;
use std::{
    fs::{self, FileTimes},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, UNIX_EPOCH},
};

const MAXIMUM_BYTES: u64 = 4 * 1024 * 1024;
const MAXIMUM_NODES: usize = 128;

struct Directory(PathBuf);
impl Directory {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "fr-recursive-digests-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }

    fn write(&self, name: &str, bytes: &[u8]) {
        let path = self.0.join(name);
        fs::write(&path, bytes).unwrap();
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(
                FileTimes::new()
                    .set_modified(UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789)),
            )
            .unwrap();
    }

    fn cached(
        &self,
        previous: Option<&SourceSnapshotCache>,
        budget: usize,
    ) -> (SourceSnapshot, SourceSnapshotCache, bool) {
        snapshot_selected_cached(
            File::open(&self.0).unwrap(),
            "selected",
            true,
            MAXIMUM_BYTES,
            MAXIMUM_NODES,
            None,
            budget,
            previous,
            &mut || Ok(()),
        )
        .unwrap()
    }

    fn full(&self) -> SourceSnapshot {
        super::super::snapshot_selected_with_roots(
            File::open(&self.0).unwrap(),
            "selected",
            true,
            MAXIMUM_BYTES,
            MAXIMUM_NODES,
            None,
            &mut || Ok(()),
        )
        .unwrap()
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn precise(path: &Path) -> bool {
    eligible(&super::super::identity(&fs::metadata(path).unwrap()))
}

#[test]
fn recursive_digest_reuse_preserves_canonical_content_and_empty_directory_metadata() {
    let directory = Directory::new();
    fs::create_dir_all(directory.0.join("nested/empty")).unwrap();
    directory.write("nested/data", &vec![7; 512 * 1024]);
    directory.write("empty-file", b"");
    let (first, cache, reused) = directory.cached(None, 64);
    assert!(!reused);
    let (second, current, reused) = directory.cached(Some(&cache), 64);
    assert_eq!(second.version, first.version);
    assert_eq!(second.version, directory.full().version);
    assert_eq!(second.inspected_entries, 4);
    assert_eq!(reused, precise(&directory.0.join("nested/data")));
    assert_eq!(current.retained_handles(), cache.retained_handles());
    assert!(!current.entries.contains_key("empty-file"));
    assert!(!current.entries.contains_key("nested/empty"));
    // Changing only structural metadata remains visible to the canonical ATP
    // root even while an unrelated content digest can be reused.
    fs::rename(
        directory.0.join("empty-file"),
        directory.0.join("another-empty-file"),
    )
    .unwrap();
    fs::create_dir(directory.0.join("empty-file")).unwrap();
    let (structural, _, _) = directory.cached(Some(&current), 64);
    assert_ne!(structural.version, first.version);
    assert_eq!(structural.version, directory.full().version);
}

#[test]
fn changed_descendant_rehashes_without_rereading_eligible_siblings() {
    let directory = Directory::new();
    fs::create_dir(directory.0.join("nested")).unwrap();
    directory.write("nested/changed", b"before");
    directory.write("nested/stable", &vec![4; 512 * 1024]);
    let (first, cache, _) = directory.cached(None, 64);
    let parent = super::super::identity(&fs::metadata(directory.0.join("nested")).unwrap());
    directory.write("nested/changed", b"after!");
    let current_parent = super::super::identity(&fs::metadata(directory.0.join("nested")).unwrap());
    assert!(parent == current_parent);
    let (current, _, reused) = directory.cached(Some(&cache), 64);
    assert_ne!(current.version, first.version);
    assert_eq!(current.version, directory.full().version);
    assert_eq!(reused, precise(&directory.0.join("nested/stable")));
}

#[test]
fn replacement_path_cannot_recycle_the_retained_file_identity() {
    let directory = Directory::new();
    let retired = Directory::new();
    directory.write("file", b"before");
    let (first, cache, _) = directory.cached(None, 64);
    fs::rename(directory.0.join("file"), retired.0.join("original")).unwrap();
    directory.write("file", b"after!");
    let (replacement, _, reused) = directory.cached(Some(&cache), 64);
    assert!(!reused);
    assert_ne!(replacement.version, first.version);
    assert_eq!(replacement.version, directory.full().version);
    if let Some(original) = cache.entries.get("file") {
        assert_eq!(
            original.file.metadata().unwrap().ino(),
            fs::metadata(retired.0.join("original")).unwrap().ino()
        );
        assert_ne!(
            original.file.metadata().unwrap().ino(),
            fs::metadata(directory.0.join("file")).unwrap().ino()
        );
    }
}

#[test]
fn cache_scope_requires_the_same_root_name_and_selected_kind() {
    let first = Directory::new();
    let second = Directory::new();
    first.write("file", b"first");
    second.write("file", b"other");
    let (_, cache, _) = first.cached(None, 64);
    let (other, _, reused) = second.cached(Some(&cache), 64);
    assert!(!reused);
    assert_eq!(other.version, second.full().version);
    let (_, _, reused) = snapshot_selected_cached(
        File::open(&first.0).unwrap(),
        "different",
        true,
        MAXIMUM_BYTES,
        MAXIMUM_NODES,
        None,
        64,
        Some(&cache),
        &mut || Ok(()),
    )
    .unwrap();
    assert!(!reused);
    let (_, file_cache, reused) = snapshot_selected_cached(
        File::open(first.0.join("file")).unwrap(),
        "selected",
        false,
        MAXIMUM_BYTES,
        0,
        None,
        1,
        Some(&cache),
        &mut || Ok(()),
    )
    .unwrap();
    assert!(!reused);
    assert!(file_cache.root.is_none());
    assert!(file_cache.retained_handles() <= 1);
}

#[test]
fn cache_handle_budget_counts_directory_roots_and_never_limits_current_enumeration() {
    let directory = Directory::new();
    for number in 0..64 {
        directory.write(&format!("file-{number:03}"), b"one");
    }
    let full = directory.full();
    for budget in [0, 1, 2, 7, 64, usize::MAX] {
        let (version, cache, reused) = directory.cached(None, budget);
        assert_eq!(version.version, full.version);
        assert_eq!(version.inspected_entries, 64);
        assert!(!reused);
        assert!(cache.retained_handles() <= budget.min(MAX_RETAINED_HANDLES));
        assert_eq!(cache.root.is_some(), !cache.entries.is_empty());
        if budget < 2 {
            assert_eq!(cache.retained_handles(), 0);
        }
        let (next, _, reused) = directory.cached(Some(&cache), budget);
        assert_eq!(next.version, full.version);
        assert_eq!(reused, !cache.entries.is_empty());
    }
}

#[test]
fn empty_and_coarse_timestamp_files_always_keep_the_content_probe() {
    let directory = Directory::new();
    directory.write("empty", b"");
    directory.write("coarse", b"payload");
    File::options()
        .write(true)
        .open(directory.0.join("coarse"))
        .unwrap()
        .set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(1_700_000_000)))
        .unwrap();
    let (_, cache, _) = directory.cached(None, 64);
    assert_eq!(cache.retained_handles(), 0);
    let (current, _, reused) = directory.cached(Some(&cache), 64);
    assert!(!reused);
    assert_eq!(current.version, directory.full().version);
}

#[test]
fn current_limits_and_paired_receiving_root_are_checked_before_reuse() {
    let directory = Directory::new();
    directory.write("file", b"contents");
    let (_, cache, _) = directory.cached(None, 64);
    for (bytes, nodes) in [(7, MAXIMUM_NODES), (MAXIMUM_BYTES, 0)] {
        assert!(matches!(
            snapshot_selected_cached(
                File::open(&directory.0).unwrap(),
                "selected",
                true,
                bytes,
                nodes,
                None,
                64,
                Some(&cache),
                &mut || Ok(()),
            ),
            Err(Error::Limits)
        ));
    }
    let other = Directory::new();
    let roots = crate::sync::SourceConfig::open(&other.0, 41)
        .unwrap()
        .root_guard();
    let receiving = crate::receive::DropDirectory::open(
        &directory.0,
        crate::receive::Limits {
            max_file_bytes: 1024,
            max_reserved_bytes: 1024,
            max_transfers: 1,
        },
    )
    .unwrap();
    roots.pair_destination(42, &receiving).unwrap();
    assert!(matches!(
        snapshot_selected_cached(
            File::open(&directory.0).unwrap(),
            "selected",
            true,
            MAXIMUM_BYTES,
            MAXIMUM_NODES,
            Some(&roots),
            64,
            Some(&cache),
            &mut || Ok(()),
        ),
        Err(Error::Source)
    ));
}

#[test]
fn cancellation_and_mutation_inside_reuse_checks_cannot_return_a_digest() {
    let directory = Directory::new();
    directory.write("file", b"before");
    let (_, cache, _) = directory.cached(None, 64);
    let selected = tree::Selection::new(
        File::open(&directory.0).unwrap(),
        "selected",
        true,
        MAXIMUM_BYTES,
        &mut || Ok(()),
    )
    .unwrap();
    if cache.entries.is_empty() {
        assert!(!precise(&directory.0.join("file")));
        return;
    }
    assert!(matches!(
        cache.digest(&selected.entries[0], &mut || Err(Error::Cancelled)),
        Err(Error::Cancelled)
    ));
    assert!(matches!(
        cache.digest(&selected.entries[0], &mut || {
            directory.write("file", b"changed length");
            Ok(())
        }),
        Err(Error::SourceChanged)
    ));
}
