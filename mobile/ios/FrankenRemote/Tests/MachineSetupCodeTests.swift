import CoreImage
import XCTest
@testable import FrankenRemote

final class MachineSetupCodeTests: XCTestCase {
    private let link = "fr://mac.tailtest.ts.net:8444?via=fd7a:115c:a1e0::cafe"

    func testDisplayedSymbolsDecodeAndImportTheListeningAddress() throws {
        let frames = try XCTUnwrap(MachineSetupCode.frames(for: link))
        XCTAssertEqual(frames.count, 2)
        var scan = MachineSetupCode.Collector()
        let second = try readSymbol(frames[1])
        XCTAssertNil(scan.ingest(second))
        XCTAssertNil(scan.ingest(second))
        XCTAssertEqual(scan.receivedCount, 1)
        let received = try XCTUnwrap(scan.ingest(readSymbol(frames[0])))
        let machine = try XCTUnwrap(MachineLink(text: received))
        XCTAssertEqual(machine.name, "mac.tailtest.ts.net")
        XCTAssertEqual(machine.port, 8444)
        XCTAssertEqual(machine.address, "fd7a:115c:a1e0::cafe")
    }

    func testForeignAndCorruptedFramesCannotSupplyTheMissingPart() throws {
        let frames = try XCTUnwrap(MachineSetupCode.frames(for: link))
        let other = try XCTUnwrap(MachineSetupCode.frames(for: "fr://other.tailtest.ts.net:8443"))
        var scan = MachineSetupCode.Collector()
        XCTAssertNil(scan.ingest(frames[0]))
        XCTAssertNil(scan.ingest(other[1]))
        XCTAssertNil(scan.ingest("FRQR1:0:invalid:invalid"))
        XCTAssertEqual(scan.receivedCount, 1)
        let forged = frames[0].split(separator: ":")[2]
        let otherPart = other[1].split(separator: ":")[3]
        XCTAssertNil(scan.ingest("FRQR1:2:\(forged):\(otherPart)"))
        XCTAssertEqual(scan.receivedCount, 0)
        XCTAssertNil(scan.ingest(frames[1]))
        XCTAssertEqual(scan.ingest(frames[0]), link)
    }

    func testLargestPayloadFitsAndOversizedDataIsIgnored() throws {
        let largest = String(repeating: "a", count: MachineRoute.maximumLinkBytes)
        let frames = try XCTUnwrap(MachineSetupCode.frames(for: largest))
        XCTAssertNil(MachineSetupCode.frames(for: largest + "a"))
        XCTAssertNil(MachineSetupCode.frames(for: ""))
        var scan = MachineSetupCode.Collector()
        XCTAssertNil(scan.ingest(frames[0] + largest))
        XCTAssertEqual(scan.receivedCount, 0)
        XCTAssertNil(scan.ingest(try readSymbol(frames[0])))
        XCTAssertEqual(scan.ingest(try readSymbol(frames[1])), largest)
    }

    func testStalePartialCodeExpiresEvenIfOldFramesRepeat() throws {
        let old = try XCTUnwrap(MachineSetupCode.frames(for: link))
        let newLink = "fr://mac.tailtest.ts.net:8452?via=fd7a:115c:a1e0::cafe&alternate=100.64.0.4"
        let new = try XCTUnwrap(MachineSetupCode.frames(for: newLink))
        let started = ContinuousClock.now
        var scan = MachineSetupCode.Collector()
        XCTAssertNil(scan.ingest(old[0], now: started))
        XCTAssertNil(scan.ingest(new[1], now: started + .seconds(1)))
        XCTAssertNil(scan.ingest(old[0], now: started + .seconds(2)))
        XCTAssertNil(scan.ingest(new[1], now: started + .seconds(3)))
        XCTAssertNil(scan.ingest(old[0], now: started + .seconds(3)))
        XCTAssertEqual(scan.ingest(new[0], now: started + .seconds(4)), newLink)
        XCTAssertEqual(scan.receivedCount, 0)
    }

    private func readSymbol(_ frame: String) throws -> String {
        let image = try XCTUnwrap(MachineSetupCodeImage.render(frame))
        // Give the decoder the same whole-pixel enlargement as the Mac view.
        let displayed = CIImage(cgImage: image).samplingNearest().transformed(by: CGAffineTransform(scaleX: 6, y: 6))
        let detector = try XCTUnwrap(CIDetector(ofType: CIDetectorTypeQRCode, context: nil,
                                                options: [CIDetectorAccuracy: CIDetectorAccuracyHigh]))
        let decoded = try XCTUnwrap((detector.features(in: displayed).first as? CIQRCodeFeature)?.messageString)
        XCTAssertEqual(decoded, frame)
        return decoded
    }
}
