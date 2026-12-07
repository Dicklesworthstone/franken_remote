//! One bounded host-originated file attachment, serviced by the control owner.
//! No disk worker, file content or publication exists until the original
//! role-specific ticket exchange completes. Existing transport bounds own it.
use super::{Configuration, ControlledHost, Error, FilesChannel, HostReceiver, MediaChannel};
use asupersync::cx::Cx;
use fr_core::time::HostInstant;
use fr_files::{
    sender::{self, Sender, batch},
    session::{Authority, Permission},
};
use fr_transport::quic::{
    self, ChannelRequest, ChannelScope, ConnectionBinding, ControlRoutes, QuicRecords, Route,
};
use fr_wire::{attachment, files, negotiation::Role};
use std::time::Duration;

pub(super) enum Advance {
    Waiting,
    Ready,
    PeerRetired,
}

pub(super) enum Target {
    Receive(Configuration, Option<Box<fr_files::sync::ReceiverJob>>),
    Send {
        /// None establishes an idle sender for later explicit local selections.
        /// It is not an empty ATP batch and starts no source worker.
        batch: Option<(batch::Selection, Duration)>,
        permission: Permission,
        policy: sender::Policy,
        sync: Option<fr_files::sync::HostConfig>,
    },
}
impl Target {
    fn permission(&self) -> &Permission {
        match self {
            Self::Receive(configuration, _) => &configuration.permission,
            Self::Send { permission, .. } => permission,
        }
    }
}
pub(super) enum Attached {
    Receiver(Box<HostReceiver>, Option<Box<fr_files::sync::ReceiverJob>>),
    Sender(Box<super::download::Outgoing>),
}

pub(super) struct Pending {
    cx: Cx,
    connection: ConnectionBinding,
    control: ControlRoutes,
    channel: MediaChannel,
    authority: Authority,
    handle: u128,
    target: Target,
    last: u64,
}
impl Pending {
    pub(super) fn is_download(&self) -> bool {
        matches!(self.target, Target::Send { .. })
    }
    pub(super) fn check(&mut self) -> Result<(), quic::Error> {
        self.cx.checkpoint().map_err(|_| quic::Error::Cancelled)?;
        let now = self
            .cx
            .timer_driver()
            .ok_or(quic::Error::Clock)?
            .now()
            .as_nanos()
            / 1000;
        if now < self.last {
            return Err(quic::Error::Clock);
        }
        if now >= self.channel.deadline_us() {
            return Err(quic::Error::Expired);
        }
        self.authority
            .deadline(HostInstant::from_micros(now))
            .map_err(|_| quic::Error::Unauthorized)?;
        if !self.target.permission().is_approved() {
            return Err(quic::Error::Unauthorized);
        }
        self.last = now;
        Ok(())
    }
    pub(super) fn owns(&self, route: Route, bytes: &[u8]) -> bool {
        (route == Route::Stream(self.control.inbound)
            && bytes.get(6..8).is_some_and(|kind| {
                (0x0018..=0x001c).contains(&u16::from_be_bytes([kind[0], kind[1]]))
            }))
            || matches!(route, Route::Stream(r) if r.binding == self.channel.descriptor().binding.parent.id)
    }
    pub(super) fn preflight(
        &mut self,
        q: &mut QuicRecords,
        mut authorize: impl FnMut() -> bool,
    ) -> Result<Advance, quic::Error> {
        // Verify opaque ownership BEFORE any call that can close/modify q. IDs
        // and route equality on a different connection do not confer authority.
        if !q.is_bound_to(&self.connection) {
            return Err(quic::Error::WrongRoute);
        }
        self.check()?;
        if self
            .channel
            .retire_files_if_peer_cancelled(q, &self.cx, &mut authorize)?
        {
            return Ok(Advance::PeerRetired);
        }
        // The peer can send Files immediately after receiving Attached. Only
        // finish its already-staged final route transition here; transmission,
        // attachment dispatch and receiver construction stay after input.
        let complete = self.channel.finish(q, &self.cx, &mut authorize)?.is_some();
        self.check()?;
        Ok(if complete {
            Advance::Ready
        } else {
            Advance::Waiting
        })
    }
    pub(super) fn advance(
        &mut self,
        q: &mut QuicRecords,
        mut authorize: impl FnMut() -> bool,
    ) -> Result<Advance, quic::Error> {
        match self.preflight(q, &mut authorize)? {
            Advance::Waiting => {}
            outcome => return Ok(outcome),
        }
        self.channel.transmit(q, &self.cx, &mut authorize)?;
        self.channel.dispatch(q, &self.cx, &mut authorize)?;
        let complete = self.channel.finish(q, &self.cx, &mut authorize)?.is_some();
        self.check()?;
        Ok(if complete {
            Advance::Ready
        } else {
            Advance::Waiting
        })
    }
    pub(super) fn start(self, q: &mut QuicRecords) -> Result<Attached, Error> {
        if !q.is_bound_to(&self.connection) {
            return Err(Error::WrongBinding);
        }
        let lane = FilesChannel::new(q, self.channel, self.authority.binding().lease, self.handle)
            .map_err(Error::Transport)?;
        match self.target {
            Target::Receive(configuration, sync) => {
                HostReceiver::spawn_with_authority(self.cx, q, lane, self.authority, configuration)
                    .map(|receiver| Attached::Receiver(Box::new(receiver), sync))
                    .map_err(Error::Receiver)
            }
            Target::Send {
                batch,
                permission,
                policy,
                sync,
            } => {
                let mut sender = Sender::owning_authorized(
                    self.cx.clone(),
                    q,
                    lane,
                    policy,
                    self.authority.clone(),
                    permission.clone(),
                )
                .map_err(Error::Sender)?;
                if let Some((selection, lifetime)) = batch
                    && let Err(error) = sender.begin_batch(q, selection, lifetime)
                {
                    let _ = sender.cancel(q);
                    return Err(Error::Sender(error));
                }
                let sync = sync
                    .map(|config| {
                        fr_files::sync::HostJob::new(
                            config,
                            self.cx.clone(),
                            self.authority.clone(),
                            permission.clone(),
                            q,
                        )
                    })
                    .transpose()
                    .map_err(|error| Error::Sender(super::download::sync_error(error)))?;
                Ok(Attached::Sender(Box::new(super::download::Outgoing {
                    sender,
                    authority: self.authority,
                    permission,
                    cx: self.cx,
                    sync,
                })))
            }
        }
    }
}
impl ControlledHost {
    /// Offer the locally approved drop directory without out-of-band handle
    /// agreement. Both peers must select `file-channel-scope` version 1. The
    /// one-use Files attachment agrees its binding ID as this directory's handle;
    /// the peer never supplies a host path or chooses another local endpoint.
    /// Original control authority, independent permission and deadlines are still
    /// enforced by `offer_files`. No disk worker starts before the exchange ends.
    pub fn offer_file_drop(
        &mut self,
        request: ChannelRequest,
        configuration: Configuration,
    ) -> Result<(), Error> {
        self.session.check().map_err(|_| Error::Closed)?;
        if !self.session.opened.selected.capabilities.iter().any(|cap| {
            cap.name == files::CHANNEL_SCOPE_CAPABILITY
                && cap.version == files::CHANNEL_SCOPE_VERSION
        }) {
            return Err(Error::NotNegotiated);
        }
        let handle = u128::from(request.binding.parent.id);
        self.offer_files(request, handle, configuration)
    }

    /// Offer a separately bounded file lane on the existing controlled session.
    /// Normal `drive` turns perform the complete one-use role/ticket exchange,
    /// then start receipt on the locally selected directory and original input
    /// authority. No application callback must manually dispatch attachment data.
    ///
    /// `request` uses a fresh binding and unpredictable host ticket for the
    /// approved current view. `handle` is the nonzero file-scope handle already
    /// agreed with the peer, NOT a path or a replacement for local permission.
    /// This method does not publish that handle or grant remote filesystem access.
    /// Initial permission denial allocates no transport/disk owner. Revocation
    /// during an unfinished setup fences the parent rather than discarding its
    /// final unacknowledged handshake. Completed transfers retire independently.
    pub fn offer_files(
        &mut self,
        request: ChannelRequest,
        handle: u128,
        configuration: Configuration,
    ) -> Result<(), Error> {
        if self.session.opened.selected.capabilities.iter().any(|cap| {
            cap.name == files::DOWNLOAD_CAPABILITY && cap.version == files::DOWNLOAD_VERSION
        }) && !files::duplex_selected(&self.session.opened.selected)
        {
            return Err(Error::NotNegotiated);
        }
        self.offer_file_target(request, handle, Target::Receive(configuration, None))
    }

    pub(super) fn offer_file_target(
        &mut self,
        request: ChannelRequest,
        handle: u128,
        target: Target,
    ) -> Result<(), Error> {
        let download = matches!(target, Target::Send { .. });
        let folder_job = match &target {
            Target::Receive(configuration, Some(job)) => {
                Some(crate::native_files::JobRoot::receive(
                    job.status().state.job_id,
                    &configuration.directory,
                ))
            }
            Target::Send {
                sync: Some(source), ..
            } => Some(crate::native_files::JobRoot::source(source)),
            _ => None,
        };
        let duplex = files::duplex_selected(&self.session.opened.selected);
        let slot = self.files.slot(download);
        let other = self.files.slot(!download);
        if slot.used || slot.stopped || (!duplex && (other.used || other.stopped)) {
            return Err(Error::AlreadyAttached);
        }
        self.session.check().map_err(|_| Error::Closed)?;
        let selected = &self.session.opened.selected;
        if selected.role != Role::RequestControl
            || ![
                (attachment::CAPABILITY, attachment::VERSION),
                (attachment::INPUT_CAPABILITY, attachment::INPUT_VERSION),
                (attachment::FILES_CAPABILITY, attachment::FILES_VERSION),
                (files::CAPABILITY, files::VERSION),
            ]
            .iter()
            .all(|(name, version)| {
                selected
                    .capabilities
                    .iter()
                    .any(|c| c.name == *name && c.version == *version)
            })
        {
            return Err(Error::NotNegotiated);
        }
        if handle == 0 {
            return Err(Error::WrongBinding);
        }
        if !target.permission().is_approved() {
            return Err(Error::PermissionRequired);
        }
        if let (Some(root), Some(other)) = (&folder_job, &self.files.slot(!download).folder_job) {
            root.pair(other).map_err(|_| Error::AlreadyAttached)?;
        }
        let cx = &self.session.opened.cx;
        let last = cx.timer_driver().ok_or(Error::Clock)?.now().as_nanos() / 1000;
        let q = &mut self.session.opened.transport;
        let authority = self.input.file_authority(q).map_err(|_| Error::Closed)?;
        let observation = &self.session.opened.control;
        let channel = q
            .offer_media_role(
                cx,
                ChannelScope {
                    control: self.session.opened.routes,
                    parent: self.session.opened.binding,
                    selection: selected,
                },
                request,
                if download && duplex {
                    attachment::MediaRole::FilesDownload
                } else {
                    attachment::MediaRole::Files
                },
                || {
                    observation.check().is_ok()
                        && crate::session_startup::now(cx).is_ok_and(|now| {
                            authority.deadline(HostInstant::from_micros(now)).is_ok()
                        })
                },
            )
            .map_err(Error::Transport)?;
        // Retain all ownership before returning to the caller. Native startup
        // and its fallible allocations occur only after authenticated completion.
        let slot = self.files.slot_mut(download);
        slot.pending = Some(Pending {
            cx: cx.clone(),
            connection: q.binding(),
            control: self.session.opened.routes,
            channel,
            authority,
            handle,
            target,
            last,
        });
        slot.used = true;
        slot.folder_job = folder_job;
        Ok(())
    }
}
