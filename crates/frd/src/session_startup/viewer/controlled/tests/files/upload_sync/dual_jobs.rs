//! Both standing directions share the production control session, TLS/UDP and
//! ATP workers. The selected roots, job identities and receipts stay independent.
use super::*;
use crate::native_files::ReceiveControl;
use fr_files::sync::JobStatus;
use fr_wire::sync_job_state::JobMode;

struct Folders {
    upload_source: Disk,
    download_source: Disk,
    upload_destination: Disk,
    download_destination: Disk,
}

impl Folders {
    fn new() -> Self {
        Self {
            upload_source: Disk::new(),
            download_source: Disk::new(),
            upload_destination: Disk::new(),
            download_destination: Disk::new(),
        }
    }

    fn install(&self, state: &mut Fixture, download_first: bool) -> ReceiveControl {
        let mut upload = Some(
            SourceConfig::open(&self.upload_source.0, 41)
                .unwrap()
                .with_scan_interval(Duration::from_millis(100))
                .unwrap(),
        );
        let mut download = Some(
            SourceConfig::open(&self.download_source.0, 42)
                .unwrap()
                .with_scan_interval(Duration::from_millis(100))
                .unwrap(),
        );
        let receive = ReceiveControl::new();
        for is_download in [download_first, !download_first] {
            let mut channel_request = request(state);
            channel_request.binding.parent.id = state.host.next_channel_binding().unwrap();
            channel_request.ticket = Ticket(800 + u128::from(channel_request.binding.parent.id));
            if is_download {
                state
                    .viewer
                    .expect_file_download_with_sync(
                        destination(&self.download_destination),
                        receive.clone(),
                        Some((42, JobMode::Flat)),
                        Duration::from_secs(2),
                    )
                    .unwrap();
                state
                    .host
                    .offer_folder_sync(channel_request, download.take().unwrap())
                    .unwrap();
            } else {
                state
                    .viewer
                    .expect_folder_upload_source(
                        &mut upload,
                        SendControl::new(),
                        Duration::from_secs(2),
                    )
                    .unwrap();
                state
                    .host
                    .offer_folder_upload(channel_request, destination(&self.upload_destination), 41)
                    .unwrap();
            }
        }
        assert!(upload.is_none() && download.is_none());
        assert!(state.viewer.file_send_negotiating() && state.viewer.file_receive_negotiating());
        assert!(state.host.file_receive_negotiating() && state.host.file_send_negotiating());
        receive
    }
}

// Upload source/receiver, followed by download source/receiver.
fn statuses(state: &Fixture) -> [[Option<JobStatus>; 2]; 2] {
    [
        [
            state.viewer.file_upload_sync_status(),
            state.host.file_upload_sync_status(),
        ],
        [
            state.host.file_sync_status(),
            state.viewer.file_sync_status(),
        ],
    ]
}

fn assert_identity(status: JobStatus, download: bool) {
    let (id, direction) = if download {
        (42, SyncDirection::HostToController)
    } else {
        (41, SyncDirection::ControllerToHost)
    };
    assert_eq!(status.state.job_id, id);
    assert_eq!(status.state.sync_direction, direction);
}

async fn settled(
    state: &mut Fixture,
    c: &Cx,
    h: &Cx,
    expected: [(u32, u64); 2],
    n: &mut u128,
    t: &mut u128,
) {
    let until = now(c).unwrap() + 5_000_000;
    loop {
        assert!(
            now(c).unwrap() < until,
            "dual jobs stalled: {:?}",
            statuses(state)
        );
        drive(state, c, h, n, t).await;
        // A previous file's receipt must never describe an active successor.
        for (current, result) in [
            (state.viewer.file_progress(), state.viewer.file_result()),
            (
                state.host.file_send_progress(),
                state.host.file_send_result(),
            ),
        ] {
            if let (Some(current), Some(result)) = (current, result) {
                assert_eq!(current.id, result.id);
            }
        }
        let mut ready = state.viewer.pending_actions() == 0;
        for (direction, pair) in statuses(state).into_iter().enumerate() {
            let (publications, rounds) = expected[direction];
            for status in pair {
                let Some(status) = status else {
                    ready = false;
                    continue;
                };
                assert_identity(status, direction == 1);
                assert_eq!(status.failure, None, "{status:?}");
                assert!(status.confirmed_publications <= publications, "{status:?}");
                ready &= status.confirmed_publications == publications
                    && status.rounds_settled >= rounds;
            }
        }
        if ready {
            return;
        }
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn opposite_standing_jobs_keep_receipts_and_never_replay_destination_edits() {
    for download_first in [false, true] {
        run(|c, h| async move {
            let cleanup = Cx::current().unwrap();
            let mut state =
                Box::pin(setup_upload(&c, &h, ClipboardMode::FolderSyncJobsDuplex)).await;
            let folders = Folders::new();
            let upload = vec![0x47; 120_007];
            let download = vec![0x93; 190_019];
            fs::write(folders.upload_source.0.join("document"), &upload).unwrap();
            fs::write(folders.download_source.0.join("document"), &download).unwrap();
            fs::write(folders.upload_source.0.join("empty"), []).unwrap();
            fs::write(folders.download_source.0.join("empty"), []).unwrap();
            let receive = folders.install(&mut state, download_first);
            let lease = state.viewer.input.binding().lease;
            let connection = state.viewer.session.transport.binding();
            let driver = state.driver.take().unwrap();
            let ((), done) = Box::pin(support::both(
                async {
                    let (mut n, mut t) = (80_000, 90_000);
                    let _ = state.viewer.action(key(true)).unwrap();
                    settled(&mut state, &c, &h, [(2, 1), (2, 1)], &mut n, &mut t).await;
                    assert_eq!(
                        fs::read(folders.upload_destination.0.join("document")).unwrap(),
                        upload
                    );
                    assert_eq!(
                        fs::read(folders.download_destination.0.join("document")).unwrap(),
                        download
                    );
                    let original_receipts = receive.status().results;
                    assert_eq!(original_receipts.len(), 2);
                    assert_eq!(
                        original_receipts.iter().map(|r| r.id).collect::<Vec<_>>(),
                        [1, 2]
                    );
                    assert_eq!(state.viewer.file_result().unwrap().id, 2);
                    assert_eq!(state.host.file_send_result().unwrap().id, 2);

                    for destination in [&folders.upload_destination, &folders.download_destination]
                    {
                        fs::write(
                            destination.0.join("document"),
                            b"independent destination edit",
                        )
                        .unwrap();
                        fs::remove_file(destination.0.join("empty")).unwrap();
                    }
                    fs::write(
                        folders.upload_source.0.join("added"),
                        b"controller addition",
                    )
                    .unwrap();
                    fs::write(folders.download_source.0.join("added"), b"host addition").unwrap();
                    let rounds = statuses(&state).map(|pair| pair[0].unwrap().rounds_settled + 1);
                    let _ = state.viewer.action(key(false)).unwrap();
                    settled(
                        &mut state,
                        &c,
                        &h,
                        [(3, rounds[0]), (3, rounds[1])],
                        &mut n,
                        &mut t,
                    )
                    .await;
                    assert_eq!(
                        fs::read(folders.upload_destination.0.join("added")).unwrap(),
                        b"controller addition"
                    );
                    assert_eq!(
                        fs::read(folders.download_destination.0.join("added")).unwrap(),
                        b"host addition"
                    );
                    let received = receive.status().results;
                    assert_eq!(received.len(), 3);
                    assert_eq!(&received[..2], original_receipts.as_slice());
                    assert_eq!(received[2].id, 3);
                    assert_eq!(
                        state.viewer.file_result().unwrap().outcome,
                        Outcome::HostPublished {
                            bytes: 19,
                            publication: Publication::Durable,
                        }
                    );
                    assert_eq!(
                        state.host.file_send_result().unwrap().outcome,
                        Outcome::ControllerPublished {
                            bytes: 13,
                            publication: Publication::Durable,
                        }
                    );

                    let final_upload = state.viewer.file_result();
                    let final_download = state.host.file_send_result();
                    // Two further source scans must retain the original version
                    // ledgers while both destination directories differ locally.
                    let rounds = statuses(&state).map(|pair| pair[0].unwrap().rounds_settled + 2);
                    settled(
                        &mut state,
                        &c,
                        &h,
                        [(3, rounds[0]), (3, rounds[1])],
                        &mut n,
                        &mut t,
                    )
                    .await;
                    for destination in [&folders.upload_destination, &folders.download_destination]
                    {
                        assert_eq!(
                            fs::read(destination.0.join("document")).unwrap(),
                            b"independent destination edit"
                        );
                        assert!(!destination.0.join("empty").exists());
                        assert_eq!(fs::read_dir(&destination.0).unwrap().count(), 2);
                    }
                    assert_eq!(
                        fs::read(folders.upload_source.0.join("document")).unwrap(),
                        upload
                    );
                    assert_eq!(
                        fs::read(folders.download_source.0.join("document")).unwrap(),
                        download
                    );
                    assert_eq!(receive.status().results, received);
                    assert_eq!(state.viewer.input.binding().lease, lease);
                    assert!(state.viewer.session.transport.is_bound_to(&connection));
                    assert_eq!(state.effects.lock().unwrap().keys, [true, false]);
                    assert!(!state.viewer.is_closed() && !state.host.control().is_stopped());
                    super::super::download::retire(&mut state, &cleanup).await;
                    for (direction, pair) in statuses(&state).into_iter().enumerate() {
                        for status in pair {
                            let status = status.expect("original job status survives cleanup");
                            assert_identity(status, direction == 1);
                            assert_eq!(status.confirmed_publications, 3);
                            assert!(status.cleanup_complete);
                        }
                    }
                    assert_eq!(receive.status().results, received);
                    assert_eq!(receive.status().cleanup, Some(Ok(())));
                    assert_eq!(state.viewer.file_result(), final_upload);
                    assert_eq!(state.host.file_send_result(), final_download);
                    assert!(state.viewer.file_cleanup_finished());
                },
                driver,
            ))
            .await;
            assert!(done.handoff_safe());
            assert!(!state.seat.is_occupied());
        });
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn cancelling_either_standing_job_preserves_the_other_job_and_input() {
    for cancel_upload in [false, true] {
        run(|c, h| async move {
            let cleanup = Cx::current().unwrap();
            let mut state =
                Box::pin(setup_upload(&c, &h, ClipboardMode::FolderSyncJobsDuplex)).await;
            let folders = Folders::new();
            fs::write(folders.upload_source.0.join("first"), b"controller first").unwrap();
            fs::write(folders.download_source.0.join("first"), b"host first").unwrap();
            let receive = folders.install(&mut state, cancel_upload);
            let lease = state.viewer.input.binding().lease;
            let driver = state.driver.take().unwrap();
            let ((), done) = Box::pin(support::both(
                async {
                    let (mut n, mut t) = (80_000, 90_000);
                    let _ = state.viewer.action(key(true)).unwrap();
                    settled(&mut state, &c, &h, [(1, 1), (1, 1)], &mut n, &mut t).await;
                    let first_receipt = receive.status().results[0];
                    let (stopped_source, active_source, stopped_destination, active_destination) =
                        if cancel_upload {
                            state.viewer.cancel_file_send().unwrap();
                            (
                                &folders.upload_source,
                                &folders.download_source,
                                &folders.upload_destination,
                                &folders.download_destination,
                            )
                        } else {
                            assert!(receive.cancel());
                            (
                                &folders.download_source,
                                &folders.upload_source,
                                &folders.download_destination,
                                &folders.upload_destination,
                            )
                        };
                    fs::write(
                        stopped_source.0.join("second"),
                        b"cancelled source addition",
                    )
                    .unwrap();
                    fs::write(
                        active_source.0.join("second"),
                        b"independent active addition",
                    )
                    .unwrap();
                    let _ = state.viewer.action(key(false)).unwrap();
                    let active_direction = usize::from(cancel_upload);
                    let stopped_direction = usize::from(!cancel_upload);
                    let until = now(&c).unwrap() + 5_000_000;
                    loop {
                        assert!(
                            now(&c).unwrap() < until,
                            "independent cancellation stalled: {:?}",
                            statuses(&state)
                        );
                        drive(&mut state, &c, &h, &mut n, &mut t).await;
                        let active = statuses(&state)[active_direction];
                        for status in active.into_iter().flatten() {
                            assert_identity(status, cancel_upload);
                            assert_eq!(status.failure, None, "{status:?}");
                        }
                        let cleaned = if cancel_upload {
                            state.viewer.try_finish_file_send_cleanup() == Some(Ok(()))
                                && state.host.file_receive_cleanup()
                                    == crate::session_startup::FileReceiveCleanup::Finished(Ok(()))
                        } else {
                            state.viewer.try_finish_file_receive_cleanup() == Some(Ok(()))
                                && state.host.try_finish_download_cleanup() == Some(Ok(()))
                        };
                        if cleaned
                            && state.viewer.pending_actions() == 0
                            && active.into_iter().all(|status| {
                                status.is_some_and(|status| {
                                    status.confirmed_publications == 2 && status.rounds_settled >= 2
                                })
                            })
                        {
                            break;
                        }
                    }
                    assert_eq!(
                        fs::read(active_destination.0.join("second")).unwrap(),
                        b"independent active addition"
                    );
                    assert!(!stopped_destination.0.join("second").exists());
                    let stopped = statuses(&state)[stopped_direction];
                    for status in stopped.into_iter().flatten() {
                        assert_identity(status, !cancel_upload);
                        assert_eq!(status.confirmed_publications, 1);
                        assert!(status.cleanup_complete);
                    }
                    assert_eq!(receive.status().results[0], first_receipt);
                    assert_eq!(
                        receive.status().results.len(),
                        if cancel_upload { 2 } else { 1 }
                    );
                    assert_eq!(state.viewer.input.binding().lease, lease);
                    assert_eq!(state.effects.lock().unwrap().keys, [true, false]);
                    assert!(!state.viewer.is_closed() && !state.host.control().is_stopped());
                    super::super::download::retire(&mut state, &cleanup).await;
                    for pair in statuses(&state) {
                        assert!(
                            pair.into_iter()
                                .all(|status| status.is_some_and(|s| s.cleanup_complete))
                        );
                    }
                    assert_eq!(receive.status().results[0], first_receipt);
                },
                driver,
            ))
            .await;
            assert!(done.handoff_safe());
            assert!(!state.seat.is_occupied());
        });
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn upload_destination_limit_leaves_the_download_job_and_original_control_usable() {
    run(|c, h| async move {
        let cleanup = Cx::current().unwrap();
        let mut state = Box::pin(setup_upload(&c, &h, ClipboardMode::FolderSyncJobsDuplex)).await;
        let folders = Folders::new();
        // The source accepts this ordinary file. The independently selected
        // host destination has the fixture's 2,000,000-byte per-file limit.
        fs::write(
            folders.upload_source.0.join("too-large"),
            vec![0x71; 2_000_001],
        )
        .unwrap();
        fs::write(folders.download_source.0.join("first"), b"host first").unwrap();
        let receive = folders.install(&mut state, false);
        let lease = state.viewer.input.binding().lease;
        let driver = state.driver.take().unwrap();
        let ((), done) = Box::pin(support::both(
            async {
                let (mut n, mut t) = (80_000, 90_000);
                let _ = state.viewer.action(key(true)).unwrap();
                let until = now(&c).unwrap() + 5_000_000;
                loop {
                    assert!(
                        now(&c).unwrap() < until,
                        "independent quota refusal stalled: {:?}",
                        statuses(&state)
                    );
                    drive(&mut state, &c, &h, &mut n, &mut t).await;
                    let download = statuses(&state)[1];
                    for status in download.into_iter().flatten() {
                        assert_identity(status, true);
                        assert_eq!(status.failure, None, "{status:?}");
                    }
                    if state
                        .viewer
                        .file_upload_sync_status()
                        .is_some_and(|s| s.failure.is_some())
                        && state.viewer.try_finish_file_send_cleanup() == Some(Ok(()))
                        && state.host.file_receive_cleanup()
                            == crate::session_startup::FileReceiveCleanup::Finished(Ok(()))
                        && download.into_iter().all(|s| {
                            s.is_some_and(|s| {
                                s.confirmed_publications == 1 && s.rounds_settled >= 1
                            })
                        })
                        && state.viewer.pending_actions() == 0
                    {
                        break;
                    }
                }
                assert_eq!(
                    fs::read_dir(&folders.upload_destination.0).unwrap().count(),
                    0
                );
                for status in statuses(&state)[0].into_iter().flatten() {
                    assert_identity(status, false);
                    assert_eq!(status.confirmed_publications, 0);
                    assert!(status.cleanup_complete);
                }
                let failed_upload = state.viewer.file_result().unwrap();
                assert_eq!(
                    failed_upload.outcome,
                    Outcome::HostRefused(fr_wire::files::Reason::Resource)
                );
                let first_download = receive.status().results[0];
                fs::write(
                    folders.download_source.0.join("second"),
                    b"host after upload refusal",
                )
                .unwrap();
                let _ = state.viewer.action(key(false)).unwrap();
                let until = now(&c).unwrap() + 5_000_000;
                loop {
                    assert!(
                        now(&c).unwrap() < until,
                        "download successor stalled after upload refusal"
                    );
                    drive(&mut state, &c, &h, &mut n, &mut t).await;
                    let download = statuses(&state)[1];
                    for status in download.into_iter().flatten() {
                        assert_identity(status, true);
                        assert_eq!(status.failure, None, "{status:?}");
                    }
                    if download.into_iter().all(|s| {
                        s.is_some_and(|s| s.confirmed_publications == 2 && s.rounds_settled >= 2)
                    }) && state.viewer.pending_actions() == 0
                    {
                        break;
                    }
                }
                assert_eq!(
                    fs::read(folders.download_destination.0.join("second")).unwrap(),
                    b"host after upload refusal"
                );
                assert_eq!(state.viewer.file_result(), Some(failed_upload));
                assert_eq!(receive.status().results.len(), 2);
                assert_eq!(receive.status().results[0], first_download);
                assert_eq!(state.viewer.input.binding().lease, lease);
                assert_eq!(state.effects.lock().unwrap().keys, [true, false]);
                assert!(!state.viewer.is_closed() && !state.host.control().is_stopped());
                super::super::download::retire(&mut state, &cleanup).await;
                assert_eq!(state.viewer.file_result(), Some(failed_upload));
                assert_eq!(receive.status().results[0], first_download);
                for pair in statuses(&state) {
                    assert!(
                        pair.into_iter()
                            .all(|status| status.is_some_and(|s| s.cleanup_complete))
                    );
                }
            },
            driver,
        ))
        .await;
        assert!(done.handoff_safe());
        assert!(!state.seat.is_occupied());
    });
}
