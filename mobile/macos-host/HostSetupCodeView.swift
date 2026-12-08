import AppKit
import SwiftUI

struct HostSetupCodeView: View {
    let link: URL
    @Environment(\.dismiss) private var dismiss
    @State private var symbol: CGImage?
    @State private var failed = false

    var body: some View {
        VStack(spacing: 16) {
            Text("Scan on your iPhone or iPad").font(.title2.bold())
            Text("Open FrankenRemote and tap Scan setup code. Hold the camera here until both frames are scanned.")
                .multilineTextAlignment(.center)
            if failed {
                Label("Couldn’t make a setup code. Send the machine link instead.", systemImage: "exclamationmark.triangle")
            } else {
                PixelPerfectSetupCode(image: symbol)
                    .frame(width: 290, height: 290)
                    .accessibilityLabel("Animated FrankenRemote setup code")
            }
            HStack {
                ShareLink(item: link) { Label("Send machine link", systemImage: "square.and.arrow.up") }
                Spacer()
                Button("Done") { dismiss() }.keyboardShortcut(.defaultAction)
            }
        }
        .padding(24)
        .frame(width: 390)
        .task { await play() }
    }

    private func play() async {
        let images = MachineSetupCode.frames(for: link.absoluteString)?.compactMap(MachineSetupCodeImage.render)
        guard let images, images.count == 2 else { failed = true; return }
        // Match FrankenTerm's playback model: hold each complete QR image,
        // then replace it with a sharp cut. Dismissing the sheet cancels playback.
        var next = 0
        while !Task.isCancelled {
            symbol = images[next]
            next = (next + 1) % images.count
            do { try await Task.sleep(for: .milliseconds(550)) } catch { return }
        }
    }
}

// Backing-pixel alignment adapted from FrankenTerm's PixelPerfectQRCode.
@MainActor
private struct PixelPerfectSetupCode: NSViewRepresentable {
    let image: CGImage?

    func makeNSView(context: Context) -> QRView { QRView() }

    func updateNSView(_ view: QRView, context: Context) { view.image = image }

    final class QRView: NSView {
        var image: CGImage? { didSet { needsDisplay = true } }

        override func viewDidChangeBackingProperties() {
            super.viewDidChangeBackingProperties()
            needsDisplay = true
        }

        override func draw(_ dirtyRect: NSRect) {
            NSColor.white.setFill()
            bounds.fill()
            guard let image, let context = NSGraphicsContext.current?.cgContext else { return }
            let backing = window?.backingScaleFactor ?? 1
            let scale = floor(min(bounds.width, bounds.height) * backing / CGFloat(image.width))
            guard scale >= 1 else { return }
            let size = CGFloat(image.width) * scale / backing
            let x = floor((bounds.width - size) * backing / 2) / backing
            let y = floor((bounds.height - size) * backing / 2) / backing
            context.interpolationQuality = .none
            context.setShouldAntialias(false)
            context.draw(image, in: CGRect(x: x, y: y, width: size, height: size))
        }
    }
}
