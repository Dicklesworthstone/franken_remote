use super::*;
use std::{
    fs::{File, FileTimes},
    io::Write,
    time::{Duration, UNIX_EPOCH},
};

fn write(root: &Root, name: &str, contents: &[u8], revision: u64) {
    let mut file = File::create(root.0.join(name)).unwrap();
    file.write_all(contents).unwrap();
    let modified = UNIX_EPOCH + Duration::new(1_700_000_000 + revision, 123_456_789);
    file.set_times(FileTimes::new().set_modified(modified))
        .unwrap();
}

fn precise(root: &Root, name: &str) -> bool {
    let metadata = fs::metadata(root.0.join(name)).unwrap();
    (1..1_000_000_000).contains(&metadata.mtime_nsec())
        && (1..1_000_000_000).contains(&metadata.ctime_nsec())
}

fn age(round: &PreparedRound) -> u8 {
    round.cache.recursive.snapshot.as_ref().unwrap().reuses
}

fn scan(root: &Root, ledger: &BTreeMap<String, String>, cache: ScanCache) -> PreparedRound {
    prepare_with_roots(
        root.descriptor().as_fd(),
        SyncLimits::default(),
        ledger,
        None,
        None,
        cache,
        &mut || Ok(()),
    )
    .unwrap()
}

#[test]
fn idle_rounds_reuse_descendants_and_periodically_verify_all_bytes() {
    let root = Root::new();
    fs::create_dir_all(root.0.join("project/nested/empty")).unwrap();
    write(
        &root,
        "project/nested/large",
        &vec![0x5a; 4 * 1024 * 1024],
        0,
    );
    let fd = root.descriptor();
    let mut full_checks = 0;
    let first = prepare_with_roots(
        fd.as_fd(),
        SyncLimits::default(),
        &BTreeMap::new(),
        None,
        None,
        ScanCache::default(),
        &mut || {
            full_checks += 1;
            Ok(())
        },
    )
    .unwrap();
    let delivered = ledger(&first);
    let mut cache = first.cache;
    let eligible = precise(&root, "project/nested/large");
    let mut cached_checks = 0;
    for attempt in 1..=MAX_REUSES + 1 {
        let mut checks = 0;
        let current = prepare_with_roots(
            fd.as_fd(),
            SyncLimits::default(),
            &delivered,
            None,
            None,
            cache,
            &mut || {
                checks += 1;
                Ok(())
            },
        )
        .unwrap();
        assert!(current.versions.is_empty());
        assert!(current.selection.is_empty());
        assert_eq!(current.bytes, 0);
        if eligible && attempt <= MAX_REUSES {
            assert_eq!(age(&current), attempt);
            assert!(checks > 0 && full_checks > checks * 3);
            cached_checks = checks;
        } else {
            assert_eq!(age(&current), 0);
            if eligible {
                assert!(checks > cached_checks * 3);
            }
        }
        cache = current.cache;
    }
}

#[test]
fn descendant_edits_match_full_atp_versions_without_refreshing_sibling_age() {
    let root = Root::new();
    fs::create_dir_all(root.0.join("project/nested")).unwrap();
    write(&root, "project/nested/large", &vec![0x3c; 512 * 1024], 0);
    write(&root, "project/nested/small", b"first", 0);
    let first = scan(&root, &BTreeMap::new(), ScanCache::default());
    let delivered = ledger(&first);
    let mut cache = first.cache;
    let eligible = precise(&root, "project/nested/large");
    for revision in 1..=MAX_REUSES + 1 {
        let parent_before = source::identity(&fs::metadata(root.0.join("project")).unwrap());
        write(
            &root,
            "project/nested/small",
            format!("revision-{revision}").as_bytes(),
            u64::from(revision),
        );
        let parent_after = source::identity(&fs::metadata(root.0.join("project")).unwrap());
        assert!(parent_before == parent_after);
        let current = scan(&root, &delivered, cache);
        let canonical = scan(&root, &delivered, ScanCache::default());
        assert_eq!(ledger(&current), ledger(&canonical));
        assert_eq!(current.bytes, canonical.bytes);
        assert_ne!(ledger(&current), delivered);
        assert_eq!(current.versions.len(), 1);
        assert_eq!(
            age(&current),
            if eligible && revision <= MAX_REUSES {
                revision
            } else {
                0
            }
        );
        cache = current.cache;
    }
}

#[test]
fn cached_structure_is_rebuilt_for_renames_empty_kinds_and_new_entries() {
    let root = Root::new();
    let retired = Root::new();
    fs::create_dir_all(root.0.join("project/empty-directory")).unwrap();
    write(&root, "project/stable", b"unchanged", 0);
    write(&root, "project/empty-file", b"", 0);
    write(&root, "project/old-name", b"renamed", 0);
    let first = scan(&root, &BTreeMap::new(), ScanCache::default());
    let delivered = ledger(&first);
    fs::rename(
        root.0.join("project/old-name"),
        root.0.join("project/new-name"),
    )
    .unwrap();
    fs::rename(
        root.0.join("project/empty-file"),
        retired.0.join("old-file"),
    )
    .unwrap();
    fs::create_dir(root.0.join("project/empty-file")).unwrap();
    write(&root, "project/new-file", b"new contents", 1);
    let current = scan(&root, &delivered, first.cache);
    let canonical = scan(&root, &delivered, ScanCache::default());
    assert_eq!(ledger(&current), ledger(&canonical));
    assert_eq!(current.bytes, canonical.bytes);
    assert_eq!(current.versions.len(), 1);
    assert_ne!(current.versions[0].hash, delivered["project"]);
}

#[test]
fn descriptor_cache_is_bounded_across_all_top_level_trees_and_pages() {
    let root = Root::new();
    for index in 0..40 {
        let name = format!("project-{index:02}");
        fs::create_dir(root.0.join(&name)).unwrap();
        write(&root, &format!("{name}/file"), b"contents", 0);
    }
    let first = scan(&root, &BTreeMap::new(), ScanCache::default());
    let delivered = ledger(&first);
    assert_eq!(first.versions.len(), 32);
    let handles = retained_handles(&first.cache.recursive.snapshot.as_ref().unwrap().sources);
    assert!(handles < MAX_CACHED_HANDLES);
    let next = prepare_with_roots(
        root.descriptor().as_fd(),
        SyncLimits::default(),
        &delivered,
        Some("project-31"),
        None,
        first.cache,
        &mut || Ok(()),
    )
    .unwrap();
    assert_eq!(next.versions.len(), 8);
    assert_eq!(next.versions[0].name, "project-32");
    assert_eq!(next.bytes, 8 * 8);
    let canonical = scan(&root, &delivered, ScanCache::default());
    assert_eq!(ledger(&next), ledger(&canonical));
}

#[test]
fn cache_cannot_hide_unsafe_replacement_or_narrower_limits() {
    let root = Root::new();
    let outside = Root::new();
    fs::create_dir(root.0.join("project")).unwrap();
    write(&root, "project/file", b"original", 0);
    let first = scan(&root, &BTreeMap::new(), ScanCache::default());
    let narrowed = SyncLimits {
        max_file_bytes: 7,
        max_total_bytes: 7,
        ..SyncLimits::default()
    };
    assert!(
        prepare_with_roots(
            root.descriptor().as_fd(),
            narrowed,
            &BTreeMap::new(),
            None,
            None,
            first.cache,
            &mut || Ok(()),
        )
        .is_err()
    );
    let first = scan(&root, &BTreeMap::new(), ScanCache::default());
    fs::rename(root.0.join("project/file"), outside.0.join("original")).unwrap();
    symlink(outside.0.join("original"), root.0.join("project/file")).unwrap();
    assert!(
        prepare_with_roots(
            root.descriptor().as_fd(),
            SyncLimits::default(),
            &BTreeMap::new(),
            None,
            None,
            first.cache,
            &mut || Ok(()),
        )
        .is_err()
    );
    assert_eq!(fs::read(outside.0.join("original")).unwrap(), b"original");
}

#[test]
fn another_root_and_cancelled_original_scan_cannot_reuse_digest_authority() {
    let first_root = Root::new();
    let second_root = Root::new();
    write(&first_root, "document", b"first", 0);
    write(&second_root, "document", b"other", 0);
    let first = scan(&first_root, &BTreeMap::new(), ScanCache::default());
    let second = scan(&second_root, &BTreeMap::new(), first.cache);
    let canonical = scan(&second_root, &BTreeMap::new(), ScanCache::default());
    assert_eq!(age(&second), 0);
    assert_eq!(ledger(&second), ledger(&canonical));
    let mut checks = 0;
    let result = prepare_with_roots(
        second_root.descriptor().as_fd(),
        SyncLimits::default(),
        &BTreeMap::new(),
        None,
        None,
        second.cache,
        &mut || {
            checks += 1;
            if checks == 5 {
                Err(SyncError::AuthorityRevoked)
            } else {
                Ok(())
            }
        },
    );
    assert!(matches!(
        result,
        Err(LiveError::Source(SyncError::AuthorityRevoked))
    ));
    assert_eq!(checks, 5);
}
