//! Terminal disk observations retain their original cause and effect counts
//! while the existing receiver drains its bounded native reply.
use super::*;
use std::{
    fs,
    os::unix::fs::DirBuilderExt,
    sync::atomic::{AtomicU64, Ordering},
};

fn receiving() -> ControllerJob {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let root = loop {
        let path = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "fr-folder-terminal-owner-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        match fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => break path,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => panic!("create terminal owner fixture: {error}"),
        }
    };
    let directory = DropDirectory::open(
        &root,
        crate::receive::Limits {
            max_file_bytes: 1024,
            max_reserved_bytes: 1024,
            max_transfers: 1,
        },
    )
    .unwrap()
    .with_conflict_policy(ConflictPolicy::KeepBoth);
    let mut job = ControllerJob::new(41, directory).unwrap();
    job.phase = Phase::Files;
    job.entries = 1;
    job.bytes = 8;
    job.status.state.phase = SyncPhase::Transferring;
    job.status.state.entries_total = 1;
    job.status.state.bytes_total = 8;
    job.status.state.manifest_revision = 1;
    job
}

#[test]
fn worker_terminal_outcomes_keep_the_first_error_through_repeated_observation() {
    for (outcome, failure) in [
        (
            Err(worker::Error::Session(crate::session::Error::Storage(
                crate::receive::Error::Quota,
            ))),
            LiveError::Worker,
        ),
        (
            Err(worker::Error::UnknownEffect),
            LiveError::PublicationUnknown,
        ),
        (Err(worker::Error::Panicked), LiveError::PublicationUnknown),
        (Ok(Completion::Cancelled), LiveError::Cancelled),
    ] {
        let mut job = receiving();
        let receipt = ResultReceipt { id: 1, outcome };
        assert_eq!(job.observe(Some(receipt)), Ok(()));
        assert!(job.phase == Phase::Draining(failure));
        assert_eq!(job.status().failure, Some(failure));
        assert_eq!(job.status().confirmed_publications, 0);
        assert_eq!(job.status().rounds_settled, 0);
        for _ in 0..3 {
            assert_eq!(job.observe(Some(receipt)), Ok(()));
            assert!(job.phase == Phase::Draining(failure));
            assert_eq!(job.status().failure, Some(failure));
        }
        job.stop();
        assert_eq!(job.status().failure, Some(failure));
        assert_eq!(job.status().confirmed_publications, 0);
    }
}

#[test]
fn unconfirmed_durability_preserves_publication_and_original_failure_while_draining() {
    let mut job = receiving();
    job.active = Some((1, 8));
    let receipt = ResultReceipt {
        id: 1,
        outcome: Ok(Completion::Published(crate::session::Receipt {
            id: 1,
            bytes: 8,
            publication: Publication::DurabilityUnknown,
        })),
    };
    for _ in 0..3 {
        assert_eq!(job.observe(Some(receipt)), Ok(()));
        assert!(job.phase == Phase::Draining(LiveError::DurabilityUnknown));
        assert_eq!(job.status().failure, Some(LiveError::DurabilityUnknown));
        assert_eq!(job.status().confirmed_publications, 1);
        assert_eq!(job.status().state.entries_completed, 1);
        assert_eq!(job.status().state.bytes_completed, 8);
        assert_eq!(job.status().rounds_settled, 0);
    }
    job.stop();
    assert_eq!(job.status().failure, Some(LiveError::DurabilityUnknown));
    assert_eq!(job.status().confirmed_publications, 1);
}

#[test]
fn a_terminal_publication_accounting_error_still_drains_the_actual_receipt() {
    let mut job = receiving();
    job.active = Some((1, 8));
    job.status.confirmed_publications = u32::MAX;
    let receipt = ResultReceipt {
        id: 1,
        outcome: Ok(Completion::Published(crate::session::Receipt {
            id: 1,
            bytes: 8,
            publication: Publication::Durable,
        })),
    };
    assert_eq!(job.observe(Some(receipt)), Ok(()));
    assert!(job.phase == Phase::Draining(LiveError::Resource));
    assert_eq!(job.status().failure, Some(LiveError::Resource));
    assert_eq!(job.status().confirmed_publications, u32::MAX);
    assert_eq!(job.last_published, 1);
    assert_eq!(job.observe(Some(receipt)), Ok(()));
    assert_eq!(job.status().failure, Some(LiveError::Resource));
}

#[test]
fn invalid_nonterminal_progress_remains_an_immediate_protocol_failure() {
    let mut job = receiving();
    job.entries = 0;
    let progress = crate::session::Progress {
        id: 1,
        staged_bytes: 0,
        total_bytes: 8,
    };
    assert_eq!(
        job.observe(Some(ResultReceipt {
            id: 1,
            outcome: Ok(Completion::Begun(progress)),
        })),
        Err(LiveError::Resource)
    );
    assert!(job.phase == Phase::Files);
    assert_eq!(
        job.observe(Some(ResultReceipt {
            id: 1,
            outcome: Ok(Completion::Written(progress)),
        })),
        Err(LiveError::WrongPhase)
    );
    assert!(job.phase == Phase::Files);
    assert_eq!(job.status().confirmed_publications, 0);
}
