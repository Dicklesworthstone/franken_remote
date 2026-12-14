@preconcurrency import AVFoundation
import SwiftUI

@MainActor
struct MachineCodeCamera: UIViewControllerRepresentable {
    let capture: MachineCodeCapture
    let onCode: (String) -> Void
    let onUnavailable: () -> Void

    func makeUIViewController(context: Context) -> PreviewController {
        PreviewController(capture: capture)
    }

    func updateUIViewController(_ controller: PreviewController, context: Context) {
        controller.onCode = onCode
        controller.onUnavailable = onUnavailable
    }

    static func dismantleUIViewController(_ controller: PreviewController, coordinator: ()) {
        controller.stopPreview()
    }

    final class PreviewController: UIViewController {
        private let capture: MachineCodeCapture
        private let preview = MachineCodePreview()
        var onCode: ((String) -> Void)?
        var onUnavailable: (() -> Void)?

        init(capture: MachineCodeCapture) {
            self.capture = capture
            super.init(nibName: nil, bundle: nil)
        }

        @available(*, unavailable)
        required init?(coder: NSCoder) { fatalError("Use init(capture:)") }

        override func loadView() { view = preview }

        override func viewDidAppear(_ animated: Bool) {
            super.viewDidAppear(animated)
            capture.show(preview, onCode: { [weak self] in self?.onCode?($0) },
                         onUnavailable: { [weak self] in self?.onUnavailable?() })
        }

        override func viewWillDisappear(_ animated: Bool) {
            stopPreview()
            super.viewWillDisappear(animated)
        }

        func stopPreview() { capture.hide(preview) }
    }
}

@MainActor
final class MachineCodePreview: UIView {
    override class var layerClass: AnyClass { AVCaptureVideoPreviewLayer.self }
    private var previewLayer: AVCaptureVideoPreviewLayer { layer as! AVCaptureVideoPreviewLayer }
    private var rotation: AVCaptureDevice.RotationCoordinator?
    private var rotationObservation: NSKeyValueObservation?

    func show(_ session: AVCaptureSession, device: AVCaptureDevice) {
        previewLayer.videoGravity = .resizeAspectFill
        previewLayer.session = session
        let rotation = AVCaptureDevice.RotationCoordinator(device: device, previewLayer: previewLayer)
        self.rotation = rotation
        // The rotation coordinator delivers these changes on the main queue.
        rotationObservation = rotation.observe(\.videoRotationAngleForHorizonLevelPreview, options: [.initial, .new]) {
            [weak self] coordinator, _ in
            MainActor.assumeIsolated {
                guard let connection = self?.previewLayer.connection else { return }
                let angle = coordinator.videoRotationAngleForHorizonLevelPreview
                if connection.isVideoRotationAngleSupported(angle) { connection.videoRotationAngle = angle }
            }
        }
    }

    func clear() {
        rotationObservation?.invalidate()
        rotationObservation = nil
        rotation = nil
        previewLayer.session = nil
    }
}

@MainActor
final class MachineCodeCapture: NSObject, @preconcurrency AVCaptureMetadataOutputObjectsDelegate {
    private var desiredPreview: MachineCodePreview?
    private var installed: (generation: Int, preview: MachineCodePreview, pipeline: any MachineCodeCaptureBackend)?
    private let makePipeline: () -> any MachineCodeCaptureBackend
    private var transition: Task<Void, Never>?
    private var generation = 0
    private var finishing = false
    private var abandoned = false
    private var onCode: ((String) -> Void)?
    private var onUnavailable: (() -> Void)?

    override convenience init() { self.init(makePipeline: CameraPipeline.init) }

    init(makePipeline: @escaping () -> any MachineCodeCaptureBackend) {
        self.makePipeline = makePipeline
        super.init()
    }

    func show(_ preview: MachineCodePreview, onCode: @escaping (String) -> Void,
              onUnavailable: @escaping () -> Void) {
        guard !finishing, !abandoned, desiredPreview !== preview else { return }
        self.onCode = onCode
        self.onUnavailable = onUnavailable
        schedule(preview: preview)
    }

    func hide(_ preview: MachineCodePreview) {
        if desiredPreview === preview { pause() }
    }

    func pause() {
        guard desiredPreview != nil else { return }
        schedule(preview: nil)
    }

    func finish(_ completion: @escaping () -> Void) {
        guard !finishing, !abandoned else { return }
        finishing = true
        schedule(preview: nil, then: completion)
    }

    func abandon() {
        guard !abandoned else { return }
        abandoned = true
        schedule(preview: nil)
    }

    func reportFailure(from source: Any?) {
        guard let installed, installed.generation == generation,
              let session = source as? AVCaptureSession, installed.pipeline.session === session else { return }
        failed()
    }

    private func failed() {
        guard desiredPreview != nil, !finishing, !abandoned else { return }
        schedule(preview: nil, then: onUnavailable)
    }

    private func schedule(preview: MachineCodePreview?, then completion: (() -> Void)? = nil) {
        desiredPreview = preview
        generation += 1
        let request = generation
        let previous = transition
        // Keep each start behind the previous hardware teardown, even when SwiftUI
        // removes a preview and creates another during an interactive transition.
        transition = Task {
            await previous?.value
            guard generation == request else { return }
            defer { if generation == request { transition = nil } }

            if let installed {
                self.installed = nil
                await installed.pipeline.stop()
                installed.preview.clear()
                await installed.pipeline.removeInputsAndOutputs()
            }
            guard generation == request, !abandoned else { return }
            completion?()
            guard let preview else { return }

            let pipeline = makePipeline()
            // The hardware may remain installed after a new request has
            // superseded it. Remember which request owns its callbacks.
            installed = (request, preview, pipeline)
            let device = await pipeline.configure(delegate: self)
            guard generation == request else { return }
            guard let device else { failed(); return }
            preview.show(pipeline.session, device: device)
            let running = await pipeline.start()
            if generation == request, !running { failed() }
        }
    }

    func metadataOutput(_ output: AVCaptureMetadataOutput, didOutput metadataObjects: [AVMetadataObject],
                        from connection: AVCaptureConnection) {
        guard !finishing, !abandoned, let installed, installed.generation == generation,
              installed.pipeline.output === output else { return }
        for object in metadataObjects.prefix(4) {
            if let code = (object as? AVMetadataMachineReadableCodeObject)?.stringValue { onCode?(code) }
            if installed.generation != generation { return }
        }
    }
}

@MainActor
protocol MachineCodeCaptureBackend: AnyObject {
    var session: AVCaptureSession { get }
    var output: AVCaptureMetadataOutput { get }
    func configure(delegate: MachineCodeCapture) async -> AVCaptureDevice?
    func start() async -> Bool
    func stop() async
    func removeInputsAndOutputs() async
}

/// Serializes all capture hardware calls off the main thread. The main actor
/// connects the preview only between committed configuration and start, then
/// clears it after stop completes and before the inputs and outputs are removed.
private nonisolated final class CameraPipeline: MachineCodeCaptureBackend, @unchecked Sendable {
    let session = AVCaptureSession()
    let output = AVCaptureMetadataOutput()
    private let queue = DispatchQueue(label: "dev.frankenremote.setup-camera", qos: .userInitiated)

    func configure(delegate: MachineCodeCapture) async -> AVCaptureDevice? {
        await perform {
            guard let device = AVCaptureDevice.default(.builtInWideAngleCamera, for: .video, position: .back),
                  let input = try? AVCaptureDeviceInput(device: device) else { return nil }
            self.session.beginConfiguration()
            if self.session.canAddInput(input) { self.session.addInput(input) }
            if self.session.canSetSessionPreset(.hd1280x720) { self.session.sessionPreset = .hd1280x720 }
            if self.session.canAddOutput(self.output) { self.session.addOutput(self.output) }
            self.session.commitConfiguration()
            guard self.session.inputs.contains(input), self.session.outputs.contains(self.output),
                  self.output.availableMetadataObjectTypes.contains(.qr) else { return nil }
            self.output.setMetadataObjectsDelegate(delegate, queue: .main)
            self.output.metadataObjectTypes = [.qr]
            return device
        }
    }

    func start() async -> Bool {
        await perform {
            self.session.startRunning()
            return self.session.isRunning
        }
    }

    func stop() async {
        await perform {
            self.output.setMetadataObjectsDelegate(nil, queue: nil)
            self.session.stopRunning()
        }
    }

    func removeInputsAndOutputs() async {
        await perform {
            self.session.beginConfiguration()
            self.session.outputs.forEach { self.session.removeOutput($0) }
            self.session.inputs.forEach { self.session.removeInput($0) }
            self.session.commitConfiguration()
        }
    }

    private func perform<T>(_ operation: @escaping @Sendable () -> T) async -> T {
        await withCheckedContinuation { continuation in
            queue.async { continuation.resume(returning: operation()) }
        }
    }
}
