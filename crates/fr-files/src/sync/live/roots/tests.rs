use super::*;
use crate::receive::Limits;
use std::{
    fs,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

fn fixture() -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    loop {
        let path = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "fr-standing-roots-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        match fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => return path,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => panic!("create root fixture: {error}"),
        }
    }
}

fn directory(path: &Path) -> DropDirectory {
    fs::DirBuilder::new().mode(0o700).create(path).unwrap();
    opened(path)
}

fn opened(path: &Path) -> DropDirectory {
    DropDirectory::open(
        path,
        Limits {
            max_file_bytes: 1024,
            max_reserved_bytes: 1024,
            max_transfers: 1,
        },
    )
    .unwrap()
}

#[test]
fn equal_and_nested_roots_are_refused_in_both_directions() {
    let base = fixture();
    let parent = directory(&base.join("parent"));
    let child = directory(&base.join("parent/child"));
    let parent_source = SourceRoot::new(41, parent.clone());
    let child_source = SourceRoot::new(41, child.clone());
    for (source, destination) in [
        (&parent_source, &parent),
        (&parent_source, &child),
        (&child_source, &parent),
    ] {
        assert_eq!(
            source.check_destination(42, destination),
            Err(LiveError::Source(SyncError::InvalidRoot))
        );
    }
    assert_eq!(
        parent_source.check_destination(42, &opened(&base.join("parent"))),
        Err(LiveError::Source(SyncError::InvalidRoot))
    );
}

#[test]
fn sibling_roots_with_common_textual_prefix_keep_distinct_job_identities() {
    let base = fixture();
    let source = SourceRoot::new(41, directory(&base.join("source")));
    let destination = directory(&base.join("source-copy"));
    assert_eq!(
        source.check_destination(41, &destination),
        Err(LiveError::InvalidConfig)
    );
    assert_eq!(
        source.check_destination(0, &destination),
        Err(LiveError::InvalidConfig)
    );
    source.check_destination(42, &destination).unwrap();
    source.pair_destination(42, &destination).unwrap();
    source.pair_destination(42, &destination.clone()).unwrap();
    source.check().unwrap();
}

#[test]
fn pathname_replacement_never_rebinds_the_original_destination() {
    let base = fixture();
    let source = SourceRoot::new(41, directory(&base.join("source")));
    let destination = directory(&base.join("destination"));
    source.pair_destination(42, &destination).unwrap();
    fs::rename(base.join("destination"), base.join("original-destination")).unwrap();
    let replacement = directory(&base.join("destination"));
    source.check().unwrap();
    source.pair_destination(42, &destination).unwrap();
    assert_eq!(
        source.pair_destination(42, &replacement),
        Err(LiveError::InvalidConfig)
    );
    assert_eq!(
        source.pair_destination(43, &destination),
        Err(LiveError::InvalidConfig)
    );
}

#[test]
fn existing_worker_guard_observes_a_later_pair_and_root_reparenting() {
    for source_is_parent in [false, true] {
        let base = fixture();
        let source = SourceRoot::new(41, directory(&base.join("source")));
        let worker_guard = source.clone();
        let destination = directory(&base.join("destination"));
        worker_guard.check().unwrap();
        source.pair_destination(42, &destination).unwrap();
        worker_guard.check().unwrap();
        if source_is_parent {
            fs::rename(base.join("destination"), base.join("source/received")).unwrap();
        } else {
            fs::rename(base.join("source"), base.join("destination/outgoing")).unwrap();
        }
        assert_eq!(worker_guard.check(), Err(SyncError::InvalidRoot));
    }
}

#[test]
fn replacing_the_source_path_does_not_hide_overlap_of_its_pinned_root() {
    let base = fixture();
    let source = SourceRoot::new(41, directory(&base.join("source")));
    let destination = directory(&base.join("destination"));
    source.pair_destination(42, &destination).unwrap();
    fs::rename(base.join("source"), base.join("original-source")).unwrap();
    let _replacement = directory(&base.join("source"));
    source.check().unwrap();
    fs::rename(
        base.join("destination"),
        base.join("original-source/received"),
    )
    .unwrap();
    assert_eq!(source.check(), Err(SyncError::InvalidRoot));
}

#[test]
fn recursive_directory_checks_refuse_an_alias_of_the_paired_receiver() {
    let base = fixture();
    let source = SourceRoot::new(41, directory(&base.join("source")));
    let destination = directory(&base.join("destination"));
    source.pair_destination(42, &destination).unwrap();
    source
        .check_directory(&fs::File::open(base.join("source")).unwrap())
        .unwrap();
    assert_eq!(
        source.check_directory(&fs::File::open(base.join("destination")).unwrap()),
        Err(SyncError::InvalidRoot)
    );
    fs::rename(base.join("destination"), base.join("alias")).unwrap();
    assert_eq!(
        source.check_directory(&fs::File::open(base.join("alias")).unwrap()),
        Err(SyncError::InvalidRoot)
    );
}
