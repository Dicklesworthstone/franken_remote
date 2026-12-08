import AVFoundation
import SwiftUI
import Combine

struct MachineCodeScanner: View {
    let onLink: (MachineLink) -> Void

    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.openURL) private var openURL
    @State private var access = CameraAccess.checking
    @State private var collector = MachineSetupCode.Collector()
    @State private var invalidLink = false
    @State private var closing = false
    @State private var camera = MachineCodeCapture()

    private enum CameraAccess { case checking, ready, denied, unavailable }

    var body: some View {
        NavigationStack {
            VStack(spacing: 16) {
                if closing {
                    ProgressView("Closing camera…")
                } else if scenePhase == .active && access == .ready {
                    MachineCodeCamera(capture: camera, onCode: receive, onUnavailable: { access = .unavailable })
                        .clipShape(.rect(cornerRadius: 16))
                    Text(invalidLink ? "Point the camera at the setup code in FrankenRemote Host."
                         : "Point at the Mac’s setup code. Its desktop opens once the connection is verified.")
                        .font(.footnote).multilineTextAlignment(.center)
                    ProgressView(value: Double(collector.receivedCount), total: 2) {
                        Text("Reading setup code…")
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
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { closeCamera { dismiss() } }
                        .disabled(closing)
                }
            }
        }
        .task(id: scenePhase) {
            guard scenePhase == .active, !closing else { return }
            await openCamera()
        }
        .onChange(of: scenePhase) { _, phase in
            if phase != .active {
                camera.pause()
                collector = .init()
                invalidLink = false
            }
        }
        .onDisappear { camera.abandon() }
        .onReceive(Publishers.Merge(
            NotificationCenter.default.publisher(for: AVCaptureSession.runtimeErrorNotification),
            NotificationCenter.default.publisher(for: AVCaptureSession.wasInterruptedNotification)
        ).receive(on: DispatchQueue.main)) { notification in
            camera.reportFailure(from: notification.object)
        }
    }

    private func openCamera() async {
        let status = AVCaptureDevice.authorizationStatus(for: .video)
        if status == .notDetermined { _ = await AVCaptureDevice.requestAccess(for: .video) }
        guard !Task.isCancelled else { return }
        switch AVCaptureDevice.authorizationStatus(for: .video) {
        case .denied: access = .denied
        case .authorized: access = .ready
        default: access = .unavailable
        }
    }

    private func receive(_ text: String) {
        guard scenePhase == .active, !closing, let completed = collector.ingest(text) else { return }
        guard let link = MachineLink(text: completed) else {
            invalidLink = true
            return
        }
        closeCamera { onLink(link) }
    }

    private func closeCamera(_ completion: @escaping () -> Void) {
        guard !closing else { return }
        closing = true
        camera.finish(completion)
    }
}
