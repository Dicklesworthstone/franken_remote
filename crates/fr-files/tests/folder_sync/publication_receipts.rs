//! Actual durable publications consume a source version in their own direction,
//! including a plain-name publication retained in a later failed round.
use super::*;
use fr_files::{
    receive::Publication,
    sync::{SyncRoundFailure, SyncRoundOutcome},
};

struct Round {
    host_dir: TempSyncDir,
    controller_dir: TempSyncDir,
    host: DropDirectory,
    controller: DropDirectory,
    config: SyncJobConfig,
}

impl Round {
    fn new(direction: SyncDirection) -> Self {
        let host_dir = TempSyncDir::new("publication-host");
        let controller_dir = TempSyncDir::new("publication-controller");
        let host = open_drop(host_dir.path(), 1024, 4096);
        let controller = open_drop(controller_dir.path(), 1024, 4096);
        Self {
            host_dir,
            controller_dir,
            host,
            controller,
            config: SyncJobConfig {
                job_id: 91,
                direction,
                conflict_policy: WireConflictPolicy::KeepBoth,
                limits: SyncLimits::default(),
            },
        }
    }

    fn roots(&self) -> (&Path, &Path) {
        match self.config.direction {
            SyncDirection::HostToController | SyncDirection::Bidirectional => {
                (self.host_dir.path(), self.controller_dir.path())
            }
            SyncDirection::ControllerToHost => (self.controller_dir.path(), self.host_dir.path()),
        }
    }

    fn run(
        &self,
        baseline: &SyncBaseline,
        revision: u64,
        check: impl FnMut() -> Result<(), SyncError>,
    ) -> Result<SyncRoundOutcome, SyncRoundFailure> {
        let (host_context, controller_context) = wire_contexts();
        execute_sync_round(
            &self.config,
            host_context,
            controller_context,
            self.host_dir.path(),
            &self.host,
            self.controller_dir.path(),
            &self.controller,
            baseline,
            revision,
            check,
        )
    }
}

fn assert_unchanged_round(result: &SyncRoundOutcome) {
    assert_eq!(
        result.published,
        [] as [fr_files::sync::PublishedSyncEntry; 0]
    );
    assert_eq!(result.bytes_transferred, 0);
    assert_eq!(result.conflicts_kept, 0);
    assert_eq!(result.final_phase, SyncPhase::Settled);
    let state = result.wire_states.last().unwrap().state;
    assert_eq!(state.entries_total, 0);
    assert_eq!(state.entries_completed, 0);
    assert_eq!(state.bytes_completed, 0);
}

#[test]
fn settled_plain_publication_is_not_replayed_after_destination_edits() {
    for direction in [
        SyncDirection::HostToController,
        SyncDirection::ControllerToHost,
    ] {
        let round = Round::new(direction);
        let (source, destination) = round.roots();
        fs::write(source.join("notes.txt"), b"original source").unwrap();
        let first = round.run(&SyncBaseline::new(), 1, || Ok(())).unwrap();
        assert_eq!(first.published.len(), 1);
        assert_eq!(first.published[0].published_name(), "notes.txt");
        assert_eq!(first.published[0].publication, Publication::Durable);
        assert!(!first.published[0].conflict_copy);

        // Changing a received copy does not ask the sender to resend the same
        // already delivered bytes as a new conflict copy.
        fs::write(destination.join("notes.txt"), b"local edit").unwrap();
        let edited = round.run(&first.baseline, 2, || Ok(())).unwrap();
        assert_unchanged_round(&edited);
        let idle = round.run(&edited.baseline, 3, || Ok(())).unwrap();
        assert_unchanged_round(&idle);
        assert_eq!(fs::read_dir(destination).unwrap().count(), 1);
        assert_eq!(
            fs::read(destination.join("notes.txt")).unwrap(),
            b"local edit"
        );
        assert_eq!(
            fs::read(source.join("notes.txt")).unwrap(),
            b"original source"
        );

        fs::remove_file(destination.join("notes.txt")).unwrap();
        let deleted = round.run(&idle.baseline, 4, || Ok(())).unwrap();
        assert_unchanged_round(&deleted);
        assert_eq!(fs::read_dir(destination).unwrap().count(), 0);

        // Only a different source version becomes new work in this direction.
        fs::write(source.join("notes.txt"), b"new source version").unwrap();
        let changed = round.run(&deleted.baseline, 5, || Ok(())).unwrap();
        assert_eq!(changed.published.len(), 1);
        assert_eq!(changed.published[0].published_name(), "notes.txt");
        assert_eq!(
            fs::read(destination.join("notes.txt")).unwrap(),
            b"new source version"
        );
        assert_eq!(fs::read_dir(destination).unwrap().count(), 1);
    }
}

#[test]
fn cancelled_round_keeps_a_durable_prefix_consumed_after_destination_edit() {
    for direction in [
        SyncDirection::HostToController,
        SyncDirection::ControllerToHost,
    ] {
        let round = Round::new(direction);
        let (source, destination) = round.roots();
        fs::write(source.join("a-first"), b"committed prefix").unwrap();
        fs::write(source.join("b-next"), b"unstarted suffix").unwrap();
        let failure = round
            .run(&SyncBaseline::new(), 1, || {
                if destination.join("a-first").exists() {
                    Err(SyncError::AuthorityRevoked)
                } else {
                    Ok(())
                }
            })
            .unwrap_err();
        assert_eq!(failure.error, SyncError::AuthorityRevoked);
        assert!(!failure.cleanup_failed);
        assert_eq!(failure.published.len(), 1);
        assert_eq!(failure.published[0].publication, Publication::Durable);
        assert!(!failure.published[0].conflict_copy);
        assert!(!destination.join("b-next").exists());
        assert_eq!(
            failure.wire_states.last().unwrap().state.entries_completed,
            1
        );

        fs::write(destination.join("a-first"), b"recipient edit").unwrap();
        let resumed = round.run(&failure.baseline, 2, || Ok(())).unwrap();
        assert_eq!(resumed.published.len(), 1);
        assert_eq!(resumed.published[0].original_name(), "b-next");
        assert_eq!(resumed.conflicts_kept, 0);
        assert_eq!(
            fs::read(destination.join("a-first")).unwrap(),
            b"recipient edit"
        );
        assert_eq!(
            fs::read(destination.join("b-next")).unwrap(),
            b"unstarted suffix"
        );
        assert_eq!(fs::read_dir(destination).unwrap().count(), 2);
        let idle = round.run(&resumed.baseline, 3, || Ok(())).unwrap();
        assert_unchanged_round(&idle);
    }
}

#[test]
fn publication_receipts_keep_reverse_edits_and_new_source_conflicts_independent() {
    let mut round = Round::new(SyncDirection::HostToController);
    let host = round.host_dir.path();
    let controller = round.controller_dir.path();
    fs::write(host.join("notes.txt"), b"host version").unwrap();
    let first = round.run(&SyncBaseline::new(), 1, || Ok(())).unwrap();
    fs::write(controller.join("notes.txt"), b"controller edit").unwrap();

    // A receipt consumes only the original direction: the recipient's new
    // version can still travel back under explicitly bidirectional policy.
    round.config.direction = SyncDirection::Bidirectional;
    let reverse = round.run(&first.baseline, 2, || Ok(())).unwrap();
    assert_eq!(reverse.published.len(), 1);
    assert_eq!(reverse.published[0].leg, TransferLeg::ControllerToHost);
    assert!(reverse.published[0].conflict_copy);
    assert_eq!(reverse.conflicts_kept, 1);
    assert_eq!(fs::read(host.join("notes.txt")).unwrap(), b"host version");
    assert_eq!(
        fs::read(host.join(reverse.published[0].published_name())).unwrap(),
        b"controller edit"
    );
    let idle = round.run(&reverse.baseline, 3, || Ok(())).unwrap();
    assert_unchanged_round(&idle);

    fs::write(host.join("notes.txt"), b"new host version").unwrap();
    let changed = round.run(&idle.baseline, 4, || Ok(())).unwrap();
    assert_eq!(changed.published.len(), 1);
    assert_eq!(changed.published[0].leg, TransferLeg::HostToController);
    assert!(changed.published[0].conflict_copy);
    assert_eq!(changed.conflicts_kept, 1);
    assert_eq!(
        fs::read(controller.join("notes.txt")).unwrap(),
        b"controller edit"
    );
    assert_eq!(
        fs::read(controller.join(changed.published[0].published_name())).unwrap(),
        b"new host version"
    );
}
