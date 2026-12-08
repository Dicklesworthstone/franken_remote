import CoreImage
import CoreImage.CIFilterBuiltins

enum MachineSetupCodeImage {
    /// As in FrankenTerm, render one pixel per module with an explicit
    /// four-module quiet zone. The display scales in whole backing pixels.
    static func render(_ frame: String) -> CGImage? {
        let filter = CIFilter.qrCodeGenerator()
        filter.message = Data(frame.utf8)
        filter.correctionLevel = "Q"
        guard let modules = filter.outputImage,
              let image = CIContext().createCGImage(modules, from: modules.extent) else { return nil }
        let margin = 4
        let side = image.width + margin * 2
        guard let raster = CGContext(data: nil, width: side, height: side, bitsPerComponent: 8,
                                     bytesPerRow: 0, space: CGColorSpaceCreateDeviceGray(),
                                     bitmapInfo: CGImageAlphaInfo.none.rawValue) else { return nil }
        raster.setFillColor(gray: 1, alpha: 1)
        raster.fill(CGRect(x: 0, y: 0, width: side, height: side))
        raster.interpolationQuality = .none
        raster.setShouldAntialias(false)
        raster.draw(image, in: CGRect(x: margin, y: margin, width: image.width, height: image.height))
        return raster.makeImage()
    }
}
