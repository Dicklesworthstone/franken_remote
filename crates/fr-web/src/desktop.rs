//! Authenticated WSS view-only desktop composition. This owns the original
//! receive reservations and callback identities; `BrowserSessionCore` remains the
//! sole session, HEVC and cumulative-credit owner. JavaScript performs I/O only.
use crate::{
    BrowserSessionCore,
    adapter::BrowserAdapterError as Error,
    hevc::{BrowserDecoderStage, DecoderInstance},
    media_adapter::{
        MediaSnapshot, OutputReceipt, PreparedChunk, PreparedConfiguration, ReleaseReceipt,
    },
};
use fr_client::startup::ApprovalNotice;
use fr_core::limits::ProtocolLimits;
use fr_media::delivery::{
    DecodedFrame, DecoderBinding, MediaBindings, MediaBudget, MediaEpoch, ReceiveConfig,
    ReceivePipeline, ReceivePolicy, ReceivedPicture,
};
use fr_media::freshness::ViewTracker;
use fr_wire::{
    Channel, FrameDescriptor, Kind, MediaLimits, Record, authority, decoder,
    input::{
        InputDelivery::Reliable,
        InputDirection::{HostToViewer, ViewerToHost},
    },
    negotiation::{
        ControlBinding, Message, Offer, Role, Selection,
        browser::{self, attachment},
    },
};
use serde::Serialize;
use std::collections::VecDeque;

mod cursor;
pub use cursor::CursorSnapshot;
mod display_choice;
use display_choice::DisplayChoice;
pub use display_choice::{DisplayCatalogSnapshot, DisplayOptionSnapshot, PictureSnapshot};
mod recovery;
use recovery::Recovery;
mod observation;
use observation::Observation;

const MAX_CONTROL_QUEUE: usize = 8;
const MAX_VIDEO_FEEDBACK: usize = 2;
const MAX_CALLBACK: u64 = 9_007_199_254_740_991;
const CLOCK_INTERVAL_US: u64 = 1_000_000;

impl From<fr_wire::WireError> for Error {
    fn from(_: fr_wire::WireError) -> Self {
        Self::InvalidMedia
    }
}
impl From<fr_wire::negotiation::Error> for Error {
    fn from(_: fr_wire::negotiation::Error) -> Self {
        Self::InvalidControl
    }
}
impl From<fr_media::delivery::DeliveryError> for Error {
    fn from(_: fr_media::delivery::DeliveryError) -> Self {
        Self::InvalidMedia
    }
}
impl From<crate::hevc::BrowserHevcError> for Error {
    fn from(_: crate::hevc::BrowserHevcError) -> Self {
        Self::InvalidMedia
    }
}
impl From<crate::media_adapter::MediaAdapterError> for Error {
    fn from(_: crate::media_adapter::MediaAdapterError) -> Self {
        Self::InvalidMedia
    }
}

struct QueuedControl {
    bytes: Vec<u8>,
    purpose: ControlPurpose,
    pressure: bool,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum ControlPurpose {
    Plain,
    Observation(u128),
    Clock,
    Selection,
    Admission,
    Display,
    Cursor,
}
struct Reservation {
    descriptor: FrameDescriptor,
    charge: u64,
    submitted: bool,
}
struct NativeFrame {
    callback: u64,
    decoder: DecoderInstance,
    picture: ReceivedPicture,
    escaped: bool,
    decoded: Option<DecodedFrame>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigurationParameters<'a> {
    generation: String,
    coded_width: u32,
    coded_height: u32,
    crop_width: u32,
    crop_height: u32,
    display_width: u32,
    display_height: u32,
    fps: u16,
    primaries: u8,
    transfer: u8,
    matrix: u8,
    full_range: bool,
    decoded_pictures: u8,
    codec: &'a str,
    hvcc: &'a [u8],
}

// Transport admission, decoder progress and original-resource retirement are
// independent facts; a single phase enum would erase their allowed overlap.
#[allow(clippy::struct_excessive_bools)]
pub(crate) struct DesktopSession {
    offer: Offer,
    requested_picture: Option<(u32, u32)>,
    picture: Option<PictureSnapshot>,
    host: Option<Offer>,
    selected: Option<Selection>,
    selected_queued: bool,
    approval: Option<ApprovalNotice>,
    binding: Option<ControlBinding>,
    observation: Option<Observation>,
    binding_queued: bool,
    display_choice: DisplayChoice,
    cursor: Option<cursor::Cursor>,
    cursor_ack: Option<Vec<u8>>,
    descriptor: Option<attachment::Descriptor>,
    grant: Option<attachment::Grant>,
    attached: bool,
    attach_taken: bool,
    configuration: Option<Vec<u8>>,
    decoder: Option<DecoderInstance>,
    receiver: Option<ReceivePipeline>,
    receiver_decoder: Option<DecoderBinding>,
    view: Option<ViewTracker>,
    reservations: Vec<Reservation>,
    frames: Vec<NativeFrame>,
    last_announced: Option<FrameDescriptor>,
    next_callback: u64,
    control: VecDeque<QueuedControl>,
    control_taken: Option<ControlPurpose>,
    video_feedback: VecDeque<Vec<u8>>,
    next_clock_us: u64,
    first_decoded: bool,
    last_decoded_frame: Option<u64>,
    recovery: Option<Recovery>,
    recovery_attempts: u8,
    retired_cursor_views: Vec<decoder::Binding>,
    closed: bool,
    failed: bool,
    quarantined: bool,
    terminal_error: Option<Error>,
}

impl DesktopSession {
    pub fn new(offer: Offer, requested_picture: Option<(u32, u32)>) -> Self {
        Self {
            offer,
            requested_picture,
            picture: None,
            host: None,
            selected: None,
            selected_queued: false,
            approval: None,
            binding: None,
            observation: None,
            binding_queued: false,
            display_choice: DisplayChoice::default(),
            cursor: None,
            cursor_ack: None,
            descriptor: None,
            grant: None,
            attached: false,
            attach_taken: false,
            configuration: None,
            decoder: None,
            receiver: None,
            receiver_decoder: None,
            view: None,
            reservations: Vec::with_capacity(4),
            frames: Vec::with_capacity(4),
            last_announced: None,
            next_callback: 0,
            control: VecDeque::with_capacity(MAX_CONTROL_QUEUE),
            control_taken: None,
            video_feedback: VecDeque::with_capacity(MAX_VIDEO_FEEDBACK),
            next_clock_us: 0,
            first_decoded: false,
            last_decoded_frame: None,
            recovery: None,
            recovery_attempts: 0,
            retired_cursor_views: Vec::with_capacity(usize::from(recovery::MAX_ATTEMPTS)),
            closed: false,
            failed: false,
            quarantined: false,
            terminal_error: None,
        }
    }
    pub(crate) fn selection(&self) -> Option<&Selection> {
        self.selected.as_ref()
    }
    pub(crate) fn audio_authority(
        &mut self,
        core: &mut BrowserSessionCore,
        now: u64,
    ) -> Result<crate::audio::Authority, Error> {
        self.check_observation(core, now)?;
        let clock = core.correlation(now).ok_or(Error::InvalidClock)?;
        let observation_until = self
            .observation
            .as_ref()
            .and_then(Observation::local_deadline_us)
            .ok_or(Error::InvalidClock)?;
        Ok(crate::audio::Authority {
            parent: self.parent()?,
            limits: self.limits(),
            clock,
            observation_until,
            video_binding: self.descriptor.map(|d| d.binding.parent.id),
        })
    }
    pub fn control_binding(&self) -> u32 {
        self.binding.map_or(0, |b| b.id)
    }
    pub fn ready(&self) -> bool {
        self.first_decoded && self.recovery.is_none() && !self.closed
    }
    pub fn opened(&self) -> bool {
        self.binding.is_some() && !self.closed
    }
    pub fn terminal_error(&self) -> Option<Error> {
        self.terminal_error
    }
    pub fn approval(&self) -> Option<ApprovalNotice> {
        self.approval
    }
    fn live(&self) -> Result<(), Error> {
        if self.quarantined {
            Err(Error::MediaCleanup)
        } else if let Some(error) = self.terminal_error {
            Err(error)
        } else if self.closed || self.failed {
            Err(Error::InvalidMedia)
        } else {
            Ok(())
        }
    }
    fn check_observation(&mut self, core: &mut BrowserSessionCore, now: u64) -> Result<(), Error> {
        self.live()?;
        let clock = core.correlation(now);
        let result = self
            .observation
            .as_mut()
            .ok_or(Error::InvalidState)?
            .check(clock, now);
        if let Err(error) = result {
            self.terminal_error = Some(error);
            self.close(core);
        }
        result
    }
    fn limits(&self) -> ProtocolLimits {
        self.selected
            .as_ref()
            .map_or(self.offer.limits, |s| s.limits)
    }
    fn parent(&self) -> Result<ControlBinding, Error> {
        self.binding.ok_or(Error::InvalidState)
    }
    fn media_binding(&self) -> Result<decoder::Binding, Error> {
        self.descriptor
            .map(|d| d.binding)
            .ok_or(Error::InvalidState)
    }
    fn media_limits(&self) -> Result<MediaLimits, Error> {
        Ok(MediaLimits::new(
            self.limits(),
            browser::MAX_VIDEO_RECORD_BYTES.min(self.limits().max_control_message_bytes() as usize),
            fr_wire::MAX_FRAGMENTS,
            fr_wire::MAX_REPAIR_RANGES,
        )?)
    }
    fn queue_control(
        &mut self,
        bytes: Vec<u8>,
        purpose: ControlPurpose,
        pressure: bool,
    ) -> Result<(), Error> {
        if bytes.len() > crate::adapter::MAX_OUTGOING_CONTROL_RECORD_BYTES {
            return Err(Error::MessageTooLarge);
        }
        if pressure && let Some(queued) = self.control.iter_mut().find(|queued| queued.pressure) {
            queued.bytes = bytes;
            return Ok(());
        }
        if self.control.len() >= MAX_CONTROL_QUEUE {
            return Err(Error::QueueFull);
        }
        self.control.push_back(QueuedControl {
            bytes,
            purpose,
            pressure,
        });
        Ok(())
    }
    fn queue_negotiation(&mut self, message: &Message) -> Result<(), Error> {
        let mut bytes = [0; browser::MAX_RECORD];
        let n = browser::encode(message, bytes.len(), &mut bytes)?;
        let purpose = match message {
            Message::SelectedConfiguration(_) => ControlPurpose::Selection,
            Message::BindingAccepted { .. } => ControlPurpose::Admission,
            _ => return Err(Error::InvalidState),
        };
        self.queue_control(bytes[..n].to_vec(), purpose, false)
    }
    fn queue_attachment(&mut self, message: attachment::Message) -> Result<(), Error> {
        let mut bytes = [0; attachment::GRANT_RECORD_BYTES];
        let n = attachment::encode(
            message,
            self.parent()?,
            &self.limits(),
            &mut bytes,
            ViewerToHost,
            Reliable,
        )?;
        self.queue_control(bytes[..n].to_vec(), ControlPurpose::Plain, false)
    }
    fn queue_video(&mut self, message: decoder::Message<'_>) -> Result<(), Error> {
        if self.video_feedback.len() >= MAX_VIDEO_FEEDBACK {
            return Err(Error::QueueFull);
        }
        let mut bytes = [0; decoder::FIRST_DECODED_BYTES];
        let n = decoder::encode(
            message,
            self.media_binding()?,
            &self.limits(),
            &mut bytes,
            ViewerToHost,
            Reliable,
        )?;
        self.video_feedback.push_back(bytes[..n].to_vec());
        Ok(())
    }

    // Keep the canonical record dispatch and each original binding guard together.
    #[allow(clippy::too_many_lines)]
    pub fn receive_control(
        &mut self,
        core: &mut BrowserSessionCore,
        bytes: &[u8],
        now: u64,
    ) -> Result<(), Error> {
        self.live()?;
        let kind = browser::record_kind(
            bytes,
            crate::adapter::MAX_CONTROL_RECORD_BYTES,
            self.control_binding(),
        )?;
        if self.binding.is_none() {
            if !matches!(
                kind,
                Kind::HostCapabilities | Kind::ApprovalRequired | Kind::SessionOpened
            ) {
                return Err(Error::UnsupportedControl);
            }
            match browser::decode(bytes, browser::MAX_RECORD, 0)? {
                Message::HostCapabilities(host) if self.host.is_none() => {
                    if self.offer.role != Role::Observe || host.role != Role::Observe {
                        return Err(Error::InvalidRole);
                    }
                    browser::check_host(&self.offer, &host)?;
                    if self.requested_picture.is_some()
                        && !fr_wire::display::picture::selected(&host.capabilities)
                    {
                        return Err(Error::PictureUnavailable);
                    }
                    let selected =
                        browser::select_picture(&host, self.requested_picture).map_err(|_| {
                            if self.requested_picture.is_some() {
                                Error::PictureUnavailable
                            } else {
                                Error::InvalidControl
                            }
                        })?;
                    self.queue_negotiation(&Message::SelectedConfiguration(selected.clone()))?;
                    self.host = Some(host);
                    self.selected = Some(selected);
                }
                Message::ApprovalRequired {
                    request,
                    deadline_us,
                    role: Role::Observe,
                } if self.approval.is_none()
                    && self.selected_queued
                    && self
                        .selected
                        .as_ref()
                        .is_some_and(browser::local_approval_selected)
                    && request.as_raw() != 0
                    && deadline_us != 0 =>
                {
                    core.on_waiting_approval(request, deadline_us, now)
                        .map_err(|_| Error::InvalidControl)?;
                    self.approval = Some(ApprovalNotice {
                        request,
                        host_deadline_us: deadline_us,
                    });
                }
                Message::SessionOpened {
                    binding,
                    selection,
                    observation_until_us,
                } if self.selected.as_ref() == Some(&selection)
                    && self.selected_queued
                    && observation_until_us != 0
                    && self
                        .approval
                        .is_none_or(|notice| notice.request == binding.remote_session)
                    && (!browser::local_approval_required(&selection)
                        || self.approval.is_some()) =>
                {
                    core.on_admitted_session(binding, selection.limits, now)
                        .map_err(|_| Error::InvalidControl)?;
                    self.observation = Some(Observation::new(observation_until_us, now)?);
                    self.binding = Some(binding);
                    self.next_clock_us = now;
                    self.queue_negotiation(&Message::BindingAccepted {
                        binding: binding.id,
                    })?;
                }
                _ => return Err(Error::UnsupportedControl),
            }
            return Ok(());
        }
        let parent = self.parent()?;
        match kind {
            Kind::DisplayCatalog => self.receive_catalog(core, bytes)?,
            Kind::CursorShape | Kind::CursorPosition => {
                self.receive_cursor(core, kind, bytes, now)?;
            }
            Kind::Challenge => {
                let binding = authority::Binding {
                    channel: parent.id,
                    session: parent.remote_session,
                };
                let authority::Message::Challenge {
                    scope: authority::Scope::Observation,
                    nonce,
                    deadline_micros,
                } = authority::decode(bytes, binding, &self.limits(), HostToViewer, Reliable)?
                else {
                    return Err(Error::UnsupportedControl);
                };
                self.observation
                    .as_mut()
                    .ok_or(Error::InvalidState)?
                    .challenge(nonce, deadline_micros, core.correlation(now), now)?;
                let mut out = [0; authority::OBSERVATION_RESPONSE_BYTES];
                let n = authority::encode(
                    authority::Message::Response {
                        scope: authority::Scope::Observation,
                        nonce,
                    },
                    binding,
                    &self.limits(),
                    &mut out,
                    ViewerToHost,
                    Reliable,
                )?;
                self.queue_control(out[..n].to_vec(), ControlPurpose::Observation(nonce), false)?;
            }
            Kind::ClockReply => match core.on_clock_reply(bytes, now) {
                Ok(()) | Err(fr_client::clock::Error::LateReply) => {
                    self.check_observation(core, now)?;
                    self.sync_view(core, now)?;
                }
                Err(_) => return Err(Error::InvalidClock),
            },
            Kind::StreamBinding | Kind::ChannelTicket => {
                match attachment::decode(
                    bytes,
                    parent,
                    parent.id,
                    &self.limits(),
                    HostToViewer,
                    Reliable,
                )? {
                    attachment::Message::Binding(descriptor) if self.descriptor.is_none() => {
                        if self.display_selection_enabled()
                            && !self.display_choice.accepts(descriptor.binding)
                        {
                            return Err(Error::InvalidDisplay);
                        }
                        self.descriptor = Some(descriptor);
                        self.queue_attachment(attachment::Message::Accepted(
                            descriptor.binding.parent.id,
                        ))?;
                    }
                    attachment::Message::Ticket(grant)
                        if self.grant.is_none() && self.descriptor == Some(grant.descriptor) =>
                    {
                        self.grant = Some(grant);
                    }
                    _ => return Err(Error::InvalidControl),
                }
            }
            _ => return Err(Error::UnsupportedControl),
        }
        Ok(())
    }

    pub fn tick(&mut self, core: &mut BrowserSessionCore, now: u64) -> Result<(), Error> {
        self.live()?;
        self.check_observation(core, now)?;
        self.check_recovery_deadline(core, now)?;
        if self.receiver_decoder.is_some()
            && self
                .recovery
                .as_ref()
                .is_none_or(|r| self.decoder != Some(r.decoder))
            && let Some(receiver) = self.receiver.as_mut()
            && let Err(error) = receiver.tick(now)
        {
            self.delivery_failed(core, error, now)?;
        }
        self.discard_queued(core)?;
        self.sync_view(core, now)?;
        self.tick_cursor(core, now);
        if self.binding.is_some()
            && now >= self.next_clock_us
            && self.control_taken != Some(ControlPurpose::Clock)
            && !self
                .control
                .iter()
                .any(|queued| queued.purpose == ControlPurpose::Clock)
        {
            match core.begin_clock_probe(now) {
                Ok(bytes) => {
                    self.queue_control(bytes, ControlPurpose::Clock, false)?;
                    self.next_clock_us = now
                        .checked_add(CLOCK_INTERVAL_US)
                        .ok_or(Error::InvalidClock)?;
                }
                Err(fr_client::clock::Error::Busy) => {}
                Err(_) => return Err(Error::InvalidClock),
            }
        }
        Ok(())
    }
    pub fn take_control(&mut self) -> Result<Option<Vec<u8>>, Error> {
        self.live()?;
        if self.control_taken.is_some() {
            return Err(Error::InvalidState);
        }
        Ok(self
            .control
            .pop_front()
            .map(|queued| {
                self.control_taken = Some(queued.purpose);
                queued.bytes
            })
            .or_else(|| {
                self.cursor_ack.take().inspect(|_| {
                    self.control_taken = Some(ControlPurpose::Cursor);
                })
            }))
    }
    pub fn control_queued(&mut self, core: &mut BrowserSessionCore, now: u64) -> Result<(), Error> {
        self.live()?;
        match self.control_taken.take().ok_or(Error::InvalidState)? {
            ControlPurpose::Clock => core
                .clock_probe_queued(now)
                .map_err(|_| Error::InvalidClock)?,
            ControlPurpose::Selection => self.selected_queued = true,
            ControlPurpose::Admission => self.binding_queued = true,
            ControlPurpose::Display => self.display_choice.queued()?,
            ControlPurpose::Observation(nonce) => self
                .observation
                .as_mut()
                .ok_or(Error::InvalidState)?
                .response_queued(nonce, core.correlation(now), now)?,
            ControlPurpose::Plain | ControlPurpose::Cursor => {}
        }
        Ok(())
    }
    pub fn needs_video(&self) -> bool {
        self.grant.is_some() && !self.attach_taken && !self.closed
    }
    pub fn video_attach(&mut self) -> Result<Vec<u8>, Error> {
        self.live()?;
        if self.attach_taken {
            return Err(Error::InvalidState);
        }
        let grant = self.grant.ok_or(Error::InvalidState)?;
        let mut out = [0; attachment::GRANT_RECORD_BYTES];
        let n = attachment::encode(
            attachment::Message::Attach(grant),
            self.parent()?,
            &self.limits(),
            &mut out,
            ViewerToHost,
            Reliable,
        )?;
        self.attach_taken = true;
        Ok(out[..n].to_vec())
    }
    pub fn take_video_feedback(&mut self) -> Result<Option<Vec<u8>>, Error> {
        self.live()?;
        Ok(self.video_feedback.pop_front())
    }

    // One bounded dispatch owns frame reservation, configuration and delivery order.
    #[allow(clippy::too_many_lines)]
    pub fn receive_video(
        &mut self,
        core: &mut BrowserSessionCore,
        bytes: &[u8],
        now: u64,
    ) -> Result<&'static str, Error> {
        self.live()?;
        self.check_recovery_deadline(core, now)?;
        let binding = self.media_binding()?;
        let kind = browser::record_kind(bytes, browser::MAX_VIDEO_RECORD_BYTES, binding.parent.id)?;
        if !self.attached {
            let expected = self.grant.ok_or(Error::InvalidState)?;
            if !self.attach_taken
                || attachment::decode(
                    bytes,
                    self.parent()?,
                    binding.parent.id,
                    &self.limits(),
                    HostToViewer,
                    Reliable,
                )? != attachment::Message::Attached(expected)
            {
                return Err(Error::InvalidMedia);
            }
            core.attach_video_channel(self.parent()?, binding.parent.id, expected.credit_epoch)
                .map_err(|_| Error::InvalidMedia)?;
            core.update_mapping(binding.geometry, binding.viewport);
            self.attached = true;
            return Ok("");
        }
        if kind == Kind::DecoderConfiguration {
            if self.configuration.is_some() {
                return self.recovery_configuration(core, bytes, now);
            }
            let decoder::Message::Configuration(config) =
                decoder::decode(bytes, binding, &self.limits(), HostToViewer, Reliable)?
            else {
                return Err(Error::InvalidMedia);
            };
            crate::media_adapter::checked_configuration(
                config,
                binding.configuration.as_raw(),
                self.limits(),
            )?;
            let picture = self.checked_picture(config)?;
            let media_limits = self.media_limits()?;
            let mut receiver = ReceivePipeline::new(
                ReceiveConfig {
                    limits: media_limits,
                    bindings: MediaBindings::browser_wss(binding.parent.id)?,
                    epoch: MediaEpoch {
                        configuration: binding.configuration,
                        recovery: binding.recovery,
                    },
                    policy: ReceivePolicy::default(),
                },
                MediaBudget::new(&self.limits())?,
            )?;
            receiver.configure_frame_rate(config.fps)?;
            self.receiver = Some(receiver);
            self.configuration = Some(bytes.to_vec());
            self.picture = Some(picture);
            self.sync_view(core, now)?;
            return Ok(if self.configuration_ready() {
                "configuration"
            } else {
                ""
            });
        }
        if self
            .recovery
            .as_ref()
            .is_some_and(|recovery| !recovery.barrier)
        {
            return self.discard_old_media(core, kind, bytes);
        }
        if self.receiver_decoder.is_none() {
            return Err(Error::InvalidMedia);
        }
        let limits = self.media_limits()?;
        let (channel, descriptor) = match kind {
            Kind::Progress => {
                let record =
                    Record::decode(bytes, &limits, binding.parent.id, Channel::MediaConfig)?;
                let progress = fr_wire::decode_progress(record, &limits)?;
                if self
                    .last_announced
                    .is_none_or(|last| progress.descriptor.frame > last.frame)
                {
                    self.reserve(core, progress.descriptor)?;
                    self.last_announced = Some(progress.descriptor);
                } else if self.last_announced != Some(progress.descriptor) {
                    return Err(Error::InvalidMedia);
                }
                (Channel::MediaConfig, progress.descriptor)
            }
            Kind::Recovery => {
                let record = Record::decode(bytes, &limits, binding.parent.id, Channel::Recovery)?;
                let chunk = fr_wire::decode_recovery(record, &limits)?;
                let declared = self
                    .reservations
                    .iter()
                    .find(|r| r.descriptor.frame == chunk.frame)
                    .ok_or(Error::InvalidMedia)?
                    .descriptor;
                if declared.total_bytes != chunk.total_bytes
                    || declared.capture_micros != chunk.capture_micros
                    || declared.reference.is_some()
                {
                    return Err(Error::InvalidMedia);
                }
                (Channel::Recovery, declared)
            }
            Kind::Fragment => {
                let record = Record::decode(bytes, &limits, binding.parent.id, Channel::Video)?;
                (
                    Channel::Video,
                    fr_wire::decode_fragment(record, &limits)?.descriptor,
                )
            }
            _ => return Err(Error::InvalidMedia),
        };
        if channel != Channel::MediaConfig
            && !self.reservations.iter().any(|r| r.descriptor == descriptor)
        {
            return Err(Error::InvalidMedia);
        }
        let receiver = self.receiver.as_mut().ok_or(Error::InvalidState)?;
        if let Err(error) = receiver.receive(channel, bytes, now) {
            self.delivery_failed(core, error, now)?;
        }
        self.discard_queued(core)?;
        self.sync_view(core, now)?;
        Ok("media")
    }

    fn reserve(
        &mut self,
        core: &mut BrowserSessionCore,
        descriptor: FrameDescriptor,
    ) -> Result<(), Error> {
        let grant = self.grant.ok_or(Error::InvalidState)?;
        let charge = browser::frame_charge(descriptor.total_bytes)?;
        let occupied: u64 = self.reservations.iter().map(|r| r.charge).sum();
        if self.reservations.len() >= grant.picture_allowance as usize
            || occupied
                .checked_add(charge)
                .is_none_or(|total| total > grant.byte_allowance)
        {
            return Err(Error::QueueFull);
        }
        core.reserve_video_frame(core.active_video_generation(), descriptor.frame, charge)?;
        self.reservations.push(Reservation {
            descriptor,
            charge,
            submitted: false,
        });
        Ok(())
    }
    fn pressure(
        &mut self,
        record: Option<[u8; fr_wire::receiver_pressure::RECORD_BYTES]>,
    ) -> Result<(), Error> {
        if !self.closed
            && let Some(bytes) = record
        {
            self.queue_control(bytes.to_vec(), ControlPurpose::Plain, true)?;
        }
        Ok(())
    }
    fn discard_queued(&mut self, core: &mut BrowserSessionCore) -> Result<(), Error> {
        let generation = core.active_video_generation();
        let mut i = 0;
        while i < self.reservations.len() {
            let r = &self.reservations[i];
            let retained = self
                .receiver
                .as_ref()
                .is_some_and(|receiver| receiver.retains_frame(r.descriptor.frame));
            if !r.submitted && !retained {
                let frame = self.reservations.remove(i).descriptor.frame;
                let receipt = core.discard_received_frame(generation, frame)?;
                self.pressure(receipt)?;
            } else {
                i += 1;
            }
        }
        Ok(())
    }

    fn sync_view(&mut self, core: &mut BrowserSessionCore, now: u64) -> Result<(), Error> {
        let Some(receiver) = self.receiver.as_ref() else {
            return Ok(());
        };
        if let Some(clock) = core.correlation(now) {
            if let Some(view) = self.view.as_mut() {
                if clock.received_at_us() > view.clock_correlation().received_at_us() {
                    view.synchronize(clock, now)
                        .map_err(|_| Error::InvalidMedia)?;
                }
            } else {
                self.view = Some(
                    ViewTracker::new(
                        receiver,
                        clock,
                        fr_client::input::Policy::default().view_age_us,
                        now,
                    )
                    .map_err(|_| Error::InvalidMedia)?,
                );
            }
        }
        let sample = if let Some(view) = self.view.as_mut() {
            view.observe_receiver(receiver, now)
                .map_err(|_| Error::InvalidMedia)?;
            view.presented_sample(now).ok()
        } else {
            None
        };
        core.apply_view_sample(sample, now)
            .map_err(|_| Error::InvalidClock)
    }
    pub fn configuration_ready(&self) -> bool {
        self.configuration.is_some()
            && self.view.is_some()
            && self.decoder.is_none()
            && self
                .recovery
                .as_ref()
                .is_none_or(|recovery| recovery.barrier)
            && !self.closed
    }
    pub fn hide(&mut self) {
        if let Some(cursor) = self.cursor.as_mut() {
            cursor.hide();
        }
        if let Some(view) = self.view.as_mut() {
            view.hide();
        }
    }

    pub fn configuration_parameters(&self) -> Result<ConfigurationParameters<'_>, Error> {
        let bytes = self.configuration.as_ref().ok_or(Error::InvalidState)?;
        let binding = self.media_binding()?;
        let decoder::Message::Configuration(c) =
            decoder::decode(bytes, binding, &self.limits(), HostToViewer, Reliable)?
        else {
            return Err(Error::InvalidMedia);
        };
        let picture = self.picture.ok_or(Error::InvalidState)?;
        Ok(ConfigurationParameters {
            generation: binding.configuration.as_raw().to_string(),
            coded_width: c.coded_width,
            coded_height: c.coded_height,
            crop_width: c.crop_width,
            crop_height: c.crop_height,
            display_width: picture.display_width,
            display_height: picture.display_height,
            fps: c.fps,
            primaries: c.primaries,
            transfer: c.transfer,
            matrix: c.matrix,
            full_range: c.full_range,
            decoded_pictures: c.decoded_pictures,
            codec: c.codec,
            hvcc: c.hvcc,
        })
    }
    pub fn prepare_configuration(
        &mut self,
        core: &mut BrowserSessionCore,
    ) -> Result<PreparedConfiguration, Error> {
        self.live()?;
        if !self.configuration_ready() {
            return Err(Error::InvalidState);
        }
        let binding = self.media_binding()?;
        let bytes = self.configuration.as_ref().ok_or(Error::InvalidState)?;
        let decoder::Message::Configuration(c) =
            decoder::decode(bytes, binding, &self.limits(), HostToViewer, Reliable)?
        else {
            return Err(Error::InvalidMedia);
        };
        let config = crate::media_adapter::checked_configuration(
            c,
            binding.configuration.as_raw(),
            self.limits(),
        )?;
        let picture = self.picture.ok_or(Error::InvalidState)?;
        let p = core.admit_decoder_configuration(config, c.decoded_pictures, c.hvcc)?;
        self.decoder = Some(p.decoder);
        Ok(PreparedConfiguration {
            decoder: p.decoder.serial.to_string(),
            generation: p.generation.as_raw().to_string(),
            codec: p.codec_string,
            hvcc: p.hvcc,
            coded_width: p.coded_width,
            coded_height: p.coded_height,
            crop_width: p.crop_width,
            crop_height: p.crop_height,
            display_width: picture.display_width,
            display_height: picture.display_height,
        })
    }
    fn decoder(&self, serial: u64) -> Result<DecoderInstance, Error> {
        self.decoder
            .filter(|d| d.serial == serial)
            .ok_or(Error::InvalidMedia)
    }
    pub fn configured(
        &mut self,
        core: &mut BrowserSessionCore,
        serial: u64,
        now: u64,
    ) -> Result<(), Error> {
        let decoder = self.decoder(serial)?;
        self.live()?;
        self.check_observation(core, now)?;
        self.check_recovery_deadline(core, now)?;
        if self.receiver_decoder.is_some() {
            return Err(Error::InvalidState);
        }
        core.on_decoder_configured(decoder)?;
        let limits = self.limits();
        self.receiver_decoder = Some(
            self.receiver
                .as_mut()
                .ok_or(Error::InvalidState)?
                .bind_decoder(decoder.generation, &limits, now)?,
        );
        self.queue_video(decoder::Message::Configured)
    }
    pub fn take_chunk(
        &mut self,
        core: &mut BrowserSessionCore,
        now: u64,
    ) -> Result<Option<PreparedChunk>, Error> {
        self.live()?;
        self.check_recovery_deadline(core, now)?;
        if self
            .recovery
            .as_ref()
            .is_some_and(|recovery| !recovery.barrier || self.decoder == Some(recovery.decoder))
        {
            return Ok(None);
        }
        let Some(decoder) = self.decoder else {
            return Ok(None);
        };
        let Some(receiver_decoder) = self.receiver_decoder.as_ref() else {
            return Ok(None);
        };
        let receiver = self.receiver.as_mut().ok_or(Error::InvalidState)?;
        receiver_decoder.check(receiver)?;
        let picture = match receiver.take_decodable(now) {
            Ok(picture) => picture,
            Err(error) => {
                self.delivery_failed(core, error, now)?;
                return Ok(None);
            }
        };
        self.discard_queued(core)?;
        let Some(picture) = picture else {
            return Ok(None);
        };
        if self.next_callback >= MAX_CALLBACK {
            return Err(Error::InvalidMedia);
        }
        self.receiver_decoder
            .as_ref()
            .ok_or(Error::InvalidState)?
            .check_picture(&picture)?;
        let d = picture.descriptor();
        let inner = core.admit_reserved_video_chunk(
            core.active_video_generation(),
            decoder,
            d.frame,
            d.capture_micros,
            d.reference.is_none(),
            picture.bytes(),
        )?;
        self.reservations
            .iter_mut()
            .find(|r| r.descriptor == d)
            .ok_or(Error::InvalidMedia)?
            .submitted = true;
        self.next_callback += 1;
        let callback = self.next_callback;
        self.frames.push(NativeFrame {
            callback,
            decoder,
            picture,
            escaped: false,
            decoded: None,
        });
        Ok(Some(PreparedChunk { callback, inner }))
    }

    pub fn output(
        &mut self,
        core: &mut BrowserSessionCore,
        serial: u64,
        callback: u64,
        now: u64,
    ) -> Result<OutputReceipt, Error> {
        if self.quarantined {
            return Err(Error::MediaCleanup);
        }
        let decoder = self.decoder(serial)?;
        let index = self
            .frames
            .iter()
            .position(|f| f.decoder == decoder && f.callback == callback)
            .ok_or(Error::InvalidMedia)?;
        let descriptor = self.frames[index].picture.descriptor();
        let charged_bytes = browser::frame_charge(descriptor.total_bytes)?;
        core.retain_video_output(decoder, descriptor.frame)?;
        self.frames[index].escaped = true;
        let mut can_present = false;
        let mut first_decoded = false;
        // Once native custody escapes, always return its receipt so JavaScript
        // can report that exact VideoFrame's positive close, even on expiry.
        if !self.closed
            && self.check_observation(core, now).is_ok()
            && !self.recovery.as_ref().is_some_and(|r| r.decoder == decoder)
            && self.check_recovery_deadline(core, now).is_ok()
        {
            let accepted = core.on_frame_decoded(decoder, descriptor.frame);
            let receive = if accepted.is_ok() {
                self.receiver
                    .as_mut()
                    .ok_or(fr_media::delivery::DeliveryError::WrongState)
                    .and_then(|receiver| receiver.complete_decode(&self.frames[index].picture, now))
            } else {
                Err(fr_media::delivery::DeliveryError::DecodeFailed)
            };
            if let Ok(receipt) = receive {
                let frame = &mut self.frames[index];
                can_present =
                    now < frame.picture.display_deadline_us() || frame.picture.is_newest();
                frame.decoded = Some(receipt);
                self.last_decoded_frame = Some(descriptor.frame);
                first_decoded = !self.first_decoded;
                if first_decoded {
                    self.first_decoded = true;
                    self.recovery = None;
                    if self
                        .queue_video(decoder::Message::FirstDecoded {
                            frame: descriptor.frame,
                            decoder_micros: now,
                        })
                        .is_err()
                    {
                        self.close(core);
                        can_present = false;
                        first_decoded = false;
                    }
                }
            } else if self
                .begin_recovery(core, fr_wire::recovery_request::Reason::DecodeFailed, now)
                .is_err()
            {
                self.failed = true;
            }
            if self.discard_queued(core).is_err() {
                self.failed = true;
                can_present = false;
            }
        }
        Ok(OutputReceipt {
            decoder: serial.to_string(),
            generation: decoder.generation.as_raw().to_string(),
            callback,
            frame_id: descriptor.frame.to_string(),
            source_timestamp_us: descriptor.capture_micros.to_string(),
            charged_bytes,
            can_present,
            first_decoded,
        })
    }
    /// Final pre-draw check for one already escaped native output. The output
    /// callback's earlier permission is not authority for a later animation
    /// frame. Unknown/old callback identities are rejected before their clock
    /// can affect the live owner; actual disposal still uses the original receipt.
    pub fn can_present(
        &mut self,
        core: &mut BrowserSessionCore,
        serial: u64,
        callback: u64,
        now: u64,
    ) -> Result<bool, Error> {
        let decoder = self.decoder(serial)?;
        let index = self
            .frames
            .iter()
            .position(|f| f.decoder == decoder && f.callback == callback && f.escaped)
            .ok_or(Error::InvalidMedia)?;
        self.check_observation(core, now)?;
        self.check_recovery_deadline(core, now)?;
        let frame = &self.frames[index];
        Ok(
            !self.recovery.as_ref().is_some_and(|r| r.decoder == decoder)
                && frame.decoded.is_some()
                && frame.picture.is_live()
                && (now < frame.picture.display_deadline_us() || frame.picture.is_newest()),
        )
    }
    pub fn presented(
        &mut self,
        core: &mut BrowserSessionCore,
        serial: u64,
        callback: u64,
        now: u64,
        visible: bool,
    ) -> Result<(), Error> {
        if !visible {
            return Err(Error::InvalidMedia);
        }
        if !self.can_present(core, serial, callback, now)? {
            return Err(Error::InvalidMedia);
        }
        let decoder = self.decoder(serial)?;
        let frame = self
            .frames
            .iter_mut()
            .find(|f| f.decoder == decoder && f.callback == callback && f.escaped)
            .ok_or(Error::InvalidMedia)?;
        if !frame.picture.is_live() {
            return Err(Error::InvalidMedia);
        }
        let number = frame.picture.descriptor().frame;
        let receipt = frame.decoded.take().ok_or(Error::InvalidMedia)?;
        let view = self.view.as_mut().ok_or(Error::InvalidState)?;
        view.decoded(receipt, true, now)
            .map_err(|_| Error::InvalidMedia)?;
        // A late newest frame may be visible, but the canonical tracker keeps
        // it unqualified until genuinely newer evidence of that exact source.
        let _ = view.visible(number, now);
        core.on_frame_presented(decoder, number, now)?;
        self.sync_view(core, now)
    }
    fn release_receipt(
        core: &BrowserSessionCore,
        decoder: DecoderInstance,
        callback: u64,
        frame: u64,
        charge: u64,
    ) -> ReleaseReceipt {
        let (_, remaining_frames, remaining_bytes) = core.media_owner_counts();
        ReleaseReceipt {
            decoder: decoder.serial.to_string(),
            generation: decoder.generation.as_raw().to_string(),
            callback,
            frame_id: frame.to_string(),
            released_bytes: charge,
            remaining_frames,
            remaining_bytes,
        }
    }
    pub fn frame_closed(
        &mut self,
        core: &mut BrowserSessionCore,
        serial: u64,
        callback: u64,
        now: u64,
    ) -> Result<ReleaseReceipt, Error> {
        if self.quarantined {
            return Err(Error::MediaCleanup);
        }
        let decoder = self.decoder(serial)?;
        let position = self
            .frames
            .iter()
            .position(|f| f.decoder == decoder && f.callback == callback && f.escaped)
            .ok_or(Error::InvalidMedia)?;
        let mut frame = self.frames.remove(position);
        if !self.closed
            && let (Some(view), Some(receipt)) = (self.view.as_mut(), frame.decoded.take())
        {
            let _ = view.decoded(receipt, false, now);
        }
        let number = frame.picture.descriptor().frame;
        let reservation = self
            .reservations
            .iter()
            .position(|r| r.descriptor.frame == number)
            .ok_or(Error::InvalidMedia)?;
        let charge = self.reservations.remove(reservation).charge;
        // Native VideoFrame.close already succeeded. Drop the original compressed
        // receive allocation before returning the full reservation.
        drop(frame);
        let pressure = core.on_video_frame_closed(decoder, number)?;
        self.pressure(pressure)?;
        self.finish_recovery_disposal(core);
        Ok(Self::release_receipt(
            core, decoder, callback, number, charge,
        ))
    }
    pub fn decoder_closed(
        &mut self,
        core: &mut BrowserSessionCore,
        serial: u64,
    ) -> Result<Vec<ReleaseReceipt>, Error> {
        if self.quarantined {
            return Err(Error::MediaCleanup);
        }
        let decoder = self.decoder(serial)?;
        let mut released = Vec::with_capacity(self.frames.len());
        let mut i = 0;
        while i < self.frames.len() {
            if self.frames[i].decoder == decoder && !self.frames[i].escaped {
                let frame = self.frames.remove(i);
                let number = frame.picture.descriptor().frame;
                let position = self
                    .reservations
                    .iter()
                    .position(|r| r.descriptor.frame == number)
                    .ok_or(Error::InvalidMedia)?;
                let charge = self.reservations.remove(position).charge;
                released.push((frame.callback, number, charge));
                drop(frame);
            } else {
                i += 1;
            }
        }
        let records = core.on_decoder_closed(decoder)?;
        for record in records {
            self.pressure(Some(record))?;
        }
        self.finish_recovery_disposal(core);
        Ok(released
            .into_iter()
            .map(|(callback, frame, charge)| {
                Self::release_receipt(core, decoder, callback, frame, charge)
            })
            .collect())
    }
    pub fn reclaim(
        &mut self,
        core: &mut BrowserSessionCore,
        serial: u64,
        now: u64,
    ) -> Result<(), Error> {
        if self.recovery.as_ref().is_some_and(|recovery| {
            recovery.decoder.serial == serial
                && self
                    .decoder
                    .is_none_or(|decoder| decoder == recovery.decoder)
        }) {
            // Native error and close can both report the same original owner.
            // A duplicate cannot buy another recovery or extend its deadline.
            self.check_observation(core, now)?;
            return self.check_recovery_deadline(core, now);
        }
        let _ = self.decoder(serial)?;
        self.check_observation(core, now)?;
        match self.begin_recovery(core, fr_wire::recovery_request::Reason::DecodeFailed, now) {
            Ok(()) => Ok(()),
            Err(error) => {
                self.terminal_error = Some(error);
                self.close(core);
                Err(error)
            }
        }
    }
    pub fn retire_media(&mut self, core: &mut BrowserSessionCore) {
        // The player's initial configure fences an older media owner, if any.
        // It cannot close a session that has not constructed its first decoder.
        if self.decoder.is_some() && self.recovery.is_none() {
            self.close(core);
        }
    }
    pub fn quarantine(&mut self, core: &mut BrowserSessionCore) {
        self.quarantined = true;
        self.close(core);
    }
    pub fn close(&mut self, core: &mut BrowserSessionCore) {
        core.close();
        self.closed = true;
        self.cursor = None;
        self.cursor_ack = None;
        self.retired_cursor_views.clear();
        if let Some(view) = self.view.as_mut() {
            view.close();
        }
        self.control.clear();
        self.control_taken = None;
        self.video_feedback.clear();
        self.recovery = None;
        if let Some(binding) = self.receiver_decoder.as_mut() {
            binding.revoke();
        }
        if let Some(receiver) = self.receiver.as_mut() {
            receiver.close();
        }
        // Queued allocations were actually dropped. Submitted work stays with
        // its original native decoder/output even after this connection closes.
        let _ = self.discard_queued(core);
    }
    pub fn snapshot(&self, core: &BrowserSessionCore) -> MediaSnapshot {
        let (retained_decoders, inflight_frames, inflight_bytes) = core.media_owner_counts();
        MediaSnapshot {
            active_decoder: if self.closed {
                None
            } else {
                core.active_decoder().map(|d| d.serial.to_string())
            },
            retained_decoders,
            inflight_frames,
            inflight_bytes,
            quarantined: self.quarantined,
            stage: if self.quarantined {
                "quarantined"
            } else if self.closed {
                "closed"
            } else if self
                .recovery
                .as_ref()
                .is_some_and(|r| self.decoder == Some(r.decoder))
            {
                "needs_recovery"
            } else if self.recovery.as_ref().is_some_and(|r| !r.barrier) {
                "awaiting_recovery"
            } else {
                match core.snapshot().decoder_stage {
                    BrowserDecoderStage::AwaitingConfig => "awaiting_configuration",
                    BrowserDecoderStage::Configured { .. } => "configured",
                    BrowserDecoderStage::FirstFrameDecoded { .. } => "decoded",
                    BrowserDecoderStage::Presented { .. } => "submitted_to_canvas",
                    BrowserDecoderStage::NeedsRecovery { .. } => "needs_recovery",
                }
            },
        }
    }
}
