import CoreGraphics
import XCTest
@testable import FrankenRemote

/// Deterministic UI translation only. These tests do not claim hardware
/// delivery, a Rust grant, or an observed host/application effect.
final class ExternalPointerTests: XCTestCase {
    private let center = CGPoint(x: 100, y: 100)

    private func mapping() -> PictureMapper {
        PictureMapper(viewSize: CGSize(width: 200, height: 200),
                      picture: CGSize(width: 1000, height: 1000))
    }

    private func fixture(precise: Bool = false) -> (ExternalPointer, RecordingSink) {
        let sink = RecordingSink()
        sink.supportsPixelScroll = precise
        let pointer = ExternalPointer()
        pointer.replaceSink(sink)
        pointer.updatePresentation(mapping(), controlling: true, at: 0)
        return (pointer, sink)
    }

    private func contact(_ pointer: ExternalPointer, _ phase: ExternalPointer.ContactPhase,
                         id: Int = 1, buttons: ExternalPointer.Buttons = .primary,
                         at location: CGPoint? = nil, time: Double = 1) {
        pointer.contact(phase, id: id, buttons: buttons, at: location ?? center, time: time, now: time)
    }

    private func scroll(_ pointer: ExternalPointer, _ phase: ExternalPointer.ScrollPhase,
                        _ translation: CGPoint, at location: CGPoint? = nil, time: Double = 1) {
        pointer.scroll(phase, translation: translation, at: location ?? center, time: time, now: time)
    }

    func testHoverUsesAbsolutePictureCoordinatesWithoutClicking() {
        let (pointer, sink) = fixture()
        pointer.hover(at: CGPoint(x: 40, y: 120), time: 1, now: 1)
        XCTAssertEqual(sink.calls, [.pointer(CGPoint(x: 200, y: 600))])
        pointer.cancel(at: 2)
        XCTAssertEqual(sink.buttons.count, 0)
    }

    func testHoverRefusesBarsSafeAreaAndHalfOpenEdgesWithoutClamping() {
        let (pointer, sink) = fixture()
        var mapper = PictureMapper(viewSize: CGSize(width: 200, height: 300),
                                   insets: Insets(top: 20, bottom: 80),
                                   picture: CGSize(width: 1000, height: 500))
        mapper.setGeometry(viewSize: mapper.viewSize, insets: mapper.insets, deviceScale: 2)
        pointer.updatePresentation(mapper, controlling: true, at: 1)
        let image = mapper.imageRect
        for point in [CGPoint(x: image.minX - 1, y: image.midY),
                      CGPoint(x: image.maxX, y: image.midY),
                      CGPoint(x: image.midX, y: image.minY - 1),
                      CGPoint(x: image.midX, y: image.maxY),
                      CGPoint(x: CGFloat.infinity, y: 50)] {
            pointer.hover(at: point, time: 2, now: 2)
        }
        XCTAssertTrue(sink.calls.isEmpty)
        pointer.hover(at: CGPoint(x: image.minX, y: image.minY), time: 3, now: 3)
        XCTAssertEqual(sink.pointers, [CGPoint(x: 0, y: 0)])
    }

    func testPrimaryPressIsImmediateAndDragEndsExactlyOnce() {
        let (pointer, sink) = fixture()
        contact(pointer, .began)
        XCTAssertEqual(sink.calls, [.button(.primary, true, CGPoint(x: 500, y: 500))])
        XCTAssertTrue(pointer.isDragging)
        contact(pointer, .moved, at: CGPoint(x: 120, y: 140), time: 2)
        contact(pointer, .ended, buttons: [], at: CGPoint(x: 120, y: 140), time: 3)
        contact(pointer, .ended, buttons: [], time: 4)
        pointer.cancel()
        XCTAssertEqual(sink.calls, [
            .button(.primary, true, CGPoint(x: 500, y: 500)),
            .pointer(CGPoint(x: 600, y: 700)),
            .button(.primary, false, CGPoint(x: 600, y: 700))
        ])
        XCTAssertFalse(pointer.isDragging)
    }

    func testSecondaryAndMiddleRemainDistinctPhysicalButtons() {
        let (pointer, sink) = fixture()
        contact(pointer, .began, buttons: .secondary)
        contact(pointer, .ended, buttons: [], time: 2)
        contact(pointer, .began, id: 2, buttons: .middle, time: 3)
        contact(pointer, .ended, id: 2, buttons: [], time: 4)
        let point = CGPoint(x: 500, y: 500)
        XCTAssertEqual(sink.buttons, [
            .button(.secondary, true, point), .button(.secondary, false, point),
            .button(.middle, true, point), .button(.middle, false, point)
        ])
    }

    func testButtonChordsReleaseOnlyTheirOwnConfirmedTransitions() {
        let (pointer, sink) = fixture()
        contact(pointer, .began)
        contact(pointer, .began, id: 2, buttons: [.primary, .secondary], time: 2)
        contact(pointer, .ended, id: 1, buttons: .secondary, time: 3)
        contact(pointer, .moved, id: 2, buttons: .secondary, time: 4)
        contact(pointer, .ended, id: 2, buttons: [], time: 5)
        let point = CGPoint(x: 500, y: 500)
        XCTAssertEqual(sink.buttons, [
            .button(.primary, true, point), .button(.secondary, true, point),
            .button(.primary, false, point), .button(.secondary, false, point)
        ])
    }

    func testContactStorageIsBoundedAndOverflowCancelsTheOriginalHold() {
        let (pointer, sink) = fixture()
        for id in 1...4 { contact(pointer, .began, id: id, time: Double(id)) }
        XCTAssertEqual(sink.buttons.count, 2)
        XCTAssertFalse(pointer.isDragging)
        contact(pointer, .moved, id: 4, time: 5)
        XCTAssertEqual(sink.buttons.count, 2)
    }

    func testUnknownButtonsAndUnknownOrDuplicateContactsCannotInventPresses() {
        let (pointer, sink) = fixture()
        contact(pointer, .began, buttons: ExternalPointer.Buttons(rawValue: 128))
        contact(pointer, .moved, id: 9)
        contact(pointer, .ended, id: 9, buttons: [])
        XCTAssertTrue(sink.calls.isEmpty)
        contact(pointer, .began, time: 2)
        contact(pointer, .began, time: 3)
        XCTAssertEqual(sink.buttons.count, 1)
    }

    func testLeavingPictureReleasesAtLastValidPointAndNeverRestartsOnReentry() {
        let (pointer, sink) = fixture()
        contact(pointer, .began)
        contact(pointer, .moved, at: CGPoint(x: 120, y: 140), time: 2)
        contact(pointer, .moved, at: CGPoint(x: 200, y: 140), time: 3)
        contact(pointer, .moved, time: 4)
        XCTAssertEqual(sink.buttons.last, .button(.primary, false, CGPoint(x: 600, y: 700)))
        XCTAssertEqual(sink.buttons.count, 2)
        XCTAssertEqual(sink.pointers.count, 1)
        contact(pointer, .ended, buttons: [], time: 5)
        contact(pointer, .began, id: 2, time: 6)
        XCTAssertEqual(sink.buttons.count, 3, "only a new physical press can start again")
    }

    func testCancelledContactDoesNotUseItsLocationOrReplayItsFinalMovement() {
        let (pointer, sink) = fixture()
        contact(pointer, .began)
        contact(pointer, .cancelled, at: CGPoint(x: -500, y: -500), time: 2)
        contact(pointer, .moved, time: 3)
        contact(pointer, .ended, buttons: [], time: 4)
        XCTAssertEqual(sink.buttons, [
            .button(.primary, true, CGPoint(x: 500, y: 500)),
            .button(.primary, false, CGPoint(x: 500, y: 500))
        ])
        XCTAssertTrue(sink.pointers.isEmpty)
    }

    func testCancellationClosesAnOutsideOrRefusedSequence() {
        let (pointer, sink) = fixture()
        contact(pointer, .began, at: CGPoint(x: -1, y: -1))
        contact(pointer, .cancelled, time: 2)
        contact(pointer, .began, id: 2, time: 3)
        XCTAssertEqual(sink.buttons.count, 1)
        contact(pointer, .ended, id: 2, buttons: [], time: 4)
        sink.buttonResult = .busy
        contact(pointer, .began, id: 3, time: 5)
        contact(pointer, .cancelled, id: 3, time: 6)
        sink.buttonResult = .sent
        contact(pointer, .began, id: 4, time: 7)
        XCTAssertEqual(sink.buttons.count, 4)
        XCTAssertTrue(pointer.isDragging)
    }

    func testOldCancellationCannotCloseANewerContactWithAReusedIdentifier() {
        let (pointer, sink) = fixture()
        contact(pointer, .began)
        pointer.retirePresentation(at: 2)
        pointer.updatePresentation(mapping(), controlling: true, at: 3)
        contact(pointer, .ended, buttons: [], time: 3.5)
        contact(pointer, .began, time: 4)
        pointer.contact(.cancelled, id: 1, buttons: [], at: center, time: 2, now: 4)
        XCTAssertEqual(sink.buttons.count, 2)
        XCTAssertTrue(pointer.isDragging)
    }

    func testLocalCancellationCannotReconstructAStillHeldButtonFromANewChord() {
        let (pointer, sink) = fixture()
        contact(pointer, .began)
        pointer.cancel(at: 2)
        contact(pointer, .began, id: 2, buttons: [.primary, .secondary], time: 3)
        contact(pointer, .ended, id: 2, buttons: .primary, time: 4)
        XCTAssertEqual(sink.buttons.count, 2, "the old primary press must stay released")
        contact(pointer, .ended, buttons: [], time: 5)
        contact(pointer, .began, id: 3, time: 6)
        XCTAssertEqual(sink.buttons.count, 3)
    }

    func testRepeatedCancellationWithAHeldMaskCannotRemoveTheAllUpFence() {
        let (pointer, sink) = fixture()
        contact(pointer, .began)
        contact(pointer, .cancelled, time: 2)
        contact(pointer, .cancelled, time: 3)
        contact(pointer, .began, id: 2, buttons: [.primary, .secondary], time: 4)
        XCTAssertEqual(sink.buttons.count, 2)
        pointer.hover(at: center, buttons: [], time: 5, now: 5)
        contact(pointer, .began, id: 3, time: 6)
        XCTAssertEqual(sink.buttons.count, 3)
    }

    func testAllUpEvidenceBeforeARejectedDragCannotReopenItsPhysicalHold() {
        for refusedBySink in [false, true] {
            let (pointer, sink) = fixture()
            contact(pointer, .began)
            if refusedBySink { sink.pointerResult = .busy }
            contact(pointer, .moved, at: refusedBySink ? center : CGPoint(x: -1, y: -1), time: 1.1)
            sink.pointerResult = .sent
            let count = sink.calls.count
            // Both callbacks are younger than the ingress bound, but were
            // captured before the rejection established its all-up fence.
            pointer.hover(at: center, buttons: [], time: 1.05, now: 1.2)
            pointer.contact(.ended, id: 9, buttons: [], at: center, time: 1.05, now: 1.2)
            contact(pointer, .began, id: 2, buttons: [.primary, .secondary], time: 1.21)
            XCTAssertEqual(sink.calls.count, count)
            pointer.hover(at: center, buttons: [], time: 1.3, now: 1.3)
            contact(pointer, .began, id: 3, time: 1.4)
            XCTAssertTrue(pointer.isDragging)
        }
    }

    func testOldAllUpHoverCannotTurnAnOutsidePressIntoAChordPress() {
        let (pointer, sink) = fixture()
        contact(pointer, .began, at: CGPoint(x: -1, y: -1), time: 1)
        pointer.hover(at: center, buttons: [], time: 0.99, now: 1.1)
        contact(pointer, .began, id: 2, buttons: [.primary, .secondary], time: 1.2)
        XCTAssertTrue(sink.calls.isEmpty)
        contact(pointer, .ended, id: 2, buttons: [], time: 1.3)
        contact(pointer, .began, id: 3, time: 1.4)
        XCTAssertEqual(sink.buttons.count, 1)
    }

    func testFreshButtonFreeHoverClearsAReleaseDeliveredOutsideTheView() {
        let (pointer, sink) = fixture()
        contact(pointer, .began)
        pointer.cancel(at: 2)
        pointer.hover(at: center, buttons: .primary, time: 3, now: 3)
        contact(pointer, .began, id: 2, buttons: [.primary, .secondary], time: 4)
        XCTAssertEqual(sink.buttons.count, 2)
        XCTAssertTrue(sink.pointers.isEmpty)
        pointer.hover(at: center, buttons: [], time: 5, now: 5)
        contact(pointer, .began, id: 3, time: 6)
        XCTAssertEqual(sink.buttons.count, 3)
        XCTAssertEqual(sink.pointers.count, 1)
    }

    func testDelayedCancellationOnlyReleasesTheOriginalConfirmedHold() {
        let (pointer, sink) = fixture()
        contact(pointer, .began)
        pointer.contact(.cancelled, id: 1, buttons: [], at: CGPoint(x: 500, y: 500),
                        time: 2, now: 3)
        XCTAssertEqual(sink.buttons, [
            .button(.primary, true, CGPoint(x: 500, y: 500)),
            .button(.primary, false, CGPoint(x: 500, y: 500))
        ])
        XCTAssertTrue(sink.pointers.isEmpty)
    }

    func testStaleFutureAndNonfiniteNativeSamplesAreNotNewInput() {
        let (pointer, sink) = fixture()
        pointer.hover(at: center, time: 1, now: 1 + ExternalPointer.maximumSampleAge)
        pointer.hover(at: center, time: 3, now: 2)
        pointer.hover(at: center, time: .nan, now: 3)
        pointer.hover(at: center, time: 3, now: .infinity)
        pointer.contact(.began, id: 1, buttons: .primary, at: center, time: 1, now: 2)
        XCTAssertTrue(sink.calls.isEmpty)
        pointer.hover(at: center, time: 4, now: 4.1)
        XCTAssertEqual(sink.pointers.count, 1)
    }

    func testRegressingDragSampleCancelsWithoutReplayingOldCoordinates() {
        let (pointer, sink) = fixture()
        contact(pointer, .began, time: 2)
        contact(pointer, .moved, at: CGPoint(x: 120, y: 140), time: 2.2)
        pointer.contact(.moved, id: 1, buttons: .primary,
                        at: CGPoint(x: 150, y: 150), time: 2.1, now: 2.3)
        contact(pointer, .moved, time: 3)
        XCTAssertEqual(sink.pointers, [CGPoint(x: 600, y: 700)])
        XCTAssertEqual(sink.buttons.last, .button(.primary, false, CGPoint(x: 600, y: 700)))
    }

    func testOldMotionAndReleaseCannotCancelANewerContactWithNewOrReusedID() {
        for nextID in [1, 2] {
            let (pointer, sink) = fixture()
            contact(pointer, .began)
            contact(pointer, .ended, buttons: [], time: 1.5)
            contact(pointer, .began, id: nextID, time: 4)
            pointer.contact(.moved, id: 1, buttons: .primary, at: center, time: 1.2, now: 4.1)
            pointer.contact(.ended, id: 1, buttons: [], at: center, time: 1.5, now: 4.1)
            XCTAssertEqual(sink.buttons.count, 3)
            XCTAssertTrue(pointer.isDragging)
            contact(pointer, .moved, id: nextID, at: CGPoint(x: 120, y: 140), time: 4.2)
            contact(pointer, .ended, id: nextID, buttons: [], time: 4.3)
            XCTAssertEqual(sink.buttons.count, 4)
            XCTAssertEqual(sink.pointers, [CGPoint(x: 600, y: 700)])
        }
    }

    func testSecondaryIdentifierReuseKeepsItsOwnBeginTimeInsideAnExistingChord() {
        let (pointer, sink) = fixture()
        contact(pointer, .began)
        contact(pointer, .began, id: 2, buttons: [.primary, .secondary], time: 2)
        contact(pointer, .ended, id: 2, buttons: .primary, time: 3)
        contact(pointer, .began, id: 2, buttons: [.primary, .secondary], time: 4)
        pointer.contact(.moved, id: 2, buttons: [.primary, .secondary],
                        at: center, time: 2.5, now: 4.1)
        pointer.contact(.ended, id: 2, buttons: .primary, at: center, time: 3, now: 4.1)
        XCTAssertEqual(sink.buttons.count, 4)
        XCTAssertTrue(pointer.isDragging)
        contact(pointer, .ended, id: 2, buttons: .primary, time: 4.2)
        contact(pointer, .ended, buttons: [], time: 4.3)
        XCTAssertEqual(sink.buttons.count, 6)
        XCTAssertFalse(pointer.isDragging)
    }

    func testOldOrDuplicateBeginCannotCancelAnotherCurrentContact() {
        let (pointer, sink) = fixture()
        contact(pointer, .began, time: 4)
        pointer.contact(.began, id: 1, buttons: .primary, at: center, time: 1, now: 4.1)
        pointer.contact(.began, id: 2, buttons: .secondary, at: center, time: 2, now: 4.1)
        XCTAssertEqual(sink.buttons.count, 1)
        XCTAssertTrue(pointer.isDragging)
    }

    func testDecodedFrameRefreshKeepsAnActiveDragInItsOriginalMapping() {
        let (pointer, sink) = fixture()
        contact(pointer, .began)
        var next = mapping()
        next.setPicture(next.picture, display: next.display, frame: 55)
        pointer.updatePresentation(next, controlling: true, at: 2)
        contact(pointer, .moved, at: CGPoint(x: 120, y: 140), time: 3)
        XCTAssertTrue(pointer.isDragging)
        XCTAssertEqual(sink.buttons.count, 1)
        XCTAssertEqual(sink.pointers, [CGPoint(x: 600, y: 700)])
    }

    func testViewportChangeReleasesOldMappingAndRejectsOldPhysicalSequence() {
        let (pointer, sink) = fixture()
        contact(pointer, .began)
        var next = mapping()
        next.setZoom(2, at: center)
        pointer.updatePresentation(next, controlling: true, at: 2)
        contact(pointer, .moved, time: 3)
        contact(pointer, .ended, buttons: [], time: 4)
        pointer.hover(at: center, time: 1.99, now: 2.01)
        XCTAssertEqual(sink.buttons.last, .button(.primary, false, CGPoint(x: 500, y: 500)))
        XCTAssertTrue(sink.pointers.isEmpty)
        contact(pointer, .began, id: 2, time: 5)
        XCTAssertEqual(sink.buttons.count, 3)
    }

    func testPresentationRetirementNeverReleasesIntoASuccessor() {
        let (pointer, sink) = fixture()
        contact(pointer, .began)
        pointer.retirePresentation(at: 2)
        pointer.updatePresentation(mapping(), controlling: true, at: 3)
        contact(pointer, .moved, time: 4)
        contact(pointer, .ended, buttons: [], time: 5)
        XCTAssertEqual(sink.buttons.count, 1, "Rust's original owner performs retirement cleanup")
        contact(pointer, .began, id: 2, time: 6)
        XCTAssertEqual(sink.buttons.count, 2)
    }

    func testSinkReplacementReleasesOldOwnerAndDoesNotCarryTheDragForward() {
        let (pointer, original) = fixture()
        contact(pointer, .began)
        let next = RecordingSink()
        pointer.replaceSink(next)
        pointer.updatePresentation(mapping(), controlling: true, at: 2)
        contact(pointer, .moved, time: 3)
        contact(pointer, .ended, buttons: [], time: 4)
        XCTAssertEqual(original.buttons.count, 2)
        XCTAssertTrue(next.calls.isEmpty)
        contact(pointer, .began, id: 2, time: 5)
        XCTAssertEqual(next.buttons.count, 1)
    }

    func testControlLossStopsOldPhysicalInputAndObserveCannotSend() {
        let (pointer, sink) = fixture()
        contact(pointer, .began)
        pointer.updatePresentation(mapping(), controlling: false, at: 2)
        pointer.hover(at: center, time: 3, now: 3)
        contact(pointer, .began, id: 2, time: 3)
        scroll(pointer, .began, CGPoint(x: 18, y: 18), time: 3)
        pointer.updatePresentation(mapping(), controlling: true, at: 4)
        contact(pointer, .moved, time: 5)
        scroll(pointer, .changed, CGPoint(x: 36, y: 36), time: 5)
        XCTAssertEqual(sink.buttons.count, 2)
        XCTAssertTrue(sink.pointers.isEmpty)
        XCTAssertTrue(sink.scrolls.isEmpty)
    }

    func testRefusedPressIsSpentAndPendingDoesNotClaimAnotherProducersHold() {
        for refusal in [InputStatus.busy, .pending, .unsupported] {
            let (pointer, sink) = fixture()
            sink.buttonResult = refusal
            contact(pointer, .began)
            sink.buttonResult = .sent
            contact(pointer, .moved, time: 2)
            contact(pointer, .ended, buttons: [], time: 3)
            XCTAssertEqual(sink.buttons.count, 1, "\(refusal)")
            XCTAssertTrue(sink.pointers.isEmpty)
            contact(pointer, .began, id: 2, time: 4)
            XCTAssertEqual(sink.buttons.count, 2)
        }
    }

    func testLostAuthorityDoesNotSendDependentReleasesToAnotherOwner() {
        let (pointer, sink) = fixture()
        contact(pointer, .began)
        sink.pointerResult = .controlLost
        contact(pointer, .moved, time: 2)
        sink.pointerResult = .sent
        contact(pointer, .moved, time: 3)
        pointer.cancel()
        XCTAssertEqual(sink.buttons.count, 1)
        XCTAssertEqual(sink.pointers.count, 1, "one refused call, with no retry")
    }

    func testNativeLineScrollingConsumesCumulativeDeltasAndKeepsItsAnchor() {
        let (pointer, sink) = fixture()
        scroll(pointer, .began, CGPoint(x: 18, y: -36))
        scroll(pointer, .changed, CGPoint(x: 27, y: -45), at: CGPoint(x: 150, y: 120), time: 2)
        scroll(pointer, .ended, CGPoint(x: 27, y: -45), time: 3)
        scroll(pointer, .changed, CGPoint(x: 99, y: -99), time: 4)
        XCTAssertEqual(sink.calls, [
            .scroll(-1, 2, CGPoint(x: 500, y: 500)),
            .scroll(-0.5, 0.5, CGPoint(x: 500, y: 500)),
            .scrollEnded
        ])
        XCTAssertFalse(pointer.isScrolling)
    }

    func testDuplicateScrollBeginAndTranslationCannotReplayTheFirstDelta() {
        let (pointer, sink) = fixture()
        scroll(pointer, .began, CGPoint(x: 18, y: -36))
        scroll(pointer, .began, CGPoint(x: 18, y: -36))
        scroll(pointer, .changed, CGPoint(x: 18, y: -36), time: 2)
        scroll(pointer, .ended, CGPoint(x: 18, y: -36), time: 3)
        XCTAssertEqual(sink.calls, [
            .scroll(-1, 2, CGPoint(x: 500, y: 500)), .scrollEnded
        ])
    }

    func testPreciseScrollDoesNotScaleByResolutionZoomOrDeviceDensity() {
        let (pointer, sink) = fixture(precise: true)
        var mapper = mapping()
        mapper.deviceScale = 3
        mapper.setZoom(4, at: center)
        pointer.updatePresentation(mapper, controlling: true, at: 0.5)
        scroll(pointer, .began, CGPoint(x: 1.5, y: -2.25))
        sink.supportsPixelScroll = false
        scroll(pointer, .changed, CGPoint(x: 2, y: -3), time: 2)
        scroll(pointer, .ended, CGPoint(x: 2, y: -3), time: 3)
        XCTAssertEqual(sink.pixelScrolls.count, 2)
        XCTAssertEqual(sink.pixelScrolls[0].0, -1.5)
        XCTAssertEqual(sink.pixelScrolls[0].1, 2.25)
        XCTAssertEqual(sink.pixelScrolls[1].0, -0.5)
        XCTAssertEqual(sink.pixelScrolls[1].1, 0.75)
        XCTAssertTrue(sink.scrolls.isEmpty, "a gesture never changes its selected unit")
    }

    func testPreciseRefusalNeverFallsBackOrResumesOnLaterMovement() {
        let (pointer, sink) = fixture(precise: true)
        sink.scrollResult = .unsupported
        scroll(pointer, .began, CGPoint(x: 1, y: 2))
        sink.scrollResult = .sent
        sink.supportsPixelScroll = false
        scroll(pointer, .changed, CGPoint(x: 18, y: 36), time: 2)
        scroll(pointer, .ended, CGPoint(x: 18, y: 36), time: 3)
        XCTAssertEqual(sink.pixelScrolls.count, 1)
        XCTAssertTrue(sink.scrolls.isEmpty)
        XCTAssertEqual(sink.calls.last, .scrollEnded)
    }

    func testHoverDoesNotErasePendingScrollFractionsOrDuplicateADrag() {
        let (pointer, sink) = fixture()
        sink.scrollResult = .pending
        scroll(pointer, .began, CGPoint(x: 0, y: 1))
        pointer.hover(at: center, time: 2, now: 2)
        XCTAssertTrue(sink.pointers.isEmpty)
        scroll(pointer, .ended, CGPoint(x: 0, y: 1), time: 3)
        contact(pointer, .began, time: 4)
        pointer.hover(at: center, time: 5, now: 5)
        XCTAssertTrue(sink.pointers.isEmpty)
    }

    func testScrollCancelsOnExitAndDropsItsFractionBeforeANewGesture() {
        let (pointer, sink) = fixture()
        sink.scrollResult = .pending
        scroll(pointer, .began, CGPoint(x: 0, y: 1))
        scroll(pointer, .changed, CGPoint(x: 0, y: 20), at: CGPoint(x: 200, y: 100), time: 2)
        scroll(pointer, .changed, CGPoint(x: 0, y: 40), time: 3)
        scroll(pointer, .ended, CGPoint(x: 0, y: 40), time: 4)
        XCTAssertEqual(sink.scrolls.count, 1)
        XCTAssertEqual(sink.calls.last, .scrollEnded)
        scroll(pointer, .began, CGPoint(x: 0, y: 18), time: 5)
        XCTAssertEqual(sink.scrolls.count, 2)
        XCTAssertEqual(sink.scrolls[1].1, -1)
    }

    func testScrollRetirementAndCancellationCannotReplayIntoNewPresentation() {
        let (pointer, sink) = fixture()
        scroll(pointer, .began, CGPoint(x: 0, y: 1))
        pointer.retirePresentation(at: 2)
        pointer.updatePresentation(mapping(), controlling: true, at: 3)
        scroll(pointer, .changed, CGPoint(x: 0, y: 40), time: 4)
        scroll(pointer, .ended, CGPoint(x: 0, y: 40), time: 5)
        XCTAssertEqual(sink.calls.count, 1)
        scroll(pointer, .began, CGPoint(x: 0, y: 18), time: 6)
        pointer.cancel(at: 7)
        scroll(pointer, .changed, CGPoint(x: 0, y: 36), time: 8)
        XCTAssertEqual(sink.scrolls.count, 2)
        XCTAssertEqual(sink.calls.last, .scrollEnded)
    }

    func testOldScrollCallbacksCannotEndANewGesturesFractionalAccumulator() {
        let (pointer, sink) = fixture()
        sink.scrollResult = .pending
        scroll(pointer, .began, CGPoint(x: 0, y: 1))
        scroll(pointer, .ended, CGPoint(x: 0, y: 1), time: 2)
        scroll(pointer, .began, CGPoint(x: 0, y: 2), time: 4)
        let calls = sink.calls.count
        for phase in [ExternalPointer.ScrollPhase.changed, .ended, .cancelled] {
            pointer.scroll(phase, translation: CGPoint(x: 0, y: 100), at: center,
                           time: 2, now: 4.1)
        }
        XCTAssertEqual(sink.calls.count, calls)
        XCTAssertTrue(pointer.isScrolling)
        scroll(pointer, .changed, CGPoint(x: 0, y: 20), time: 4.2)
        XCTAssertEqual(sink.scrolls.last?.1, -1)
        scroll(pointer, .ended, CGPoint(x: 0, y: 20), time: 4.3)
        XCTAssertEqual(sink.calls.last, .scrollEnded)
    }

    func testRetiredScrollCompletionsCannotClearANewPresentationsScroll() {
        let (pointer, sink) = fixture()
        scroll(pointer, .began, CGPoint(x: 0, y: 18))
        pointer.retirePresentation(at: 2)
        pointer.updatePresentation(mapping(), controlling: true, at: 3)
        scroll(pointer, .began, CGPoint(x: 0, y: 18), time: 4)
        pointer.scroll(.ended, translation: CGPoint(x: 0, y: 36), at: center,
                       time: 2, now: 4.1)
        pointer.scroll(.cancelled, translation: CGPoint(x: 0, y: 36), at: center,
                       time: 2, now: 4.1)
        XCTAssertTrue(pointer.isScrolling)
        XCTAssertEqual(sink.calls.count, 2)
        scroll(pointer, .changed, CGPoint(x: 0, y: 36), time: 4.2)
        XCTAssertEqual(sink.scrolls.count, 3)
    }

    func testNonfiniteAndDelayedScrollCallbacksStopWithoutFreshLifetime() {
        let (pointer, sink) = fixture()
        scroll(pointer, .began, CGPoint(x: 0, y: 18))
        pointer.scroll(.changed, translation: CGPoint(x: 0, y: 36), at: center,
                       time: 1.1, now: 2)
        scroll(pointer, .changed, CGPoint(x: 0, y: 54), time: 3)
        XCTAssertEqual(sink.scrolls.count, 1)
        scroll(pointer, .began, CGPoint(x: CGFloat.nan, y: 18), time: 4)
        XCTAssertEqual(sink.scrolls.count, 1)
        XCTAssertFalse(pointer.isScrolling)
    }

    func testSensitivityIsSelectedOnceAndInvalidSensitivitySendsNothing() {
        let (pointer, sink) = fixture(precise: true)
        pointer.scroll(.began, translation: CGPoint(x: 2, y: -3), at: center,
                       time: 1, now: 1, pointsPerLine: 18, preciseScale: 2)
        pointer.scroll(.changed, translation: CGPoint(x: 3, y: -4), at: center,
                       time: 2, now: 2, pointsPerLine: 18, preciseScale: 50)
        XCTAssertEqual(sink.pixelScrolls[0].0, -4)
        XCTAssertEqual(sink.pixelScrolls[0].1, 6)
        XCTAssertEqual(sink.pixelScrolls[1].0, -2)
        XCTAssertEqual(sink.pixelScrolls[1].1, 2)
        pointer.cancel()
        pointer.scroll(.began, translation: CGPoint(x: 2, y: -3), at: center,
                       time: 3, now: 3, pointsPerLine: 0, preciseScale: 1)
        XCTAssertEqual(sink.pixelScrolls.count, 2)
    }
}
