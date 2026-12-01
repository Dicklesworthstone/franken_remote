#![forbid(unsafe_code)]
//! Private media process, launched through parent-owned anonymous pipes.
//! There is deliberately no socket, tailnet API, certificate or input handling.
#[cfg(target_os = "linux")]
#[path = "media_worker/cursor.rs"]
mod cursor;
#[cfg(all(target_os = "macos", feature = "macos-media"))]
#[path = "media_worker/macos.rs"]
mod macos;
#[cfg(all(target_os = "macos", feature = "macos-host-audio"))]
#[path = "media_worker/macos_audio.rs"]
mod macos_audio;
#[cfg(all(windows, feature = "windows-host-media"))]
#[path = "media_worker/windows.rs"]
mod win;
#[cfg(all(windows, feature = "windows-host-audio"))]
#[path = "media_worker/windows_audio.rs"]
mod windows_audio;

#[cfg(target_os = "linux")]
mod linux {
    use fr_core::{ids::RecoveryGeneration, limits::ProtocolLimits};
    use fr_media::access_unit::FrameKind;
    use fr_media::worker::cursor::Observation;
    use fr_media::worker::presentation_snapshot::{Absent, Snapshot, Stamp};
    use fr_media::worker::{self, Backend, Configuration, Error, Kind, Record, Role, Sequence};
    use fr_native::{
        BgraFrame, CursorOverlay, EncodeBackend, FittedFrame, HevcDecoder, HevcEncoder,
        NativeError, OverlayPlacement, X11Screens, X11Surface, bind_worker_parent,
        capture::{CaptureOutput, ChangeAwareCapture},
    };
    use std::{
        fs::File,
        io,
        os::fd::{AsFd, BorrowedFd},
    };

    #[derive(Clone, Copy)]
    struct PendingPresentation {
        display: bool,
        stamp: Stamp,
    }

    #[derive(Clone, Copy)]
    enum Destination {
        Native(worker::presentation::X11Target),
        Fitted(worker::presentation::X11Target),
        Mapped(worker::presentation::MappedX11Target),
    }
    impl Destination {
        fn target(self) -> worker::presentation::X11Target {
            match self {
                Self::Native(target) | Self::Fitted(target) => target,
                Self::Mapped(target) => target.target(),
            }
        }
        fn sampling(
            self,
            configuration: Configuration,
            limits: ProtocolLimits,
        ) -> Result<(Option<FittedFrame>, OverlayPlacement), Error> {
            let (width, height) = (configuration.width, configuration.height);
            match self {
                Self::Native(_) => Ok((None, OverlayPlacement::Identity)),
                Self::Fitted(target) => {
                    let fitted =
                        FittedFrame::for_viewport(width, height, target, limits).map_err(native)?;
                    let placement = fitted.as_ref().map_or(OverlayPlacement::Identity, |frame| {
                        OverlayPlacement::Fitted {
                            fit: frame.placement(),
                            source_width: width,
                            source_height: height,
                        }
                    });
                    Ok((fitted, placement))
                }
                Self::Mapped(target) => {
                    let fitted = FittedFrame::for_mapped_viewport(width, height, target, limits)
                        .map_err(native)?;
                    let (source_width, source_height) = target.display_size();
                    Ok((
                        fitted,
                        OverlayPlacement::Fitted {
                            fit: target.fit(),
                            source_width,
                            source_height,
                        },
                    ))
                }
            }
        }
    }

    // Fixed bounded native inventory stays inline in the single worker owner.
    #[allow(clippy::large_enum_variant)]
    enum Media {
        Capture {
            source: ChangeAwareCapture,
            rate_reply: bool,
        },
        Present {
            surface: X11Surface,
            codec: HevcDecoder,
            pending: Option<PendingPresentation>,
            /// Recovery identity of the last accepted IDR, inherited by P pictures.
            recovery: Option<RecoveryGeneration>,
            fitted: Option<FittedFrame>,
            /// Original display-space mapping, even when no sampling copy is
            /// needed. Cursor coordinates never use rounded codec dimensions.
            placement: OverlayPlacement,
            /// The single client-rendered remote cursor (parent-supplied state).
            overlay: CursorOverlay,
            /// Last presented 1:1 picture, retained so a cursor move on a static
            /// desktop is re-composited without a new decode. Fit mode retains
            /// its output inside `FittedFrame` instead.
            last: Option<BgraFrame>,
            /// Exact video identity of the retained, successfully submitted image.
            /// Reference-only decoding and cursor movement never replace it.
            presented: Option<Stamp>,
        },
    }
    fn native(e: NativeError) -> Error {
        match e {
            NativeError::GeometryChanged => Error::GeometryChanged,
            NativeError::ObservationEnded => Error::ObservationEnded,
            NativeError::Unavailable | NativeError::DisplayUnavailable => Error::Unsupported,
            NativeError::Allocation => Error::Allocation,
            _ => Error::NativeFailure,
        }
    }
    fn capture_media(surface: X11Surface, configuration: Configuration) -> Result<Media, Error> {
        if surface.width() != configuration.width || surface.height() != configuration.height {
            return Err(Error::GeometryChanged);
        }
        let backend = match configuration.backend {
            Backend::Nvenc => EncodeBackend::Nvenc,
            Backend::Vaapi => EncodeBackend::Vaapi,
            Backend::SoftwareExplicit => EncodeBackend::SoftwareExplicit,
            Backend::VideoToolbox | Backend::MediaFoundation => return Err(Error::Unsupported),
        };
        let codec = HevcEncoder::new(
            configuration.codec()?,
            configuration.limits()?,
            backend,
            u32::from(configuration.fps),
            configuration.bitrate,
        )
        .map_err(native)?;
        let mut capture = ChangeAwareCapture::new(surface, codec);
        capture.enable_damage_tracking().map_err(native)?;
        capture.enable_settle_refinement().map_err(native)?;
        Ok(Media::Capture {
            source: capture,
            rate_reply: false,
        })
    }
    fn open(
        role: Role,
        configuration: Configuration,
        record: Option<&[u8]>,
        destination: Option<Destination>,
        input: BorrowedFd<'_>,
        output: BorrowedFd<'_>,
        observation: Option<(u32, u32)>,
    ) -> Result<Media, Error> {
        let limits = configuration.limits()?;
        let config = configuration.codec()?;
        Ok(match role {
            Role::Audio => return Err(Error::WrongRole),
            Role::Capture => {
                let surface = X11Surface::capture(None, limits).map_err(native)?;
                capture_media(surface, configuration)?
            }
            Role::Present => {
                let (fitted, placement) = destination
                    .map_or(Ok((None, OverlayPlacement::Identity)), |destination| {
                        destination.sampling(configuration, limits)
                    })?;
                let mut surface = match destination.map(Destination::target) {
                    Some(target) => X11Surface::present_in(None, target, limits),
                    None => X11Surface::presenter(
                        None,
                        configuration.width,
                        configuration.height,
                        limits,
                    ),
                }
                .map_err(native)?;
                if let Some((parent, descriptor)) = observation {
                    surface
                        .bind_observation(parent, descriptor)
                        .map_err(native)?;
                }
                // Create only the bounded slice pool before TSYNC. Remote
                // parameter sets are admitted and parsed after EVERY thread is
                // confined; no new thread or syscall permission is needed later.
                let prepared = HevcDecoder::prepare(config, limits).map_err(native)?;
                surface
                    .confine_decoder_process(input, output, io::stderr().as_fd())
                    .map_err(|_| Error::SandboxUnavailable)?;
                Media::Present {
                    surface,
                    codec: prepared
                        .configure(record.ok_or(Error::WrongState)?)
                        .map_err(native)?,
                    pending: None,
                    recovery: None,
                    fitted,
                    placement,
                    overlay: CursorOverlay::new(),
                    last: None,
                    presented: None,
                }
            }
        })
    }
    /// A pipe read can return a partial record. Re-enter original observation
    /// admission before EVERY subsequent read so a parent frozen midway through
    /// a header/pixel command cannot pin a stale displayed canvas indefinitely.
    struct GuardedInput<'a> {
        media: &'a mut Media,
        input: &'a mut File,
        failure: Option<Error>,
    }
    impl io::Read for GuardedInput<'_> {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            if bytes.is_empty() {
                return Ok(0);
            }
            if let Err(error) = self.media.wait_for_input(self.input.as_fd()) {
                self.failure = Some(error);
                return Err(io::Error::other("original observation ended"));
            }
            io::Read::read(self.input, bytes)
        }
    }

    struct GuardedOutput<'a> {
        media: &'a mut Media,
        output: &'a mut File,
        failure: Option<Error>,
    }
    impl io::Write for GuardedOutput<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.is_empty() {
                return Ok(0);
            }
            loop {
                if let Err(error) = self.media.wait_for_output(self.output.as_fd()) {
                    self.failure = Some(error);
                    return Err(io::Error::other("original observation ended"));
                }
                match io::Write::write(self.output, bytes) {
                    Err(error)
                        if matches!(
                            error.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) => {}
                    result => return result,
                }
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            // This is an unbuffered File, never StdoutLock/LineWriter.
            if let Err(error) = self.media.check_observation() {
                self.failure = Some(error);
                return Err(io::Error::other("original observation ended"));
            }
            Ok(())
        }
    }

    impl Media {
        fn check_observation(&mut self) -> Result<(), Error> {
            if let Self::Present { surface, .. } = self {
                surface.check_observation().map_err(native)?;
            }
            Ok(())
        }
        fn read_request(
            &mut self,
            input: &mut File,
            limits: &ProtocolLimits,
        ) -> Result<Option<Record>, Error> {
            let mut guarded = GuardedInput {
                media: self,
                input,
                failure: None,
            };
            let result = Record::read(&mut guarded, limits);
            guarded.failure.map_or(result, Err)
        }
        fn write_reply(
            &mut self,
            output: &mut File,
            reply: Record,
            limits: &ProtocolLimits,
        ) -> Result<(), Error> {
            let mut guarded = GuardedOutput {
                media: self,
                output,
                failure: None,
            };
            let result = reply.write(&mut guarded, limits);
            guarded.failure.map_or(result, Err)
        }
        fn wait_for_output(&mut self, output: BorrowedFd<'_>) -> Result<(), Error> {
            if let Self::Present { surface, .. } = self {
                while !surface
                    .wait_for_presentation_output(output)
                    .map_err(native)?
                {
                    surface.maintain_presentation().map_err(native)?;
                }
            }
            Ok(())
        }
        fn wait_for_input(&mut self, input: BorrowedFd<'_>) -> Result<(), Error> {
            if let Self::Present { surface, .. } = self {
                while !surface.wait_for_presentation_input(input).map_err(native)? {
                    // Repair only the original submitted drawable. No IPC reply,
                    // source timestamp, decode receipt, or visibility witness.
                    surface.maintain_presentation().map_err(native)?;
                }
            }
            Ok(())
        }

        fn poll(&mut self, verify: bool) -> Result<(Kind, Vec<u8>), Error> {
            match self {
                Self::Capture { source, rate_reply } => match source.poll_output() {
                    Ok(unit) if *rate_reply => Ok((
                        Kind::RateUnit,
                        worker::rate::unit_payload(&unit, source.stats().encoder_bitrate_bps)?,
                    )),
                    Ok(unit) => Ok((Kind::Unit, worker::unit_payload(&unit)?)),
                    Err(NativeError::NeedInput) => Ok((Kind::NeedInput, Vec::new())),
                    Err(e) => Err(native(e)),
                },
                Self::Present {
                    surface,
                    codec,
                    pending,
                    fitted,
                    placement,
                    overlay,
                    last,
                    presented,
                    ..
                } => {
                    // A reference-only Decode still completes the real HEVC
                    // picture, but never needs BGRA conversion or a display
                    // buffer. Keep this choice through NeedInput/Poll turns.
                    // The last presented pixels and cursor save-under remain
                    // untouched, and Decoded never becomes a visibility claim.
                    if pending.as_ref().is_some_and(|work| !work.display) {
                        return match codec.poll_reference() {
                            Ok(frame) => {
                                let work = pending.take().ok_or(Error::WrongState)?;
                                if work.stamp.frame != frame {
                                    return Err(Error::WrongState);
                                }
                                Ok((Kind::Decoded, frame.as_raw().to_be_bytes().to_vec()))
                            }
                            Err(NativeError::NeedInput) => Ok((Kind::NeedInput, Vec::new())),
                            Err(error) => Err(native(error)),
                        };
                    }
                    match codec.poll_output() {
                        Ok((frame, pixels)) => {
                            let work = pending.take().ok_or(Error::WrongState)?;
                            if !work.display || work.stamp.frame != frame {
                                return Err(Error::WrongState);
                            }
                            let place = *placement;
                            let mut pixels = pixels;
                            // The single client-rendered cursor is composited over a
                            // fresh copy of the decoded picture, then presented.
                            let shown = if let Some(fitted) = fitted {
                                let output = fitted.render_mut(&pixels).map_err(native)?;
                                overlay.composite_fresh(output, place).map_err(native)?;
                                &*output
                            } else {
                                overlay
                                    .composite_fresh(&mut pixels, place)
                                    .map_err(native)?;
                                &pixels
                            };
                            surface.present(shown).map_err(native)?;
                            // Explicit local verification mode only, never a remote peer option.
                            // Production does not read every presented frame back from the GPU/X server.
                            if verify
                                && surface.snapshot().map_err(native)?.pixels() != shown.pixels()
                            {
                                return Err(Error::NativeFailure);
                            }
                            // The previous retained picture (or a fitted frame's
                            // source) is no longer referenced: reuse its buffer.
                            if fitted.is_none() {
                                if let Some(previous) = last.replace(pixels) {
                                    codec.recycle(previous);
                                }
                            } else {
                                codec.recycle(pixels);
                            }
                            *presented = Some(work.stamp);
                            // This acknowledges X11 submission/synchronization, not optical visibility.
                            Ok((Kind::Presented, frame.as_raw().to_be_bytes().to_vec()))
                        }
                        Err(NativeError::NeedInput) => Ok((Kind::NeedInput, Vec::new())),
                        Err(e) => Err(native(e)),
                    }
                }
            }
        }
        /// Missing XFIXES or an unrepresentable image is a typed, NON-fatal
        /// state: remote cursor forwarding must never end capture.
        fn read_cursor(&mut self, limits: &ProtocolLimits) -> Result<(Kind, Vec<u8>), Error> {
            let Self::Capture {
                source: capture, ..
            } = self
            else {
                return Err(Error::WrongRole);
            };
            let typed = |observation: Observation<'_>| -> Result<(Kind, Vec<u8>), Error> {
                Ok((
                    Kind::CursorSnapshot,
                    worker::cursor::encode_observation(observation, limits)?,
                ))
            };
            match capture.capture_cursor() {
                Ok(snapshot) => {
                    let observation = snapshot.as_ref().map_or(Observation::Outside, |s| {
                        Observation::Inside(s.observation())
                    });
                    match worker::cursor::encode_observation(observation, limits) {
                        Ok(body) => Ok((Kind::CursorSnapshot, body)),
                        Err(Error::ResourceLimit) => typed(Observation::Unrepresentable),
                        Err(error) => Err(error),
                    }
                }
                Err(NativeError::NeedInput) => Ok((Kind::NeedInput, Vec::new())),
                Err(NativeError::Unavailable) => typed(Observation::Unsupported),
                Err(NativeError::InvalidConfiguration) => typed(Observation::Unrepresentable),
                Err(error) => Err(native(error)),
            }
        }
        /// Install the parent's client-rendered cursor and, once a picture was
        /// presented, re-composite the retained picture. Installed state only:
        /// not a decode, presentation receipt or visibility witness.
        fn cursor_overlay(
            &mut self,
            body: &[u8],
            limits: &ProtocolLimits,
            verify: bool,
        ) -> Result<(Kind, Vec<u8>), Error> {
            let Self::Present {
                surface,
                pending,
                fitted,
                placement,
                overlay,
                last,
                presented,
                ..
            } = self
            else {
                return Err(Error::WrongRole);
            };
            // Only between pictures; never interleaved with a decode.
            if pending.is_some() {
                return Err(Error::WrongState);
            }
            let update = worker::overlay::decode(body, limits)?;
            overlay.apply(&update).map_err(native)?;
            if presented.is_some() {
                let place = *placement;
                let retained = match fitted {
                    Some(fitted) => Some(fitted.output_mut()),
                    None => last.as_mut(),
                };
                if let Some(frame) = retained {
                    super::cursor::repaint(surface, overlay, frame, place).map_err(native)?;
                    if verify && surface.snapshot().map_err(native)?.pixels() != frame.pixels() {
                        return Err(Error::NativeFailure);
                    }
                }
            }
            Ok((Kind::CursorOverlayApplied, Vec::new()))
        }
        /// Copy only the already presented viewport. The source/frame stamp
        /// cannot advance through this request, a cursor update, or Decode.
        fn read_presentation(&mut self, body: &[u8]) -> Result<(Kind, Vec<u8>), Error> {
            let expected = Stamp::decode(body)?;
            let Self::Present {
                surface,
                pending,
                fitted,
                last,
                presented,
                ..
            } = self
            else {
                return Err(Error::WrongRole);
            };
            surface.check_observation().map_err(native)?;
            let absent = |reason: Absent| Ok((Kind::PresentationAbsent, reason.encode().to_vec()));
            if pending.is_some() {
                return absent(Absent::Busy);
            }
            let Some(stamp) = *presented else {
                return absent(Absent::NoFrame);
            };
            if stamp != expected {
                return absent(Absent::NotCurrent);
            }
            let retained = match fitted {
                Some(fitted) => &*fitted.output_mut(),
                None => match last.as_ref() {
                    Some(frame) => frame,
                    None => return absent(Absent::NoFrame),
                },
            };
            let encoded = Snapshot::encode(
                stamp,
                retained.width(),
                retained.height(),
                retained.pixels(),
            );
            surface.check_observation().map_err(native)?;
            match encoded {
                Ok(body) => Ok((Kind::PresentationPixels, body)),
                // Optional export cannot take down the live decoder because
                // its independent copy ceiling or allocation was unavailable.
                Err(Error::ResourceLimit | Error::Allocation) => absent(Absent::TooLarge),
                Err(error) => Err(error),
            }
        }
        fn handle(
            &mut self,
            request: Record,
            limits: &ProtocolLimits,
            verify: bool,
        ) -> Result<(Kind, Vec<u8>), Error> {
            match request.header.kind {
                Kind::ReadCursor => self.read_cursor(limits),
                Kind::ReadPresentation => self.read_presentation(request.body()),
                Kind::CursorOverlay => self.cursor_overlay(request.body(), limits, verify),
                Kind::CheckMonitor => {
                    let Self::Capture {
                        source: capture, ..
                    } = self
                    else {
                        return Err(Error::WrongRole);
                    };
                    capture.check_display().map_err(native)?;
                    Ok((Kind::MonitorValid, Vec::new()))
                }
                Kind::Capture | Kind::CaptureIfChanged | Kind::CaptureAtRate => {
                    let Self::Capture { source, rate_reply } = self else {
                        return Err(Error::WrongRole);
                    };
                    let with_rate = request.header.kind == Kind::CaptureAtRate;
                    let result = if with_rate {
                        let capture = worker::rate::Capture::decode(request.body())?;
                        source.capture_with_bitrate(
                            capture.frame,
                            capture.observed_micros,
                            capture.force_idr,
                            capture.only_if_changed,
                            capture.bitrate,
                        )
                    } else {
                        let (id, capture_lower_bound, force_idr) =
                            worker::parse_capture(request.body())?;
                        source.capture(
                            id,
                            capture_lower_bound,
                            force_idr,
                            request.header.kind == Kind::CaptureIfChanged,
                        )
                    };
                    match result {
                        Ok(CaptureOutput::Submitted) => {
                            // Only admitted work changes the response shape;
                            // NeedDrain cannot steal a prior result's rate tag.
                            *rate_reply = with_rate;
                            self.poll(verify)
                        }
                        Ok(CaptureOutput::Unchanged(evidence)) if with_rate => Ok((
                            Kind::RateUnchanged,
                            worker::rate::unchanged_payload(
                                evidence,
                                source.stats().encoder_bitrate_bps,
                            )?,
                        )),
                        Ok(CaptureOutput::Unchanged(evidence)) => {
                            Ok((Kind::Unchanged, evidence.encode()?))
                        }
                        Err(NativeError::NeedDrain) => Ok((Kind::NeedDrain, Vec::new())),
                        Err(e) => Err(native(e)),
                    }
                }
                Kind::Present | Kind::Decode => {
                    let Self::Present {
                        codec,
                        pending,
                        recovery,
                        ..
                    } = self
                    else {
                        return Err(Error::WrongRole);
                    };
                    if pending.is_some() {
                        return Ok((Kind::NeedDrain, Vec::new()));
                    }
                    let display = request.header.kind == Kind::Present;
                    let unit = worker::parse_unit(request.into_body(), limits)?;
                    let chain = match unit.kind() {
                        FrameKind::Idr { recovery } => recovery,
                        FrameKind::Predicted { .. } => (*recovery).ok_or(Error::WrongState)?,
                    };
                    let stamp = Stamp {
                        frame: unit.frame(),
                        configuration: unit.config_generation(),
                        recovery: chain,
                    };
                    match codec.submit(&unit) {
                        Ok(()) => {
                            *recovery = Some(chain);
                            *pending = Some(PendingPresentation { display, stamp });
                            self.poll(verify)
                        }
                        Err(NativeError::NeedDrain) => Ok((Kind::NeedDrain, Vec::new())),
                        Err(e) => Err(native(e)),
                    }
                }
                Kind::Poll => self.poll(verify),
                _ => Err(Error::WrongState),
            }
        }
    }
    type Initialized = (Configuration, Media, Kind, Vec<u8>);
    fn initialize(
        first: Record,
        role: Role,
        sequence: &mut Sequence,
        identity: &mut worker::Identity,
        input: &mut (impl io::Read + AsFd),
        output: &mut (impl io::Write + AsFd),
        observation: Option<(u32, u32)>,
    ) -> Result<Option<Initialized>, Error> {
        if first.header.kind == Kind::DiscoverCapture {
            if role != Role::Capture {
                return Err(Error::WrongRole);
            }
            return discover_screens(sequence, identity, input, output);
        }
        if first.header.kind == Kind::DiscoverMonitors {
            if role != Role::Capture {
                return Err(Error::WrongRole);
            }
            return discover(sequence, identity, input, output);
        }
        if role == Role::Audio {
            return Err(Error::WrongRole);
        }
        let (configuration, media, ready) = match (role, first.header.kind) {
            (Role::Capture, Kind::Configure) => {
                let c = Configuration::decode(first.body())?;
                (
                    c,
                    open(role, c, None, None, input.as_fd(), output.as_fd(), None)?,
                    Kind::Ready,
                )
            }
            (Role::Present, Kind::ConfigureDecoder) => {
                let (c, record) = Configuration::decode_decoder(first.body())?;
                (
                    c,
                    open(
                        role,
                        c,
                        Some(record),
                        None,
                        input.as_fd(),
                        output.as_fd(),
                        observation,
                    )?,
                    Kind::DecoderReady,
                )
            }
            (Role::Present, Kind::ConfigurePresentation) => {
                let (c, record, target) =
                    worker::presentation::X11Target::decode_decoder(first.body())?;
                (
                    c,
                    open(
                        role,
                        c,
                        Some(record),
                        Some(Destination::Native(target)),
                        input.as_fd(),
                        output.as_fd(),
                        observation,
                    )?,
                    Kind::PresentationReady,
                )
            }
            (Role::Present, Kind::ConfigureFittedPresentation) => {
                let (c, record, target) =
                    worker::presentation::X11Target::decode_fitted_decoder(first.body())?;
                (
                    c,
                    open(
                        role,
                        c,
                        Some(record),
                        Some(Destination::Fitted(target)),
                        input.as_fd(),
                        output.as_fd(),
                        observation,
                    )?,
                    Kind::FittedPresentationReady,
                )
            }
            (Role::Present, Kind::ConfigureMappedPresentation) => {
                let (c, record, target) =
                    worker::presentation::MappedX11Target::decode_decoder(first.body())?;
                (
                    c,
                    open(
                        role,
                        c,
                        Some(record),
                        Some(Destination::Mapped(target)),
                        input.as_fd(),
                        output.as_fd(),
                        observation,
                    )?,
                    Kind::MappedPresentationReady,
                )
            }
            _ => return Err(Error::WrongState),
        };
        Ok(Some((configuration, media, ready, first.into_body())))
    }
    fn discover_screens(
        sequence: &mut Sequence,
        identity: &mut worker::Identity,
        input: &mut impl io::Read,
        output: &mut impl io::Write,
    ) -> Result<Option<Initialized>, Error> {
        let limits = ProtocolLimits::ABSOLUTE;
        let screens = X11Screens::open(None, limits).map_err(native)?;
        Record::new(
            Kind::CaptureScreens,
            *identity,
            screens.catalog().encode(),
            &limits,
        )?
        .write(output, &limits)?;
        let request = Record::read(input, &limits)?.ok_or(Error::Io)?;
        sequence.accept(request.header)?;
        *identity = request.header.identity;
        match request.header.kind {
            Kind::Stop => {
                drop(screens);
                Record::new(Kind::Stopped, *identity, Vec::new(), &limits)?
                    .write(output, &limits)?;
                Ok(None)
            }
            Kind::ConfigureCapture => {
                let (configuration, screen) = worker::capture::parse_configuration(request.body())?;
                let surface = screens.select(screen).map_err(native)?;
                let media = capture_media(surface, configuration)?;
                Ok(Some((
                    configuration,
                    media,
                    Kind::CaptureReady,
                    request.into_body(),
                )))
            }
            _ => Err(Error::WrongState),
        }
    }
    #[cfg(not(feature = "linux-displays"))]
    fn discover(
        _: &mut Sequence,
        _: &mut worker::Identity,
        _: &mut impl io::Read,
        _: &mut impl io::Write,
    ) -> Result<Option<Initialized>, Error> {
        Err(Error::Unsupported)
    }
    #[cfg(feature = "linux-displays")]
    fn discover(
        sequence: &mut Sequence,
        identity: &mut worker::Identity,
        input: &mut impl io::Read,
        output: &mut impl io::Write,
    ) -> Result<Option<Initialized>, Error> {
        let limits = ProtocolLimits::ABSOLUTE;
        let selector = std::env::var("DISPLAY").map_err(|_| Error::Unsupported)?;
        let mut inventory =
            fr_native::displays::X11Inventory::open(&selector, limits).map_err(native)?;
        let catalog = inventory.catalog().map_err(native)?;
        Record::new(
            Kind::CaptureMonitors,
            *identity,
            worker::capture::monitors::encode_catalog(catalog, &limits)?,
            &limits,
        )?
        .write(output, &limits)?;
        loop {
            let request = Record::read(input, &limits)?.ok_or(Error::Io)?;
            sequence.accept(request.header)?;
            *identity = request.header.identity;
            match request.header.kind {
                Kind::CheckMonitor => {
                    inventory.revalidate().map_err(native)?;
                    Record::new(Kind::MonitorValid, *identity, Vec::new(), &limits)?
                        .write(output, &limits)?;
                }
                Kind::Stop => {
                    drop(inventory);
                    Record::new(Kind::Stopped, *identity, Vec::new(), &limits)?
                        .write(output, &limits)?;
                    return Ok(None);
                }
                Kind::ConfigureMonitor => {
                    let (c, selected) =
                        worker::capture::monitors::decode_configuration(request.body(), catalog)?;
                    let surface = inventory.select(selected.handle).map_err(native)?;
                    let backend = match c.backend {
                        Backend::Nvenc => EncodeBackend::Nvenc,
                        Backend::Vaapi => EncodeBackend::Vaapi,
                        Backend::SoftwareExplicit => EncodeBackend::SoftwareExplicit,
                        Backend::VideoToolbox | Backend::MediaFoundation => {
                            return Err(Error::Unsupported);
                        }
                    };
                    let codec = HevcEncoder::for_display(
                        c.codec()?,
                        c.limits()?,
                        backend,
                        u32::from(c.fps),
                        c.bitrate,
                        (selected.pixel_width, selected.pixel_height),
                    )
                    .map_err(native)?;
                    let mut capture = ChangeAwareCapture::selected(surface, codec);
                    capture.enable_damage_tracking().map_err(native)?;
                    capture.enable_settle_refinement().map_err(native)?;
                    // Configuration work can block; check topology again before Ready.
                    capture.check_display().map_err(native)?;
                    return Ok(Some((
                        c,
                        Media::Capture {
                            source: capture,
                            rate_reply: false,
                        },
                        Kind::MonitorReady,
                        request.into_body(),
                    )));
                }
                _ => return Err(Error::WrongState),
            }
        }
    }
    /// `--probe-encoder BACKEND`: open the locally selected encoder at the X
    /// root size, encode one forced IDR of a real capture, and pass it through
    /// the same SEI stripping and HEVC admission as a share. One content-free
    /// line on stdout; no protocol record, network or retained state.
    fn probe_encoder(backend: &str) -> Result<(u32, u32, usize), Error> {
        use fr_core::ids::CodecConfigurationGeneration;
        use fr_media::access_unit::FrameId;
        use std::time::{Duration, Instant};
        let backend = match backend {
            "nvenc" => Backend::Nvenc,
            "vaapi" => Backend::Vaapi,
            "software" => Backend::SoftwareExplicit,
            _ => return Err(Error::Malformed),
        };
        let limits = ProtocolLimits::ABSOLUTE;
        let surface = X11Surface::capture(None, limits).map_err(native)?;
        let configuration = Configuration {
            width: surface.width(),
            height: surface.height(),
            fps: 30,
            backend,
            bitrate: 8_000_000,
            max_access_unit_bytes: limits.max_encoded_access_unit_bytes(),
            generation: CodecConfigurationGeneration::INITIAL,
        };
        let Media::Capture {
            source: mut capture,
            ..
        } = capture_media(surface, configuration)?
        else {
            return Err(Error::WrongRole);
        };
        match capture
            .capture(FrameId::from_raw(1), 1, true, false)
            .map_err(native)?
        {
            CaptureOutput::Submitted => {}
            CaptureOutput::Unchanged(_) => return Err(Error::WrongState),
        }
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            match capture.poll_output() {
                Ok(unit) => {
                    return Ok((
                        configuration.width,
                        configuration.height,
                        unit.bytes().len(),
                    ));
                }
                Err(NativeError::NeedInput) if Instant::now() < until => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => return Err(native(error)),
            }
        }
    }
    /// The `--probe-encoder BACKEND --parent-pid PID` command line.
    fn run_probe(mut args: impl Iterator<Item = String>) -> Result<(), Error> {
        let backend = args.next().ok_or(Error::Malformed)?;
        if args.next().as_deref() != Some("--parent-pid") {
            return Err(Error::WrongState);
        }
        let parent = args
            .next()
            .ok_or(Error::WrongState)?
            .parse::<u32>()
            .map_err(|_| Error::WrongState)?;
        bind_worker_parent(parent).map_err(native)?;
        if args.next().is_some() {
            return Err(Error::Malformed);
        }
        match probe_encoder(&backend) {
            Ok((width, height, bytes)) => {
                println!("encoder_probe=admitted width={width} height={height} idr_bytes={bytes}");
                Ok(())
            }
            Err(error) => {
                println!("encoder_probe=refused reason={error}");
                Err(error)
            }
        }
    }
    pub fn run() -> Result<(), Error> {
        let mut args = std::env::args().skip(1);
        let first = args.next();
        if first.as_deref() == Some("--probe-encoder") {
            return run_probe(args);
        }
        let role = match first.as_deref() {
            Some("--capture") => Role::Capture,
            Some("--present") => Role::Present,
            Some("--audio") => Role::Audio,
            _ => return Err(Error::WrongRole),
        };
        if args.next().as_deref() != Some("--parent-pid") {
            return Err(Error::WrongState);
        }
        let parent = args
            .next()
            .ok_or(Error::WrongState)?
            .parse::<u32>()
            .map_err(|_| Error::WrongState)?;
        bind_worker_parent(parent).map_err(native)?;
        let mut verify = false;
        let mut observation = None;
        while let Some(argument) = args.next() {
            match argument.as_str() {
                "--verify-readback" if role == Role::Present && !verify => verify = true,
                "--observation-fd" if role == Role::Present && observation.is_none() => {
                    let descriptor = args
                        .next()
                        .ok_or(Error::Malformed)?
                        .parse::<u32>()
                        .map_err(|_| Error::Malformed)?;
                    observation = Some((parent, descriptor));
                }
                _ => return Err(Error::Malformed),
            }
        }
        let (stdin, stdout) = (io::stdin(), io::stdout());
        // StdinLock buffers reads and may hide a queued Stop from fd readiness.
        // Use one safely duplicated, unbuffered descriptor from the very first
        // record; never switch readers after bootstrap has prefetched bytes.
        let mut input = File::from(stdin.as_fd().try_clone_to_owned().map_err(|_| Error::Io)?);
        let mut output = stdout.lock();
        let absolute = ProtocolLimits::ABSOLUTE;
        let first = Record::read(&mut input, &absolute)?.ok_or(Error::Io)?;
        let mut identity = first.header.identity;
        let mut sequence = Sequence::new(identity.epoch)?;
        sequence.accept(first.header)?;
        if role == Role::Audio {
            // A separate role and process: no X11 surface, codec or input here.
            return crate::audio::serve(first, sequence, &mut input, &mut output);
        }
        // Keep audio's existing output owner above. Media replies use one raw
        // descriptor: confinement makes it nonblocking, so large snapshots can
        // yield back to original observation admission between partial writes.
        drop(output);
        let mut output = File::from(stdout.as_fd().try_clone_to_owned().map_err(|_| Error::Io)?);
        let initialized = initialize(
            first,
            role,
            &mut sequence,
            &mut identity,
            &mut input,
            &mut output,
            observation,
        );
        let Some((configuration, mut media, ready, body)) = (match initialized {
            Ok(value) => value,
            Err(error) => {
                Record::new(
                    Kind::Refused,
                    identity,
                    (error as u16).to_be_bytes().to_vec(),
                    &absolute,
                )?
                .write(&mut output, &absolute)?;
                return Err(error);
            }
        }) else {
            return Ok(());
        };
        let limits = configuration.limits()?;
        media.check_observation()?;
        media.write_reply(
            &mut output,
            Record::new(ready, identity, body, &limits)?,
            &limits,
        )?;
        loop {
            let Some(request) = media.read_request(&mut input, &limits)? else {
                break;
            };
            let identity = request.header.identity;
            sequence.accept(request.header)?;
            if request.header.kind == Kind::Stop {
                // Destroy foreign contexts before acknowledging a completed stop.
                drop(media);
                return Record::new(Kind::Stopped, identity, Vec::new(), &limits)?
                    .write(&mut output, &limits);
            }
            let response = media.handle(request, &limits, verify).and_then(|reply| {
                media.check_observation()?;
                Ok(reply)
            });
            match response {
                Ok((kind, body)) => {
                    media.write_reply(
                        &mut output,
                        Record::new(kind, identity, body, &limits)?,
                        &limits,
                    )?;
                }
                Err(error) => {
                    media.write_reply(
                        &mut output,
                        Record::new(
                            Kind::Refused,
                            identity,
                            (error as u16).to_be_bytes().to_vec(),
                            &limits,
                        )?,
                        &limits,
                    )?;
                    return Err(error);
                }
            }
        }
        // Parent death/pipe closure drops all native owners, even without Stop.
        Ok(())
    }

    #[cfg(test)]
    mod mapping_tests {
        use super::*;
        use fr_core::ids::CodecConfigurationGeneration;
        use worker::presentation::{Fit, MappedX11Target, X11Target};

        #[test]
        fn identity_sampling_still_maps_cursor_from_the_original_display() {
            let c = Configuration {
                width: 1920,
                height: 1080,
                fps: 30,
                backend: Backend::SoftwareExplicit,
                bitrate: 1_000_000,
                max_access_unit_bytes: 1024 * 1024,
                generation: CodecConfigurationGeneration::INITIAL,
            };
            let target = X11Target::new(1, 1920, 1080).unwrap();
            let mapped = MappedX11Target::new(target, 5120, 2880).unwrap();
            let (sample, placement) = Destination::Mapped(mapped)
                .sampling(c, c.limits().unwrap())
                .unwrap();
            assert!(
                sample.is_none(),
                "identity sampling must not copy the full picture"
            );
            assert_eq!(
                placement,
                OverlayPlacement::Fitted {
                    fit: Fit {
                        x: 0,
                        y: 0,
                        width: 1920,
                        height: 1080
                    },
                    source_width: 5120,
                    source_height: 2880,
                }
            );
            // Old IPC keeps its original native-pixel cursor contract.
            for destination in [Destination::Native(target), Destination::Fitted(target)] {
                let (sample, placement) = destination.sampling(c, c.limits().unwrap()).unwrap();
                assert!(sample.is_none());
                assert_eq!(placement, OverlayPlacement::Identity);
            }
        }

        #[test]
        fn rounded_and_shared_pictures_keep_one_immutable_cursor_rectangle() {
            let target =
                MappedX11Target::new(X11Target::new(1, 1582, 888).unwrap(), 5120, 2880).unwrap();
            let mut c = Configuration {
                width: 1582,
                height: 888,
                fps: 30,
                backend: Backend::SoftwareExplicit,
                bitrate: 1_000_000,
                max_access_unit_bytes: 1024 * 1024,
                generation: CodecConfigurationGeneration::INITIAL,
            };
            for (width, height) in [(1582, 888), (640, 360), (5120, 2880)] {
                c.width = width;
                c.height = height;
                let (sample, placement) = Destination::Mapped(target)
                    .sampling(c, c.limits().unwrap())
                    .unwrap();
                assert_eq!(sample.unwrap().placement(), target.fit());
                assert_eq!(
                    placement,
                    OverlayPlacement::Fitted {
                        fit: target.fit(),
                        source_width: 5120,
                        source_height: 2880
                    }
                );
            }
            c.height = 2882;
            assert!(
                Destination::Mapped(target)
                    .sampling(c, c.limits().unwrap())
                    .is_err()
            );
        }
    }
}
/// The audio role: one locally selected playback monitor, real Opus encode,
/// packets returned only to the parent's pulls. Built with `linux-audio`.
#[cfg(all(target_os = "linux", feature = "linux-audio"))]
mod audio {
    use fr_core::limits::ProtocolLimits;
    use fr_media::worker::{
        self, Error, Kind, Record, Sequence,
        audio::{Capture, encode_batch},
    };
    use fr_native::pulse::{Error as PulseError, source::PlaybackSource};
    use std::{io, time::Instant};

    fn typed(error: PulseError) -> Error {
        match error {
            // Missing server/monitor, a removed sink or a stream that never
            // started: a typed unavailable source, never a retry loop.
            PulseError::Selection
            | PulseError::Unavailable
            | PulseError::Expired
            | PulseError::DeviceChanged
            | PulseError::Suspended => Error::Unsupported,
            PulseError::Configuration => Error::Malformed,
            PulseError::Allocation => Error::Allocation,
            _ => Error::NativeFailure,
        }
    }
    fn refuse(
        output: &mut impl io::Write,
        identity: worker::Identity,
        error: Error,
    ) -> Result<(), Error> {
        let limits = ProtocolLimits::ABSOLUTE;
        Record::new(
            Kind::Refused,
            identity,
            (error as u16).to_be_bytes().to_vec(),
            &limits,
        )?
        .write(output, &limits)?;
        Err(error)
    }
    fn micros(origin: Instant) -> u64 {
        u64::try_from(origin.elapsed().as_micros()).unwrap_or(u64::MAX)
    }
    fn start(body: &[u8], origin: Instant) -> Result<PlaybackSource, Error> {
        let capture = Capture::decode(body)?;
        let mut source = PlaybackSource::connect(capture, micros(origin)).map_err(typed)?;
        // Blocking is confined to this worker process; the parent's own
        // deadline supervises it. Native startup has its own 2 s bound.
        while !source.poll_ready(micros(origin)).map_err(typed)? {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        Ok(source)
    }
    pub fn serve(
        first: Record,
        mut sequence: Sequence,
        input: &mut impl io::Read,
        output: &mut impl io::Write,
    ) -> Result<(), Error> {
        let limits = ProtocolLimits::ABSOLUTE;
        let origin = Instant::now();
        let identity = first.header.identity;
        if first.header.kind != Kind::ConfigureAudio {
            return refuse(output, identity, Error::WrongState);
        }
        let mut source = match start(first.body(), origin) {
            Ok(source) => source,
            Err(error) => return refuse(output, identity, error),
        };
        Record::new(Kind::AudioReady, identity, first.into_body(), &limits)?
            .write(output, &limits)?;
        while let Some(request) = Record::read(input, &limits)? {
            let identity = request.header.identity;
            sequence.accept(request.header)?;
            match request.header.kind {
                Kind::Stop => {
                    source.disconnect();
                    return Record::new(Kind::Stopped, identity, Vec::new(), &limits)?
                        .write(output, &limits);
                }
                Kind::ReadAudio => {
                    let result = source.pull(micros(origin)).map_err(typed).and_then(
                        |(packets, counters)| encode_batch(&packets, counters, source.capture()),
                    );
                    match result {
                        Ok(body) => Record::new(Kind::AudioPackets, identity, body, &limits)?
                            .write(output, &limits)?,
                        Err(error) => {
                            source.disconnect();
                            return refuse(output, identity, error);
                        }
                    }
                }
                _ => {
                    source.disconnect();
                    return refuse(output, identity, Error::WrongState);
                }
            }
        }
        // Parent death/pipe closure: the stream and encoder die with us.
        source.disconnect();
        Ok(())
    }
}
/// Without the audio build this role is a typed refusal, never a silent stub.
#[cfg(all(target_os = "linux", not(feature = "linux-audio")))]
mod audio {
    use fr_core::limits::ProtocolLimits;
    use fr_media::worker::{Error, Kind, Record, Sequence};
    use std::io;
    #[allow(clippy::needless_pass_by_value)] // Same signature as the real role.
    pub fn serve(
        first: Record,
        _: Sequence,
        _: &mut impl io::Read,
        output: &mut impl io::Write,
    ) -> Result<(), Error> {
        let limits = ProtocolLimits::ABSOLUTE;
        Record::new(
            Kind::Refused,
            first.header.identity,
            (Error::Unsupported as u16).to_be_bytes().to_vec(),
            &limits,
        )?
        .write(output, &limits)?;
        Err(Error::Unsupported)
    }
}
fn main() {
    #[cfg(target_os = "linux")]
    if let Err(error) = linux::run() {
        eprintln!("media_worker_refused={error}");
        std::process::exit(2);
    }
    #[cfg(all(target_os = "macos", feature = "macos-media"))]
    if let Err(error) = macos::run() {
        eprintln!("media_worker_refused={error}");
        std::process::exit(2);
    }
    #[cfg(all(windows, feature = "windows-host-media"))]
    if let Err(error) = win::run() {
        eprintln!("media_worker_refused={error}");
        std::process::exit(2);
    }
    #[cfg(not(any(
        target_os = "linux",
        all(target_os = "macos", feature = "macos-media"),
        all(windows, feature = "windows-host-media")
    )))]
    {
        eprintln!("media_worker_refused=UnsupportedPlatform");
        std::process::exit(2);
    }
}
