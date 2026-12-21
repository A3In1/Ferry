import AppKit
import AVFoundation
import FerryCore

/// P11: an Android phone's camera in a window on this Mac (Camera turned on in Ferry on the
/// phone). An iPhone uses Apple's Continuity Camera instead, which needs no Ferry. When the phone
/// stops, the last picture stays.
///
/// Other apps (FaceTime, Zoom, Meet, Teams) can't pick it yet: that needs the Core Media I/O
/// camera extension, which isn't built.
@MainActor final class PhoneCameraWindow: NSWindowController, NSWindowDelegate {
    private let model: AppModel
    private let peer: FfiPeer
    private let display = AVSampleBufferDisplayLayer()
    private let status = NSTextField(labelWithString: "Starting the phone's camera…")
    private var session: CameraSession?

    init(model: AppModel, peer: FfiPeer) {
        self.model = model
        self.peer = peer
        let w = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 720, height: 480),
                         styleMask: [.titled, .closable, .resizable, .miniaturizable], backing: .buffered, defer: false)
        w.title = "\(peer.name) camera"
        let view = NSView()
        view.wantsLayer = true
        view.layer?.backgroundColor = NSColor.black.cgColor
        display.videoGravity = .resizeAspect
        display.autoresizingMask = [.layerWidthSizable, .layerHeightSizable]
        view.layer?.addSublayer(display)
        status.textColor = .secondaryLabelColor
        status.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(status)
        NSLayoutConstraint.activate([
            status.leadingAnchor.constraint(equalTo: view.leadingAnchor, constant: 8),
            status.bottomAnchor.constraint(equalTo: view.bottomAnchor, constant: -8),
        ])
        w.contentView = view
        w.center()
        super.init(window: w)
        w.delegate = self
    }

    @available(*, unavailable) required init?(coder: NSCoder) { fatalError() }

    func start() {
        showWindow(nil)
        display.frame = window?.contentView?.bounds ?? .zero
        Task {
            guard let node = model.node else { return }
            let sink = CameraSink(video: VideoSink(layer: display) { [weak self] in
                Task { @MainActor in try? await self?.session?.keyframe() }
            }, rotate: { [weak self] r in
                Task { @MainActor in self?.rotate(r) }
            }, ended: { [weak self] why in
                Task { @MainActor in self?.status.stringValue = "\(why). The last picture stays." }
            })
            do {
                session = try await node.openCamera(peerId: peer.id, lens: 0, width: 1280, height: 720, fps: 30, codec: 1, sink: sink)
                status.stringValue = ""
            } catch {
                status.stringValue = "\(error)"
            }
        }
    }

    private func rotate(_ degrees: UInt16) {
        display.setAffineTransform(CGAffineTransform(rotationAngle: CGFloat(degrees) * .pi / 180))
        display.frame = window?.contentView?.bounds ?? .zero
    }

    func windowWillClose(_ notification: Notification) {
        if let s = session { Task.detached { await s.stop() } }
        session = nil
        model.cameraWindows[peer.id] = nil
    }
}

/// The camera's records into the same video path as the remote phone, plus rotation and the end.
final class CameraSink: FfiCameraSink, @unchecked Sendable {
    private let video: VideoSink
    private let rotate: @Sendable (UInt16) -> Void
    private let ended: @Sendable (String) -> Void

    init(video: VideoSink, rotate: @escaping @Sendable (UInt16) -> Void, ended: @escaping @Sendable (String) -> Void) {
        self.video = video
        self.rotate = rotate
        self.ended = ended
    }

    func onHeader(codec: UInt8, width: UInt16, height: UInt16, rotation: UInt16) {
        video.onHeader(codec: codec, width: width, height: height, rotation: rotation)
        rotate(rotation)
    }

    func onFrame(ptsUs: UInt64, flags: UInt8, data: Data) {
        video.onFrame(ptsUs: ptsUs, flags: flags, data: data)
    }

    func onEnd(reason: String) {
        ended(reason)
    }
}

extension AppModel {
    /// P11: open (or bring forward) the camera window for an Android phone.
    func openPhoneCamera(_ peer: FfiPeer) {
        if let w = cameraWindows[peer.id] { return w.showWindow(nil) }
        let w = PhoneCameraWindow(model: self, peer: peer)
        cameraWindows[peer.id] = w
        w.start()
    }

    /// P11.3: an iPhone is a camera on a Mac through Continuity Camera; Ferry only explains it.
    func explainContinuityCamera(_ peer: FfiPeer) {
        showAlert("\(peer.name) works as a camera on its own",
                  "Continuity Camera: pick \(peer.name) as the camera in FaceTime, Zoom, Meet or Teams. It needs both devices "
                      + "signed in to the same Apple Account, with Wi-Fi and Bluetooth on.")
    }
}
