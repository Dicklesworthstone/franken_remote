import AVFoundation
import SwiftUI
import VisionKit

struct MachineCodeScanner: View {
    let onLink: (MachineLink) -> Void

    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.openURL) private var openURL
    @State private var access = CameraAccess.checking
    @State private var collector = MachineSetupCode.Collector()
    @State private var invalidLink = false

    private enum CameraAccess { case checking, ready, denied, unavailable }

    var body: some View {
        NavigationStack {
            VStack(spacing: 16) {
                if scenePhase == .active && access == .ready {
                    MachineCodeCamera(onCode: receive, onUnavailable: { access = .unavailable })
                        .clipShape(.rect(cornerRadius: 16))
                    Text(invalidLink ? "This setup code does not contain a valid machine link."
                         : "Keep the Mac’s setup code in view until both frames are scanned.")
                        .font(.footnote).multilineTextAlignment(.center)
                    ProgressView(value: Double(collector.receivedCount), total: 2) {
                        Text("\(collector.receivedCount) of 2 frames scanned")
                    }
                    if collector.receivedCount > 0 {
                        Button("Start over") { collector = .init(); invalidLink = false }
                    }
                } else if access == .denied {
                    ContentUnavailableView {
                        Label("Camera access is off", systemImage: "camera")
                    } description: {
                        Text("Allow camera access in Settings, or add the machine manually.")
                    } actions: {
                        Button("Open Settings") { openURL(URL(string: UIApplication.openSettingsURLString)!) }
                    }
                } else if access == .unavailable {
                    ContentUnavailableView("Camera unavailable", systemImage: "camera.slash",
                                           description: Text("You can open the machine link or add the machine manually."))
                } else {
                    Spacer()
                    ProgressView("Opening camera…")
                    Spacer()
                }
            }
            .padding()
            .navigationTitle("Scan setup code")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button("Cancel") { dismiss() } }
            }
        }
        .task(id: scenePhase) {
            guard scenePhase == .active else { return }
            await openCamera()
        }
        .onChange(of: scenePhase) { _, phase in
            if phase == .background { collector = .init(); invalidLink = false }
        }
    }

    private func openCamera() async {
        guard DataScannerViewController.isSupported else { access = .unavailable; return }
        let status = AVCaptureDevice.authorizationStatus(for: .video)
        if status == .notDetermined { _ = await AVCaptureDevice.requestAccess(for: .video) }
        guard !Task.isCancelled else { return }
        switch AVCaptureDevice.authorizationStatus(for: .video) {
        case .denied: access = .denied
        case .authorized: access = DataScannerViewController.isAvailable ? .ready : .unavailable
        default: access = .unavailable
        }
    }

    private func receive(_ text: String) -> Bool {
        guard scenePhase == .active else { return false }
        guard let completed = collector.ingest(text) else { return false }
        guard let link = MachineLink(text: completed) else { invalidLink = true; return false }
        onLink(link)
        return true
    }
}

// VisionKit camera lifecycle adapted from FrankenTerm's OpticalCamera.
@MainActor
private struct MachineCodeCamera: UIViewControllerRepresentable {
    let onCode: (String) -> Bool
    let onUnavailable: () -> Void

    func makeCoordinator() -> Coordinator { Coordinator(onCode: onCode, onUnavailable: onUnavailable) }

    func makeUIViewController(context: Context) -> DataScannerViewController {
        let scanner = DataScannerViewController(recognizedDataTypes: [.barcode(symbologies: [.qr])], qualityLevel: .balanced,
                                               recognizesMultipleItems: false, isHighFrameRateTrackingEnabled: false,
                                               isPinchToZoomEnabled: true, isGuidanceEnabled: true, isHighlightingEnabled: false)
        scanner.delegate = context.coordinator
        return scanner
    }

    func updateUIViewController(_ scanner: DataScannerViewController, context: Context) {
        guard !scanner.isScanning, context.coordinator.permitsStart else { return }
        do { try scanner.startScanning() } catch { context.coordinator.failed() }
    }

    static func dismantleUIViewController(_ scanner: DataScannerViewController, coordinator: Coordinator) {
        coordinator.retire()
        scanner.stopScanning()
        scanner.delegate = nil
    }

    @MainActor
    final class Coordinator: NSObject, DataScannerViewControllerDelegate {
        private let onCode: (String) -> Bool
        private let onUnavailable: () -> Void
        private var retired = false
        private var failureDelivery: Task<Void, Never>?
        var permitsStart: Bool { !retired && failureDelivery == nil }

        init(onCode: @escaping (String) -> Bool, onUnavailable: @escaping () -> Void) {
            self.onCode = onCode
            self.onUnavailable = onUnavailable
        }

        func failed() {
            guard permitsStart else { return }
            // A start failure can originate during a SwiftUI update.
            failureDelivery = Task { @MainActor [weak self] in
                guard let self, !self.retired, !Task.isCancelled else { return }
                self.onUnavailable()
            }
        }

        func retire() {
            retired = true
            failureDelivery?.cancel()
        }

        private func submit(_ items: [RecognizedItem], from scanner: DataScannerViewController) {
            guard permitsStart else { return }
            for item in items.prefix(4) {
                if case .barcode(let barcode) = item, let text = barcode.payloadStringValue, onCode(text) {
                    retire()
                    scanner.stopScanning()
                    return
                }
            }
        }

        func dataScanner(_ scanner: DataScannerViewController, didAdd items: [RecognizedItem], allItems: [RecognizedItem]) {
            submit(items, from: scanner)
        }

        func dataScanner(_ scanner: DataScannerViewController, didUpdate items: [RecognizedItem], allItems: [RecognizedItem]) {
            submit(items, from: scanner)
        }

        func dataScanner(_ scanner: DataScannerViewController, didTapOn item: RecognizedItem) {
            submit([item], from: scanner)
        }

        func dataScanner(_ scanner: DataScannerViewController,
                         becameUnavailableWithError error: DataScannerViewController.ScanningUnavailable) {
            scanner.stopScanning()
            failed()
        }
    }
}
