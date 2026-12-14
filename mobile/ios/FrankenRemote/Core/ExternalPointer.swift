import CoreGraphics

/// Translates an external mouse/trackpad's absolute position, physical button
/// transitions and native scroll deltas. It never interprets a pointer as a
/// finger, invents a tap/hold, retries refused input or generates momentum.
///
/// UIKit owns event delivery. This object owns only bounded gesture state:
/// three button contacts, one immutable drag mapping and one scroll anchor.
/// The existing Rust sink owns input permission, freshness and host cleanup.
final class ExternalPointer {
    struct Buttons: OptionSet {
        let rawValue: UInt8
        static let primary = Buttons(rawValue: 1)
        static let secondary = Buttons(rawValue: 2)
        static let middle = Buttons(rawValue: 4)
        static let supported: Buttons = [.primary, .secondary, .middle]
    }

    enum ContactPhase { case began, moved, ended, cancelled }
    enum ScrollPhase { case began, changed, ended, cancelled }

    /// UIKit callbacks are immediate input, not a queue that can acquire a
    /// fresh lifetime later. This local ingress bound does not grant control
    /// or replace Rust's source/view/deadline checks at submission.
    static let maximumSampleAge = 0.25

    private struct Contact {
        /// A UIKit contact identifier can be reused, including while
        /// another button in this chord remains held.
        var starts: [Int: Double]
        let mapper: PictureMapper
        var held: Buttons = []
        var last: CGPoint
        var time: Double
    }
    private struct Scroll {
        let began: Double
        let mapper: PictureMapper
        let anchor: CGPoint
        let precise: Bool
        let scale: Double
        var translation: CGPoint = .zero
        var time: Double
    }

    private weak var sink: InputSink?
    private var mapper = PictureMapper()
    private var controlling = false
    private var sampleFloor: Double?
    private var hoverTime: Double?
    private var contact: Contact?
    /// A refused/outside physical sequence cannot restart on movement.
    private var ignoringContact = false
    /// Cancellation of an accepted hold needs explicit physical all-up;
    /// cancellation of a rejected press has no such hold to fence.
    private var requiresButtonsUp = false
    private var scrolling: Scroll?

    var isDragging: Bool { contact?.held.isEmpty == false }
    var isScrolling: Bool { scrolling != nil }

    /// Release through the original sink before installing another session.
    /// Call retirePresentation first if that original frame is already stale.
    func replaceSink(_ next: InputSink?) {
        cancel()
        sink = next
        mapper = PictureMapper()
        controlling = false
        sampleFloor = nil
        hoverTime = nil
    }

    /// A new decoded frame in the same mapping is not a new gesture. A local
    /// resize/zoom or control transition does invalidate the old sequence.
    /// Source/view replacement must first call retirePresentation.
    func updatePresentation(_ next: PictureMapper, controlling nextControl: Bool, at time: Double) {
        if !Self.sameMapping(mapper, next) || controlling != nextControl {
            cancel()
            sampleFloor = time
            hoverTime = nil
        }
        mapper = next
        controlling = nextControl
    }

    /// Original Rust-owner teardown releases held host state. Never send an
    /// old button release or scroll remainder into a replacement presentation.
    func retirePresentation(at time: Double? = nil) {
        // Keep the physical all-up fence even though this owner's host holds
        // are Rust's to release. A later secondary contact must not recreate
        // a primary press that was still physically down during retirement.
        requiresButtonsUp = requiresButtonsUp || contact?.held.isEmpty == false
        ignoringContact = ignoringContact || contact != nil
        contact = nil
        scrolling = nil
        mapper = PictureMapper()
        controlling = false
        sampleFloor = time
        hoverTime = nil
    }

    /// Focus loss, a direct finger gesture or local viewport change stops
    /// external input while its original mapping is still current.
    func cancel(at time: Double? = nil) {
        let hadContact = contact != nil
        requiresButtonsUp = requiresButtonsUp || contact?.held.isEmpty == false
        releaseContact()
        endScroll()
        ignoringContact = ignoringContact || hadContact
        if let time { advanceSampleFloor(to: time) }
    }

    func hover(at location: CGPoint, buttons: Buttons = [], time: Double, now: Double) {
        guard controlling, contact == nil, accepts(time, now: now, after: hoverTime),
              buttons.intersection(.supported).isEmpty else { return }
        // A fresh native hover with no buttons establishes all-up even when
        // UIKit delivered the physical release to a different view/window.
        ignoringContact = false
        requiresButtonsUp = false
        // Hover must not reset a fractional scroll remainder or duplicate
        // pointer motion belonging to a physical drag.
        guard scrolling == nil, let point = mapper.toPicture(location), let sink else { return }
        hoverTime = time
        _ = sink.pointer(to: point)
    }

    func contact(_ phase: ContactPhase, id: Int, buttons rawButtons: Buttons,
                 at location: CGPoint, time: Double, now: Double) {
        let buttons = rawButtons.intersection(.supported)
        if phase == .cancelled {
            if let current = contact, let began = current.starts[id] {
                // Even a delayed cancellation must release this original
                // contact's confirmed holds. It creates no new action from
                // the cancelled location, and cannot touch a newer sequence.
                guard time.isFinite, now.isFinite, time <= now, time >= began, time >= current.time,
                      sampleFloor.map({ time > $0 }) != false else { return }
                cancel(at: now)
                if buttons.isEmpty {
                    ignoringContact = false
                    requiresButtonsUp = false
                }
            } else if contact == nil, ignoringContact,
                      !requiresButtonsUp || buttons.isEmpty,
                      accepts(time, now: now, after: nil) {
                // A rejected/outside sequence has no host hold to retain.
                ignoringContact = false
                requiresButtonsUp = false
                sampleFloor = now
                hoverTime = nil
            }
            return
        }
        if ignoringContact {
            if buttons.isEmpty, accepts(time, now: now, after: nil) {
                ignoringContact = false
                requiresButtonsUp = false
            }
            return
        }
        guard controlling, let sink else { return }
        switch phase {
        case .began:
            // A stale new edge or duplicate begin cannot cancel some other
            // currently held contact.
            guard contact?.starts[id] == nil,
                  accepts(time, now: now, after: contact?.time) else { return }
            if var current = contact {
                guard current.starts.count < 3 else { rejectContact(at: now); return }
                current.starts[id] = time
                contact = current
            } else {
                guard !buttons.isEmpty, let point = mapper.toPicture(location) else {
                    ignoringContact = !buttons.isEmpty
                    if ignoringContact { advanceSampleFloor(to: now) }
                    return
                }
                endScroll()
                contact = Contact(starts: [id: time], mapper: mapper, last: point, time: time)
            }
        case .moved, .ended:
            // Check identity and its immutable begin time BEFORE refusing a
            // stale sample. A predecessor must never release a successor,
            // even when UIKit reuses a secondary id inside the same chord.
            guard let current = contact, let began = current.starts[id],
                  time >= began else { return }
            guard accepts(time, now: now, after: current.time) else { rejectContact(at: now); return }
        case .cancelled:
            return
        }

        guard var current = contact else { return }
        guard let point = current.mapper.toPicture(location) else { rejectContact(at: now); return }
        current.time = time
        if phase == .ended { current.starts.removeValue(forKey: id) }
        let desired: Buttons = current.starts.isEmpty ? [] : buttons
        let removed = current.held.subtracting(desired)
        let added = desired.subtracting(current.held)
        var positioned = false
        // Button transitions already carry their absolute position. Releases
        // precede new presses and only confirmed presses become our holds.
        for (mask, button) in Self.buttonOrder where removed.contains(mask) {
            let status = sink.button(button, pressed: false, at: point)
            current.held.remove(mask)
            contact = current
            guard Self.accepted(status) else { refuseContact(status, at: now); return }
            positioned = true
        }
        for (mask, button) in Self.buttonOrder where added.contains(mask) {
            let status = sink.button(button, pressed: true, at: point)
            // Pending means another producer already holds this button; it
            // does not transfer ownership of that press to this gesture.
            guard status == .sent else { refuseContact(status, at: now); return }
            current.held.insert(mask)
            contact = current
            positioned = true
        }
        if !positioned, phase == .moved {
            let status = sink.pointer(to: point)
            guard Self.accepted(status) else { refuseContact(status, at: now); return }
        }
        current.last = point
        current.time = time
        contact = current.starts.isEmpty ? nil : current
    }

    /// The recognizer's cumulative translation is consumed exactly once.
    /// UIKit has already applied the device's natural-scroll preference:
    /// positive content translation means negative protocol scroll distance.
    /// Select the negotiated unit and sensitivity once, at gesture begin.
    func scroll(_ phase: ScrollPhase, translation: CGPoint, at location: CGPoint,
                time: Double, now: Double, pointsPerLine: Double = 18, preciseScale: Double = 1) {
        if let current = scrolling, phase != .began, time < current.began {
            // A delayed predecessor completion cannot clear this gesture's
            // fractional accumulator or consume its current translation.
            return
        }
        if phase == .cancelled {
            guard let current = scrolling,
                  time.isFinite, now.isFinite, time <= now, time >= current.began,
                  sampleFloor.map({ time > $0 }) != false else { return }
            endScroll()
            return
        }
        guard controlling, let sink else { endScroll(); return }
        if phase == .began {
            // A duplicate begin must not reset fractional state and resend
            // its first delta. A new gesture follows an end or cancellation.
            guard scrolling == nil else { return }
            guard contact == nil, !ignoringContact,
                  accepts(time, now: now, after: nil),
                  let anchor = mapper.toPicture(location),
                  pointsPerLine.isFinite, pointsPerLine > 0,
                  preciseScale.isFinite, preciseScale > 0 else { return }
            let precise = sink.supportsPixelScroll
            scrolling = Scroll(began: time, mapper: mapper, anchor: anchor, precise: precise,
                               scale: precise ? preciseScale : 1 / pointsPerLine, time: time)
        }
        guard var current = scrolling else { return }
        guard accepts(time, now: now, after: current.time),
              current.mapper.toPicture(location) != nil,
              translation.x.isFinite, translation.y.isFinite else { endScroll(); return }
        let dx = -Double(translation.x - current.translation.x) * current.scale
        let dy = -Double(translation.y - current.translation.y) * current.scale
        guard dx.isFinite, dy.isFinite else { endScroll(); return }
        current.translation = translation
        current.time = time
        scrolling = current
        if dx != 0 || dy != 0 {
            let status = current.precise
                ? sink.scrollPixels(dx: dx, dy: dy, at: current.anchor)
                : sink.scroll(dx: dx, dy: dy, at: current.anchor)
            // Refusal consumes the gesture. Never fall through to another
            // unit, resume on a later grant, or replay the lost delta.
            guard Self.accepted(status) else { endScroll(); return }
        }
        if phase == .ended { endScroll() }
    }

    private func accepts(_ time: Double, now: Double, after previous: Double?) -> Bool {
        time.isFinite && now.isFinite && time <= now
            && now - time < Self.maximumSampleAge
            && sampleFloor.map { time > $0 } != false
            && previous.map { time >= $0 } != false
    }

    private static func sameMapping(_ a: PictureMapper, _ b: PictureMapper) -> Bool {
        a.viewSize == b.viewSize && a.insets == b.insets
            && a.picture == b.picture && a.display == b.display
            && a.deviceScale == b.deviceScale && a.zoom == b.zoom
            && a.center == b.center && a.resting == b.resting
    }

    private static let buttonOrder: [(Buttons, PointerButton)] = [
        (.primary, .primary), (.secondary, .secondary), (.middle, .middle)
    ]

    private static func accepted(_ status: InputStatus) -> Bool {
        status == .sent || status == .pending
    }

    private func endScroll() {
        guard scrolling != nil else { return }
        scrolling = nil
        sink?.scrollEnded()
    }

    private func releaseContact() {
        guard let current = contact else { return }
        contact = nil
        for (mask, button) in Self.buttonOrder where current.held.contains(mask) {
            let status = sink?.button(button, pressed: false, at: current.last)
            // Original-owner cleanup handles a lost grant. No dependent
            // release is attempted against whatever might replace it.
            if let status, !Self.accepted(status) { break }
        }
    }

    private func rejectContact(at time: Double) {
        requiresButtonsUp = requiresButtonsUp || contact?.held.isEmpty == false
        releaseContact()
        ignoringContact = true
        advanceSampleFloor(to: time)
    }

    private func refuseContact(_ status: InputStatus, at time: Double) {
        requiresButtonsUp = requiresButtonsUp || contact?.held.isEmpty == false
        switch status {
        case .notControlled, .controlLost, .closed, .stale:
            // Rust has retired this authority and owns all held-state cleanup.
            contact = nil
        default:
            releaseContact()
        }
        ignoringContact = true
        advanceSampleFloor(to: time)
    }

    private func advanceSampleFloor(to time: Double) {
        guard time.isFinite else { return }
        // All-up evidence must follow the cancellation/refusal whose
        // physical buttons it clears, even within the short ingress bound.
        sampleFloor = max(sampleFloor ?? time, time)
        hoverTime = nil
    }
}
