import Foundation

/// Pixel dimensions offered to the host when a connection starts. Zero on both
/// axes is the native ABI's request for the host's default picture.
struct PictureRequest: Equatable {
    let width: UInt32
    let height: UInt32

    static let hostDefault = Self(width: 0, height: 0)
}

enum VideoResolution: String, CaseIterable, Identifiable {
    case device, hd1080, hd720

    var id: Self { self }

    var title: String {
        switch self {
        case .device: return "Device size"
        case .hd1080: return "1080p"
        case .hd720: return "720p"
        }
    }

    /// The host fits its selected display into this box, preserving its aspect.
    /// A portrait window uses the short edge of the preset horizontally.
    func request(in pixels: CGSize?) -> PictureRequest {
        let limit: PictureRequest
        switch self {
        case .device: limit = .hostDefault
        case .hd1080: limit = PictureRequest(width: 1920, height: 1080)
        case .hd720: limit = PictureRequest(width: 1280, height: 720)
        }
        guard let pixels,
              let width = UInt32(exactly: pixels.width.rounded(.down)),
              let height = UInt32(exactly: pixels.height.rounded(.down)),
              min(width, height) >= 64 else { return limit }
        if self == .device { return PictureRequest(width: width, height: height) }
        let landscape = width >= height
        return PictureRequest(width: min(width, landscape ? limit.width : limit.height),
                              height: min(height, landscape ? limit.height : limit.width))
    }
}
