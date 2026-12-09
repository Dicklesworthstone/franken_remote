import XCTest
@testable import FrankenRemote

final class VideoResolutionTests: XCTestCase {
    func testDeviceSizeKeepsWindowAxesAndRoundsDownToWholePixels() {
        let device = CGSize(width: 1320.9, height: 2868.5)
        XCTAssertEqual(VideoResolution.device.request(in: device),
                       PictureRequest(width: 1320, height: 2868))
        XCTAssertEqual(VideoResolution.device.request(in: nil), .hostDefault)
    }

    func testPresetFitsBothAxesAcrossRotationAndSplitWindows() {
        let wide = CGSize(width: 2732, height: 2048)
        let tall = CGSize(width: 2048, height: 2732)
        XCTAssertEqual(VideoResolution.hd1080.request(in: wide), PictureRequest(width: 1920, height: 1080))
        XCTAssertEqual(VideoResolution.hd1080.request(in: tall), PictureRequest(width: 1080, height: 1920))
        XCTAssertEqual(VideoResolution.hd720.request(in: wide), PictureRequest(width: 1280, height: 720))
        XCTAssertEqual(VideoResolution.hd720.request(in: tall), PictureRequest(width: 720, height: 1280))
        // A narrow split-view window and a small landscape window cannot
        // request more samples along either axis than they have pixels.
        XCTAssertEqual(VideoResolution.hd1080.request(in: CGSize(width: 610, height: 1700)),
                       PictureRequest(width: 610, height: 1700))
        XCTAssertEqual(VideoResolution.hd720.request(in: CGSize(width: 1000, height: 650)),
                       PictureRequest(width: 1000, height: 650))
    }

    func testUnknownWindowRetainsAnExplicitPresetAndNeverBuildsAnInvalidWireBox() {
        let limit = PictureRequest(width: 1280, height: 720)
        for pixels in [nil, .zero, CGSize(width: 10, height: 1200),
                       CGSize(width: CGFloat.infinity, height: 1080),
                       CGSize(width: 720, height: CGFloat.nan)] as [CGSize?] {
            XCTAssertEqual(VideoResolution.hd720.request(in: pixels), limit)
            XCTAssertEqual(VideoResolution.device.request(in: pixels), .hostDefault)
        }
    }

    func testSettingsPersistTheChoiceAndRecoverFromUnknownStoredValues() throws {
        let suite = UUID().uuidString
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        XCTAssertEqual(AppSettings(defaults: defaults).videoResolution, .device)
        for choice in VideoResolution.allCases {
            AppSettings(defaults: defaults).videoResolution = choice
            XCTAssertEqual(AppSettings(defaults: defaults).videoResolution, choice)
        }
        defaults.set("unknown", forKey: "videoResolution")
        XCTAssertEqual(AppSettings(defaults: defaults).videoResolution, .device)
    }
}
