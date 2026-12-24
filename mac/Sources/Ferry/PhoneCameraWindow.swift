import AppKit
import AVFoundation
import FerryCore
import SwiftUI

/// P11: an Android phone's camera in a window on this Mac (Camera turned on in Ferry on the
/// phone). An iPhone uses Apple's Continuity Camera instead, which needs no Ferry. When the phone
/// stops, the last picture stays and the window says why.
///
/// Other apps (FaceTime, Zoom, Meet, Teams) can't pick it yet: that needs the Core Media I/O
/// camera extension, which isn't built.
@MainActor final class PhoneCameraWindow: NSWindowController, NSWindowDelegate {
    private let model: AppModel
    private let peer: FfiPeer
    private let view = PhoneCameraView()
    private let state = PhoneCameraState()
    private var closed = false
    private var session: CameraSession?

    init(model: AppModel, peer: FfiPeer) {
        self.model = model
        self.peer = peer
        // a phone held upright, until its first header gives the real shape
        let w = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 360, height: 640),
                         styleMask: [.titled, .closable, .resizable, .miniaturizable, .fullSizeContentView], backing: .buffered, defer: false)
        w.title = "\(peer.name) camera"
        w.titleVisibility = .hidden
        w.titlebarAppearsTransparent = true
        w.appearance = NSAppearance(named: .darkAqua) // the picture sits on black in light mode too
        w.backgroundColor = .black
        w.isMovableByWindowBackground = true
        w.contentView = view
        w.contentAspectRatio = NSSize(width: 9, height: 16)
        w.contentMinSize = NSSize(width: 270, height: 270)
        w.center()
        super.init(window: w)
        w.delegate = self
        let overlay = NSHostingView(rootView: PhoneCameraOverlay(state: state, flip: { [weak self] in
            self?.state.front.toggle()
            self?.open()
        }, restart: { [weak self] in self?.open() }))
        overlay.sizingOptions = [] // the video decides the window's size
        overlay.frame = view.bounds
        overlay.autoresizingMask = [.width, .height]
        view.addSubview(overlay)
    }

    @available(*, unavailable) required init?(coder: NSCoder) { fatalError() }

    func start() {
        showWindow(nil)
        open()
    }

    /// Starts the chosen camera, stopping the one that's running first.
    private func open() {
        state.phase = .starting
        let old = session
        session = nil
        let mirrored = state.front
        Task {
            await old?.stop()
            let display = view.display
            display.sampleBufferRenderer.flush(removingDisplayedImage: true, completionHandler: nil)
            guard let node = model.node else { return state.phase = .stopped("Ferry is still starting on this Mac") }
            let sink = CameraSink(video: VideoSink(layer: display) { [weak self] in
                Task { @MainActor in try? await self?.session?.keyframe() }
            }, shape: { [weak self] size, rotation in
                Task { @MainActor in self?.shape(size, rotation: rotation, mirrored: mirrored) }
            }, live: { [weak self] in
                Task { @MainActor in self?.state.phase = .live }
            }, ended: { [weak self] why in
                Task { @MainActor in self?.state.phase = .stopped(why) }
            })
            do {
                let s = try await connect(node, sink, retry: old != nil)
                // closed while it was starting: don't leave the phone's camera on
                if closed { return await s.stop() }
                session = s
            } catch {
                state.phase = .stopped("\(error)")
            }
        }
    }

    /// `retry`: the phone may still be letting go of the camera we just stopped.
    private func connect(_ node: FerryNode, _ sink: CameraSink, retry: Bool) async throws -> CameraSession {
        var tries = retry ? 10 : 1
        while true {
            do {
                return try await node.openCamera(peerId: peer.id, lens: state.front ? 1 : 0, width: 1280, height: 720, fps: 30, codec: 1, sink: sink)
            } catch let FerryError.Failed(reason) where tries > 1 && reason.contains("already in use by Ferry") {
                tries -= 1
                try await Task.sleep(for: .milliseconds(200))
            }
        }
    }

    /// Turns the picture upright and gives the window its shape, so there are no bars around it. `rotation` is clockwise;
    /// a positive layer angle turns counterclockwise on a Mac. The front camera is mirrored, like a selfie preview.
    private func shape(_ size: CGSize, rotation: UInt16, mirrored: Bool) {
        let turn = CGAffineTransform(rotationAngle: -CGFloat(rotation) * .pi / 180)
        view.display.setAffineTransform(mirrored ? turn.concatenating(CGAffineTransform(scaleX: -1, y: 1)) : turn)
        view.needsLayout = true
        let upright = rotation % 180 == 0 ? size : CGSize(width: size.height, height: size.width)
        guard let w = window, upright.width > 0, upright.height > 0, w.contentAspectRatio != upright else { return }
        w.contentAspectRatio = upright
        guard !w.styleMask.contains(.fullScreen) else { return }
        let now = view.bounds.size
        let scale = max(now.width, now.height) / max(upright.width, upright.height)
        w.setContentSize(NSSize(width: upright.width * scale, height: upright.height * scale))
    }

    func windowWillClose(_ notification: Notification) {
        closed = true
        if let s = session { Task.detached { await s.stop() } }
        session = nil
        model.cameraWindows[peer.id] = nil
    }
}

/// The video, filling the window.
final class PhoneCameraView: NSView {
    let display = AVSampleBufferDisplayLayer()

    override init(frame: NSRect) {
        super.init(frame: frame)
        wantsLayer = true
        layer?.backgroundColor = .black
        display.videoGravity = .resizeAspect
        layer?.addSublayer(display)
    }

    @available(*, unavailable) required init?(coder: NSCoder) { fatalError() }

    override func layout() {
        super.layout()
        CATransaction.begin()
        CATransaction.setDisableActions(true) // follow a resize without lagging behind it
        display.frame = bounds
        CATransaction.commit()
    }
}

/// The camera's records into the same video path as the remote phone, plus its shape, the first picture and the end.
final class CameraSink: FfiCameraSink, @unchecked Sendable {
    private let video: VideoSink
    private let shape: @Sendable (CGSize, UInt16) -> Void
    private let live: @Sendable () -> Void
    private let ended: @Sendable (String) -> Void
    private var isLive = false // records arrive one at a time

    init(video: VideoSink, shape: @escaping @Sendable (CGSize, UInt16) -> Void, live: @escaping @Sendable () -> Void,
         ended: @escaping @Sendable (String) -> Void) {
        self.video = video
        self.shape = shape
        self.live = live
        self.ended = ended
    }

    func onHeader(codec: UInt8, width: UInt16, height: UInt16, rotation: UInt16) {
        video.onHeader(codec: codec, width: width, height: height, rotation: rotation)
        shape(CGSize(width: Int(width), height: Int(height)), rotation)
    }

    func onFrame(ptsUs: UInt64, flags: UInt8, data: Data) {
        video.onFrame(ptsUs: ptsUs, flags: flags, data: data)
        if !isLive, flags & 2 == 0 {
            isLive = true
            live()
        }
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
