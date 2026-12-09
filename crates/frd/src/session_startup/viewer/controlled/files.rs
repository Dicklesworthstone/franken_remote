//! Fixed upload and download owners on the original controller, never new grants.
mod download;
mod negotiation;
mod slots;
mod upload;
use super::{ControlledViewer, permitted};
use asupersync::cx::Cx;
use fr_client::input::ClientInstant;
use fr_files::{
    sender::{
        Error, Policy, Progress, Receipt, Sender, Stage,
        batch::{Report, Selection},
    },
    session::Permission,
};
use fr_transport::quic::{MediaChannel, QuicRecords, Route, files::FilesChannel};
use fr_wire::{
    attachment,
    decoder::Binding,
    negotiation::{ControlBinding, Role},
};
use negotiation::{Advance, Pending};
pub(super) use slots::Slots;
use std::{fs::File, time::Duration};

#[derive(Default)]
pub(super) struct Slot {
    used: bool,
    /// Original pinned root survives handoff and retirement of this one-use lane.
    folder_job: Option<crate::native_files::JobRoot>,
    pending: Option<Pending>,
    sender: Option<Sender<'static>>,
    sync_send: Option<Box<fr_files::sync::SourceJob>>,
    sync_cleanup: Option<Result<(), Error>>,
    receiver: Option<Box<download::Receiving>>,
    permission: Option<Permission>,
    failure: Option<Error>,
    stopped: bool,
}
impl Slot {
    pub(super) fn owns(&self, route: Route, bytes: &[u8]) -> bool {
        self.pending.as_ref().is_some_and(|p| p.owns(route, bytes))
            || self.sender.as_ref().is_some_and(|s| s.owns_inbound(route))
            || self
                .receiver
                .as_ref()
                .is_some_and(|r| r.receiver.owns_inbound(route))
    }
    pub(super) fn deadline_us(&self) -> Option<u64> {
        self.pending.as_ref().map(Pending::deadline)
    }
    pub(super) fn check_pending(&mut self) -> Result<(), Error> {
        if let Some(pending) = &mut self.pending
            && let Err(error) = pending.check()
        {
            self.failure.get_or_insert(error);
            return Err(error);
        }
        Ok(())
    }
    fn permits_source(&self) -> bool {
        self.receiver.is_some() || self.permission.as_ref().is_none_or(Permission::is_approved)
    }
    pub(super) fn permits_io(&mut self) -> bool {
        if self.check_pending().is_err() {
            return false;
        }
        if self.stopped || self.permits_source() {
            return true;
        }
        let Some(sender) = &mut self.sender else {
            return false;
        };
        // Only the completed original sender can narrow this lane while native
        // I/O owns the connection. Fence source work BEFORE requesting retirement;
        // the transport keeps its own payload/authority/deadline checks intact.
        self.failure.get_or_insert(Error::Cancelled);
        if let Some(sync) = &mut self.sync_send {
            sync.stop();
        }
        sender.request_cancel();
        true
    }
    pub(super) fn stop(&mut self, q: &mut QuicRecords) -> Result<(), Error> {
        self.stop_on(q, None)
    }
    /// `cleanup`: an orderly close's input fence, which already cancelled the
    /// session's own context. A quiescent lane stays attached and idle: its
    /// stream reset would fail the closing exchange's empty-sender proof.
    /// In-flight file work is still cancelled, on that independent context
    /// (see `Sender::cancel_on`).
    pub(super) fn stop_on(
        &mut self,
        q: &mut QuicRecords,
        cleanup: Option<&Cx>,
    ) -> Result<(), Error> {
        if let Some(pending) = self.pending.take() {
            pending.stopped();
            self.failure.get_or_insert(Error::Cancelled);
        }
        if !self.stopped {
            self.stopped = true;
            if let Some(sync) = &mut self.sync_send {
                sync.stop();
            }
            if let Some(receiving) = &mut self.receiver {
                receiving.stop(q, cleanup)?;
            }
            if let Some(sender) = &mut self.sender {
                match cleanup {
                    Some(_)
                        if matches!(
                            sender.stage(),
                            Stage::Idle | Stage::Finished | Stage::Closed
                        ) => {}
                    Some(cleanup) => sender.cancel_on(q, cleanup)?,
                    None => sender.cancel(q)?,
                }
            }
        }
        Ok(())
    }
    pub(super) fn prepare_pending_receive(
        &mut self,
        q: &mut QuicRecords,
        authorize: impl FnMut() -> bool,
    ) -> Result<(), Error> {
        if let Some(pending) = &mut self.pending {
            match pending.preflight(q, authorize) {
                Ok(Advance::Waiting | Advance::Ready) => {}
                Ok(Advance::PeerRetired) => {
                    pending.stopped();
                    self.pending = None;
                    self.stopped = true;
                    self.failure.get_or_insert(Error::Cancelled);
                }
                Err(error) => {
                    // Preflight can cross the original setup deadline after
                    // the turn's initial check. Preserve that cause before
                    // parent teardown cancels the still-pending attachment.
                    self.failure.get_or_insert(error);
                    return Err(error);
                }
            }
        }
        Ok(())
    }
    pub(super) fn service(
        &mut self,
        q: &mut QuicRecords,
        input: &mut fr_client::input::presentation::PresentedInput,
        control: &super::ViewerControl,
        cx: &Cx,
    ) -> Result<(), Error> {
        if let Some(pending) = &mut self.pending {
            match pending.advance(q, || permitted(input, control, cx)) {
                Ok(Advance::Waiting) => return Ok(()),
                Ok(Advance::Ready) => {}
                Ok(Advance::PeerRetired) => {
                    pending.stopped();
                    self.pending = None;
                    self.stopped = true;
                    self.failure.get_or_insert(Error::Cancelled);
                    return Ok(());
                }
                Err(error) => {
                    self.failure.get_or_insert(error);
                    // The peer may still own its final handshake response. An
                    // incomplete attachment cannot be retired as a file-only lane.
                    return Err(error);
                }
            }
            match self.pending.take().ok_or(Error::Closed)?.start(q, input) {
                Ok(negotiation::Attached::Cancelled) => {
                    self.stopped = true;
                    self.failure.get_or_insert(Error::Cancelled);
                }
                Ok(negotiation::Attached::Sender(sender, permission, sync)) => {
                    self.sender = Some(*sender);
                    self.permission = Some(permission);
                    self.sync_send = sync;
                }
                Ok(negotiation::Attached::Receiver(receiver, permission)) => {
                    self.receiver = Some(receiver);
                    self.permission = Some(permission);
                }
                Err(error) => {
                    self.failure.get_or_insert(error);
                    return Err(error);
                }
            }
        }
        if !self.permits_source() {
            self.failure.get_or_insert(Error::Cancelled);
            // A prior I/O check may already have stopped the source and retired
            // the pair. Finish this same slot so its cleanup remains collectable.
            return self.stop(q);
        }
        if self.stopped {
            return Ok(());
        }
        if let Some(receiving) = &mut self.receiver {
            return receiving.service(q, || permitted(input, control, cx));
        }
        if let Some(sender) = &mut self.sender {
            let permission = self.permission.as_ref().ok_or(Error::Closed)?;
            let mut authorize = || permitted(input, control, cx);
            let result = match &mut self.sync_send {
                Some(sync) => sync
                    .service(sender, q, || permission.is_approved() && authorize())
                    .map_err(crate::native_files::sync_send_error),
                None => sender
                    .service(q, || permission.is_approved() && authorize())
                    .map(|_| ()),
            };
            if let Err(error) = result {
                self.failure.get_or_insert(error);
                // Local source/proof failure is terminal for files, not for desktop
                // input. Sender retires the pair and preserves its real receipt.
                // A substituted/closed connection still fails the containing owner.
                if error == Error::WrongConnection || q.is_closed() {
                    return Err(error);
                }
                if let Some(sync) = &mut self.sync_send {
                    sync.stop();
                }
                sender.cancel(q)?;
                self.stopped = true;
            }
        }
        Ok(())
    }
    fn cleanup_finished(&self) -> bool {
        self.receiver
            .as_ref()
            .is_none_or(|r| r.receiver.cleanup_finished())
            && self.sender.as_ref().is_none_or(Sender::cleanup_finished)
            && (self.sync_send.is_none() || self.sync_cleanup.is_some())
    }
    fn try_finish_cleanup(&mut self) -> Option<Result<(), Error>> {
        if !self.stopped || self.pending.is_some() {
            return None;
        }
        let result = if let Some(receiving) = &mut self.receiver {
            receiving
                .collect()
                .map(|result| result.map_err(|_| Error::Worker))
        } else if let Some(sender) = &mut self.sender {
            if let Some(sync) = &mut self.sync_send {
                let job = sync
                    .try_finish_cleanup(sender)
                    .map(|result| result.map_err(crate::native_files::sync_send_error));
                let source = sender.try_finish_cleanup();
                self.sync_cleanup = match (job, source) {
                    (Some(job), Some(source)) => Some(job.and(source)),
                    _ => None,
                };
                self.sync_cleanup
            } else {
                sender.try_finish_cleanup()
            }
        } else {
            Some(Ok(()))
        };
        if let Some(Err(error)) = result {
            self.failure.get_or_insert(error);
        }
        result
    }
}
impl ControlledViewer {
    /// Attach one completed file pair to THIS decoder-backed controller. `handle`
    /// is the previously agreed file scope, not a path. `permission` is separate
    /// local consent; a read-only session or unnegotiated capability cannot join.
    /// No file is opened/read here. The explicit descriptor passed to `send_file`
    /// is the only possible source, and only ordinary controller turns send it.
    pub fn attach_files(
        &mut self,
        channel: MediaChannel,
        handle: u128,
        permission: Permission,
        policy: Policy,
    ) -> Result<(), Error> {
        if self.files.upload.used
            || self.files.upload.stopped
            || (self.files.download.used
                && !fr_wire::files::duplex_selected(&self.session.opened.selection))
        {
            return Err(Error::Busy);
        }
        self.files_admitted(&permission)?;
        if !fr_wire::files::duplex_selected(&self.session.opened.selection)
            && self
                .session
                .opened
                .selection
                .capabilities
                .iter()
                .any(|cap| {
                    cap.name == fr_wire::files::DOWNLOAD_CAPABILITY
                        && cap.version == fr_wire::files::DOWNLOAD_VERSION
                })
        {
            return Err(Error::WrongRole);
        }
        let q = &self.session.transport;
        let expected = Binding {
            parent: ControlBinding {
                id: channel.descriptor().binding.parent.id,
                ..self.session.opened.binding
            },
            ..self.media.as_ref().ok_or(Error::Closed)?.binding()
        };
        if channel.descriptor().role != attachment::MediaRole::Files
            || channel.completed_parent(q).map_err(Error::Transport)? != self.session.opened.binding
            || channel.descriptor().binding != expected
        {
            return Err(Error::WrongConnection);
        }
        let lane = FilesChannel::new(q, channel, self.input.binding().lease, handle)
            .map_err(Error::Transport)?;
        // The completed attachment has spent this single-use channel identity,
        // even if local sender configuration is subsequently refused.
        self.files.upload.used = true;
        let now = crate::session_startup::now(&self.session.cx).map_err(|_| Error::Clock)?;
        let authority = self
            .input
            .file_send_authority(
                self.session.opened.binding,
                expected.parent.id,
                self.input.binding().lease,
                ClientInstant(now),
            )
            .map_err(|_| Error::Cancelled)?;
        let sender = Sender::owning_authorized(
            self.session.cx.clone(),
            q,
            lane,
            policy,
            fr_files::session::Authority::from_controller(authority),
            permission.clone(),
        )?;
        self.files.upload.sender = Some(sender);
        self.files.upload.permission = Some(permission);
        Ok(())
    }
    fn files_admitted(&mut self, permission: &Permission) -> Result<(), Error> {
        self.check().map_err(|_| Error::Closed)?;
        let selection = &self.session.opened.selection;
        if selection.role != Role::RequestControl
            || ![
                (attachment::CAPABILITY, attachment::VERSION),
                (attachment::FILES_CAPABILITY, attachment::FILES_VERSION),
                (fr_wire::files::CAPABILITY, fr_wire::files::VERSION),
            ]
            .iter()
            .all(|(name, version)| {
                selection
                    .capabilities
                    .iter()
                    .any(|c| c.name == *name && c.version == *version)
            })
        {
            return Err(Error::WrongRole);
        }
        if !permission.is_approved() || !permitted(&mut self.input, &self.control, &self.session.cx)
        {
            return Err(Error::Cancelled);
        }
        Ok(())
    }
    /// Begin one explicitly selected local descriptor. Names/content never enter
    /// diagnostics; preparation uses the existing bounded disk worker. Results and
    /// source cleanup must be collected before a subsequent file can be started.
    pub fn send_file(&mut self, file: File, name: &str) -> Result<u64, Error> {
        self.admit_file_send()?;
        self.files
            .upload
            .sender
            .as_mut()
            .ok_or(Error::Closed)?
            .begin(&self.session.transport, file, name)
    }
    /// Begin an explicit directory selection on the original controller attachment.
    /// Scanning, hashing and streaming stay on the existing bounded source worker;
    /// unsupported entries refuse rather than silently disappearing from the tree.
    /// This is a one-shot transfer, not an automatically replayed sync job.
    pub fn send_directory(&mut self, directory: File, name: &str) -> Result<u64, Error> {
        self.admit_file_send()?;
        self.files
            .upload
            .sender
            .as_mut()
            .ok_or(Error::Closed)?
            .begin_directory(&self.session.transport, directory, name)
    }
    /// Queue a finite local multi-selection on this same authenticated file lane.
    /// No source is read until an ordinary controller turn rechecks permission,
    /// input authority and view freshness. The absolute lifetime includes waiting,
    /// hashing, sending, remote proof and source cleanup; it is never renewed by
    /// input lease renewal. Sources are processed one at a time in selection order.
    ///
    /// The caller must collect the final batch report before submitting another
    /// selection or single file. A failure stops the remaining sources, preserving
    /// prior publication receipts. This is not an automatically replayed sync job.
    pub fn send_files(&mut self, selection: Selection, lifetime: Duration) -> Result<(), Error> {
        self.admit_file_send()?;
        self.files
            .upload
            .sender
            .as_mut()
            .ok_or(Error::Closed)?
            .begin_batch(&self.session.transport, selection, lifetime)
    }
    pub(crate) fn send_files_before(
        &mut self,
        selection: Selection,
        until_us: u64,
    ) -> Result<(), Error> {
        self.admit_file_send()?;
        self.files
            .upload
            .sender
            .as_mut()
            .ok_or(Error::Closed)?
            .begin_batch_before(&self.session.transport, selection, until_us)
    }
    pub(crate) fn can_select_files(&mut self) -> bool {
        self.file_stage() == Some(Stage::Idle) && self.admit_file_send().is_ok()
    }
    fn admit_file_send(&mut self) -> Result<(), Error> {
        self.check().map_err(|_| Error::Closed)?;
        if self.files.upload.pending.is_some() || self.files.upload.sync_send.is_some() {
            return Err(Error::Busy);
        }
        if !self.files.upload.permits_source() || self.files.upload.stopped {
            self.cancel_file_send()?;
            return Err(Error::Cancelled);
        }
        if !permitted(&mut self.input, &self.control, &self.session.cx) {
            return Err(Error::Closed);
        }
        Ok(())
    }
    /// Content-free, ordered results, including after permission or parent loss.
    /// Queued sources are not counted as started, and publication uncertainty is
    /// never reported as a rollback or used as a reason to resubmit a selection.
    pub fn file_batch_report(&self) -> Option<Report> {
        self.files
            .upload
            .sender
            .as_ref()
            .and_then(Sender::batch_report)
    }
    /// Collect only a complete report after the original source has been joined.
    /// This remains usable after close and cannot reopen a retired file lane.
    pub fn take_file_batch_report(&mut self) -> Option<Report> {
        if self.files.upload.sync_send.is_some() {
            return None;
        }
        self.files
            .upload
            .sender
            .as_mut()
            .and_then(Sender::take_batch_report)
    }
    /// Pacing intent only: preserve the original connection-checked sender API.
    /// This neither creates authority nor renews any transfer/record deadline.
    /// The next service turn still checks the original controller permission.
    pub fn set_files_paused(&mut self, paused: bool) -> Result<(), Error> {
        if self.files.upload.stopped {
            return Err(Error::Closed);
        }
        self.files
            .upload
            .sender
            .as_mut()
            .ok_or(Error::Closed)?
            .set_paused(&self.session.transport, paused)
    }
    /// Last local admission gate, not proof that admitted bytes stopped or that
    /// a remote effect was rolled back. Read the original receipt for effects.
    pub fn file_is_paused(&self) -> Option<bool> {
        self.files.upload.sender.as_ref().map(Sender::is_paused)
    }
    pub fn file_stage(&self) -> Option<Stage> {
        self.files.upload.sender.as_ref().map(Sender::stage)
    }
    pub fn file_progress(&self) -> Option<Progress> {
        self.files.upload.sender.as_ref().and_then(Sender::progress)
    }
    /// Current upload outcome, or the standing job's last receipt between files.
    pub fn file_result(&self) -> Option<Receipt> {
        let upload = &self.files.upload;
        let sender = upload.sender.as_ref()?;
        if sender.progress().is_none()
            && let Some(job) = &upload.sync_send
        {
            return job.last_receipt();
        }
        sender.result()
    }
    /// Compatibility summary: the upload failure, or a download-only failure.
    /// Native direction-specific status uses the corresponding accessor below.
    pub fn file_failure(&self) -> Option<Error> {
        self.files.upload.failure.or(self.files.download.failure)
    }
    pub fn file_send_failure(&self) -> Option<Error> {
        self.files.upload.failure
    }
    /// This remains available after controller shutdown and never replays a file.
    pub fn take_file_result(&mut self) -> Option<Receipt> {
        if self.files.upload.sync_send.is_some() {
            return None;
        }
        self.files
            .upload
            .sender
            .as_mut()
            .and_then(Sender::take_result)
    }
    /// Whether every original file worker has finished cleanup. This never
    /// conflates a completed upload with a still-active download.
    pub fn file_cleanup_finished(&self) -> bool {
        self.files.upload.cleanup_finished() && self.files.download.cleanup_finished()
    }
    /// Stop the upload only. The native `SendControl` uses this entry point so
    /// its Cancel action cannot revoke a separately accepted download.
    pub fn cancel_file_send(&mut self) -> Result<(), Error> {
        if self.files.upload.pending.is_some() {
            self.close();
            return Err(Error::Cancelled);
        }
        self.files.upload.stop(&mut self.session.transport)
    }
    /// Stop receipt only, retaining its actual publication/cleanup status.
    pub fn cancel_file_receive(&mut self) -> Result<(), Error> {
        if self.files.download.pending.is_some() {
            self.close();
            return Err(Error::Cancelled);
        }
        self.files.download.stop(&mut self.session.transport)
    }
    /// Retire all file work on this controller. An unfinished attachment still
    /// fences the parent: a partial handshake cannot be reset independently.
    pub fn cancel_files(&mut self) -> Result<(), Error> {
        if self.files.upload.pending.is_some() || self.files.download.pending.is_some() {
            self.close();
            return Err(Error::Cancelled);
        }
        self.files.stop(&mut self.session.transport)
    }
    /// Collect only the original stopped upload source. A download may continue.
    pub fn try_finish_file_send_cleanup(&mut self) -> Option<Result<(), Error>> {
        self.files.upload.try_finish_cleanup()
    }
    /// Poll BOTH stopped file owners without waiting or dropping custody.
    pub fn try_finish_file_cleanup(&mut self) -> Option<Result<(), Error>> {
        let upload = self.files.upload.try_finish_cleanup();
        let download = self.files.download.try_finish_cleanup();
        // A joined worker's failure does not settle its sibling. Keep both
        // original owners until both results exist or the caller's deadline ends.
        match (upload, download) {
            (Some(upload), Some(download)) => Some(upload.and(download)),
            _ => None,
        }
    }
    /// Stop files, then join the already-finished original disk source using a separate
    /// cleanup context. Expiry/cancellation/drop keep the sender and receipt here;
    /// there is no detached replacement, renewed deadline or blocking thread join.
    pub async fn reap_files(
        &mut self,
        cleanup: &Cx,
        deadline: crate::worker::Deadline,
    ) -> Result<(), Error> {
        self.cancel_files()?;
        let clock = cleanup.timer_driver().ok_or(Error::Clock)?;
        let mut previous = clock.now();
        loop {
            cleanup.checkpoint().map_err(|_| Error::Cancelled)?;
            let now = clock.now();
            if now < previous {
                return Err(Error::Clock);
            }
            if now >= deadline.time() {
                return Err(Error::Expired);
            }
            previous = now;
            if let Some(result) = self.try_finish_file_cleanup() {
                return result;
            }
            asupersync::time::sleep_until(
                asupersync::types::Time::from_nanos(now.as_nanos().saturating_add(1_000_000))
                    .min(deadline.time()),
            )
            .await;
        }
    }
    pub(super) fn service_files(&mut self) -> Result<(), super::Error> {
        // As for the clipboard: a transiently refusing view gate pauses the
        // file lane; it must not close the connection (see service_clipboard).
        if !permitted(&mut self.input, &self.control, &self.session.cx) {
            return Ok(());
        }
        self.files
            .service(
                &mut self.session.transport,
                &mut self.input,
                &self.control,
                &self.session.cx,
            )
            .map_err(super::Error::Files)
    }
}
