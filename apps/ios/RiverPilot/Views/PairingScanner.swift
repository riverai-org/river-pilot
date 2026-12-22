import AVFoundation
import SwiftUI

/// What the camera reads, sorted: a pairing link once, however long the code
/// stays in view, and any other code as not ours.
struct PairingScans: Equatable {
    enum Reading: Equatable {
        case link(String)
        case notPairing
        /// The code just read, still in view.
        case seen
    }

    private var last: String?

    /// Whether the code last read was a pairing link, which is not taken again by itself.
    var holdsLink: Bool { last.map(Self.isLink) ?? false }

    mutating func read(_ text: String) -> Reading {
        guard text != last else { return .seen }
        last = text
        return Self.isLink(text) ? .link(text) : .notPairing
    }

    /// Takes the same code again: the user cancelled, or asked to try again.
    mutating func reset() { last = nil }

    private static func isLink(_ text: String) -> Bool { text.lowercased().hasPrefix("river-pilot:") }
}

/// Whether this phone can scan.
enum PairingCamera: Equatable {
    /// The user has not answered iOS's camera question yet.
    case asking
    case ready
    /// The user, or a restriction, keeps the camera from River Pilot.
    case refused
    /// No camera here, as in the simulator.
    case missing

    /// Asks for the camera the first time; after that iOS answers at once.
    static func request() async -> PairingCamera {
        guard AVCaptureDevice.default(for: .video) != nil else { return .missing }
        return await AVCaptureDevice.requestAccess(for: .video) ? .ready : .refused
    }
}

/// The back camera's live picture, reporting each QR code it reads. Frames
/// stay on the phone: nothing is recorded, and only a code's text leaves here.
struct PairingScanner: UIViewRepresentable {
    /// Off while a pairing runs, so the camera stops.
    let running: Bool
    let found: @MainActor (String) -> Void

    func makeCoordinator() -> QRCapture { QRCapture() }

    func makeUIView(context: Context) -> PreviewView {
        let view = PreviewView()
        view.preview.videoGravity = .resizeAspectFill
        view.preview.session = context.coordinator.session
        context.coordinator.attachPreview(view)
        return view
    }

    func updateUIView(_ view: PreviewView, context: Context) {
        context.coordinator.found = found
        context.coordinator.attachPreview(view)
        context.coordinator.run(running)
    }

    static func dismantleUIView(_ view: PreviewView, coordinator: QRCapture) {
        coordinator.found = nil
        coordinator.detachPreview(view)
        coordinator.run(false)
    }

    final class PreviewView: UIView {
        override class var layerClass: AnyClass { AVCaptureVideoPreviewLayer.self }
        var preview: AVCaptureVideoPreviewLayer { layer as! AVCaptureVideoPreviewLayer }
        var onLayoutOrWindowChange: (() -> Void)?

        override func didMoveToWindow() {
            super.didMoveToWindow()
            onLayoutOrWindowChange?()
        }

        override func layoutSubviews() {
            super.layoutSubviews()
            onLayoutOrWindowChange?()
        }
    }
}

/// The capture session behind the scanner. Starting and stopping it blocks,
/// so both run on a queue of their own, in order, never on the main thread.
@MainActor
final class QRCapture: NSObject, AVCaptureMetadataOutputObjectsDelegate {
    /// Configured and started only on `queue`.
    nonisolated(unsafe) let session = AVCaptureSession()
    nonisolated private let queue = DispatchQueue(label: "ai.river.pilot.pairing-scanner")
    var found: (@MainActor (String) -> Void)?
    private var running = false
    private weak var previewView: PairingScanner.PreviewView?
    private var cameraDevice: AVCaptureDevice?
    private var rotationCoordinator: AVCaptureDevice.RotationCoordinator?
    private var rotationObservation: NSKeyValueObservation?

    func attachPreview(_ view: PairingScanner.PreviewView) {
        guard previewView !== view else {
            applyPreviewRotation()
            return
        }
        previewView = view
        view.onLayoutOrWindowChange = { [weak self] in
            self?.rebuildRotationCoordinatorIfNeeded()
            self?.applyPreviewRotation()
        }
        rebuildRotationCoordinatorIfNeeded()
        applyPreviewRotation()
    }

    func detachPreview(_ view: PairingScanner.PreviewView) {
        guard previewView === view else { return }
        view.onLayoutOrWindowChange = nil
        previewView = nil
        rotationObservation?.invalidate()
        rotationObservation = nil
        rotationCoordinator = nil
    }

    private func rebuildRotationCoordinatorIfNeeded() {
        guard let view = previewView, let camera = cameraDevice else { return }
        if rotationCoordinator == nil {
            let coordinator = AVCaptureDevice.RotationCoordinator(device: camera, previewLayer: view.preview)
            rotationCoordinator = coordinator
            rotationObservation = coordinator.observe(\.videoRotationAngleForHorizonLevelPreview, options: [.initial, .new]) { [weak self] _, _ in
                Task { @MainActor [weak self] in
                    self?.applyPreviewRotation()
                }
            }
        }
    }

    private func applyPreviewRotation() {
        guard let view = previewView, let connection = view.preview.connection else { return }
        let angle: CGFloat
        if let coordinator = rotationCoordinator {
            angle = coordinator.videoRotationAngleForHorizonLevelPreview
        } else {
            let orientation = view.window?.windowScene?.effectiveGeometry.interfaceOrientation ?? .portrait
            angle = switch orientation {
            case .portrait: 90
            case .portraitUpsideDown: 270
            case .landscapeLeft: 180
            case .landscapeRight: 0
            default: 90
            }
        }
        guard connection.isVideoRotationAngleSupported(angle), connection.videoRotationAngle != angle else { return }
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        connection.videoRotationAngle = angle
        CATransaction.commit()
    }

    func run(_ on: Bool) {
        guard on != running else { return }
        running = on
        queue.async { [self] in
            if on {
                let device = configure()
                session.startRunning()
                Task { @MainActor [weak self] in
                    guard let self else { return }
                    if let device, self.cameraDevice !== device {
                        self.cameraDevice = device
                        self.rotationObservation?.invalidate()
                        self.rotationObservation = nil
                        self.rotationCoordinator = nil
                    }
                    self.rebuildRotationCoordinatorIfNeeded()
                    self.applyPreviewRotation()
                }
            } else {
                session.stopRunning()
            }
        }
    }

    nonisolated private func configure() -> AVCaptureDevice? {
        if let existing = (session.inputs.first as? AVCaptureDeviceInput)?.device {
            return existing
        }
        guard let camera = AVCaptureDevice.default(for: .video),
            let input = try? AVCaptureDeviceInput(device: camera)
        else { return nil }
        session.beginConfiguration()
        defer { session.commitConfiguration() }
        let output = AVCaptureMetadataOutput()
        guard session.canAddInput(input), session.canAddOutput(output) else { return camera }
        session.addInput(input)
        session.addOutput(output)
        output.setMetadataObjectsDelegate(self, queue: .main)
        if output.availableMetadataObjectTypes.contains(.qr) { output.metadataObjectTypes = [.qr] }
        return camera
    }

    nonisolated func metadataOutput(
        _ output: AVCaptureMetadataOutput, didOutput objects: [AVMetadataObject], from connection: AVCaptureConnection
    ) {
        let texts = objects.compactMap { ($0 as? AVMetadataMachineReadableCodeObject)?.stringValue }
        // Delivered on the main queue, as asked above.
        MainActor.assumeIsolated {
            guard running else { return }
            texts.forEach { found?($0) }
        }
    }
}
