import AVFoundation
import XCTest
@testable import FrankenRemote

@MainActor
final class MachineCodeCaptureTests: XCTestCase {
    func testFinishWaitsForPendingStartAndHardwareTeardown() async {
        let preparing = expectation(description: "camera configuration requested")
        let stopping = expectation(description: "camera stop requested")
        let finished = expectation(description: "setup can continue")
        let backend = GatedCameraBackend(preparing: preparing, stopping: stopping)
        let capture = MachineCodeCapture(makePipeline: { backend })
        let preview = MachineCodePreview()

        capture.show(preview, onCode: { _ in XCTFail("Unexpected scan") },
                     onUnavailable: { XCTFail("Stale preparation failed the current scanner") })
        await fulfillment(of: [preparing], timeout: 2)
        var delivered = false
        capture.finish {
            delivered = true
            XCTAssertTrue(backend.removedInputsAndOutputs)
            finished.fulfill()
        }
        capture.hide(preview)
        backend.finishConfiguration()
        await fulfillment(of: [stopping], timeout: 2)
        XCTAssertFalse(delivered)
        XCTAssertFalse(backend.didStart)
        backend.finishStopping()
        await fulfillment(of: [finished], timeout: 2)
    }

    func testRetiredCameraFailureCannotCancelReopenedPreview() async {
        let firstPreparing = expectation(description: "original camera configuration requested")
        let firstStopping = expectation(description: "original camera stop requested")
        let secondPreparing = expectation(description: "replacement camera configuration requested")
        let secondStopping = expectation(description: "replacement camera stop requested")
        let unavailable = expectation(description: "current camera failure delivered after teardown")
        let first = GatedCameraBackend(preparing: firstPreparing, stopping: firstStopping)
        let second = GatedCameraBackend(preparing: secondPreparing, stopping: secondStopping)
        var backend = first
        let capture = MachineCodeCapture(makePipeline: { backend })
        let preview = MachineCodePreview()

        capture.show(preview, onCode: { _ in XCTFail("Unexpected scan") },
                     onUnavailable: { XCTFail("Retired preview received a failure") })
        await fulfillment(of: [firstPreparing], timeout: 2)

        backend = second
        capture.pause()
        capture.show(preview, onCode: { _ in XCTFail("Unexpected scan") },
                     onUnavailable: {
                         XCTAssertTrue(second.removedInputsAndOutputs)
                         unavailable.fulfill()
                     })
        // The old session still owns the hardware until its suspended
        // configuration returns. Its notification must not cancel the next show.
        capture.reportFailure(from: first.session)
        first.finishConfiguration()
        await fulfillment(of: [firstStopping], timeout: 2)
        first.finishStopping()
        await fulfillment(of: [secondPreparing], timeout: 2)
        XCTAssertTrue(first.removedInputsAndOutputs)

        capture.reportFailure(from: second.session)
        second.finishConfiguration()
        await fulfillment(of: [secondStopping], timeout: 2)
        second.finishStopping()
        await fulfillment(of: [unavailable], timeout: 2)
        XCTAssertFalse(second.didStart)
    }

    func testExternalDismissalDropsPendingSetupResultAndStillReleasesCamera() async {
        let preparing = expectation(description: "camera configuration requested")
        let stopping = expectation(description: "camera stop requested")
        let released = expectation(description: "camera inputs removed")
        let backend = GatedCameraBackend(preparing: preparing, stopping: stopping, released: released)
        let capture = MachineCodeCapture(makePipeline: { backend })
        capture.show(MachineCodePreview(), onCode: { _ in XCTFail("Unexpected scan") },
                     onUnavailable: { XCTFail("Dismissed scanner delivered a failure") })
        await fulfillment(of: [preparing], timeout: 2)
        capture.finish { XCTFail("Dismissed scanner delivered a setup result") }
        backend.finishConfiguration()
        await fulfillment(of: [stopping], timeout: 2)
        capture.abandon()
        backend.finishStopping()
        await fulfillment(of: [released], timeout: 2)
        XCTAssertFalse(backend.didStart)
    }
}

@MainActor
private final class GatedCameraBackend: MachineCodeCaptureBackend {
    let session = AVCaptureSession()
    let output = AVCaptureMetadataOutput()
    private let preparing: XCTestExpectation
    private let stopping: XCTestExpectation
    private let released: XCTestExpectation?
    private var pendingConfiguration: CheckedContinuation<AVCaptureDevice?, Never>?
    private var pendingStop: CheckedContinuation<Void, Never>?
    private(set) var didStart = false
    private(set) var removedInputsAndOutputs = false

    init(preparing: XCTestExpectation, stopping: XCTestExpectation, released: XCTestExpectation? = nil) {
        self.preparing = preparing
        self.stopping = stopping
        self.released = released
    }

    func configure(delegate: MachineCodeCapture) async -> AVCaptureDevice? {
        await withCheckedContinuation {
            pendingConfiguration = $0
            preparing.fulfill()
        }
    }

    func start() async -> Bool {
        didStart = true
        return true
    }

    func stop() async {
        await withCheckedContinuation {
            pendingStop = $0
            stopping.fulfill()
        }
    }

    func removeInputsAndOutputs() async {
        removedInputsAndOutputs = true
        released?.fulfill()
    }

    func finishConfiguration() {
        pendingConfiguration?.resume(returning: nil)
        pendingConfiguration = nil
    }

    func finishStopping() {
        pendingStop?.resume()
        pendingStop = nil
    }
}
