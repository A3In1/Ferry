import AppKit
import AVFoundation
import CoreMedia
import FerryCore
import FerryLogic
import LocalAuthentication

/// P10.3: an Android phone, even locked and far away, used from this Mac (developer mode). The Mac's
/// own login (Touch ID or password) comes first, every session; the phone's lock screen shows here
/// and its PIN is typed like any other keys, never kept. Closing the window ends the session and
/// turns wireless debugging off on the phone.
@MainActor final class RemotePhoneWindow: NSWindowController, NSWindowDelegate {
    private let model: AppModel
    private let peer: FfiPeer
    private let view = RemoteView()
    private var session: RemoteSession?

    init(model: AppModel, peer: FfiPeer) {
        self.model = model
        self.peer = peer
        let w = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 380, height: 800),
                         styleMask: [.titled, .closable, .resizable, .miniaturizable], backing: .buffered, defer: false)
        w.title = "\(peer.name) (remote)"
        w.contentView = view
        w.center()
        super.init(window: w)
        w.delegate = self
        view.onInput = { [weak self] in self?.send($0) }
    }

    @available(*, unavailable) required init?(coder: NSCoder) { fatalError() }

    func start() {
        showWindow(nil)
        let ctx = LAContext()
        ctx.evaluatePolicy(.deviceOwnerAuthentication, localizedReason: "use \(peer.name) from this Mac") { ok, _ in
            Task { @MainActor in
                guard ok else { return self.close() }
                await self.connect()
            }
        }
    }

    private func connect() async {
        guard let node = model.node else { return }
        do {
            session = try await node.openRemotePhone(peerId: peer.id, adbPath: "", maxSize: 1920, screenOff: false, video: view.sink)
            window?.makeFirstResponder(view)
        } catch {
            model.showAlert("Couldn't use \(peer.name)",
                            "\(error)\n\nOn the phone: turn on Developer options and Wireless debugging, allow this Mac once, "
                                + "and turn on Remote phone in Ferry.")
            close()
        }
    }

    private func send(_ input: RemoteView.Input) {
        guard let s = session else { return }
        Task.detached {
            switch input {
            case let .touch(a, x, y): try? await s.touch(action: a, x: x, y: y)
            case let .key(hid, down, mods): try? await s.key(hidUsage: hid, down: down, modifiers: mods)
            case let .scroll(x, y, dx, dy): try? await s.scroll(x: x, y: y, dx: dx, dy: dy)
            case let .button(b): try? await s.button(button: b)
            case .keyframe: try? await s.keyframe()
            }
        }
    }

    func windowWillClose(_ notification: Notification) {
        if let s = session { Task.detached { await s.stop() } }
        session = nil
        model.remoteWindows[peer.id] = nil
    }
}

/// The video (AVSampleBufferDisplayLayer) and the input it turns into touches and keys.
final class RemoteView: NSView {
    enum Input {
        case touch(UInt8, Float, Float)
        case key(UInt16, Bool, UInt8)
        case scroll(Float, Float, Float, Float)
        case button(UInt8)
        case keyframe
    }

    var onInput: (Input) -> Void = { _ in }
    let display = AVSampleBufferDisplayLayer()
    lazy var sink = VideoSink(layer: display) { [weak self] in
        Task { @MainActor in self?.onInput(.keyframe) }
    }

    override init(frame: NSRect) {
        super.init(frame: frame)
        wantsLayer = true
        layer?.backgroundColor = NSColor.black.cgColor
        display.videoGravity = .resizeAspect
        layer?.addSublayer(display)
    }

    @available(*, unavailable) required init?(coder: NSCoder) { fatalError() }

    override func layout() {
        super.layout()
        display.frame = bounds
    }

    override var acceptsFirstResponder: Bool { true }

    /// 0…1 of the video, inside the letterboxed picture.
    private func at(_ e: NSEvent) -> (Float, Float) {
        let p = convert(e.locationInWindow, from: nil)
        let video = sink.size == .zero ? bounds.size : sink.size
        let scale = min(bounds.width / video.width, bounds.height / video.height)
        let w = video.width * scale, h = video.height * scale
        let x0 = (bounds.width - w) / 2, y0 = (bounds.height - h) / 2
        return (Float((p.x - x0) / w), Float(1 - (p.y - y0) / h))
    }

    override func mouseDown(with e: NSEvent) { let (x, y) = at(e); onInput(.touch(0, x, y)) }
    override func mouseDragged(with e: NSEvent) { let (x, y) = at(e); onInput(.touch(2, x, y)) }
    override func mouseUp(with e: NSEvent) { let (x, y) = at(e); onInput(.touch(1, x, y)) }
    override func rightMouseDown(with e: NSEvent) { onInput(.button(0)) } // back, like a mouse's right button on Android
    override func scrollWheel(with e: NSEvent) {
        let (x, y) = at(e)
        let k: CGFloat = e.hasPreciseScrollingDeltas ? 0.1 : 1
        onInput(.scroll(x, y, Float(e.scrollingDeltaX * k), Float(e.scrollingDeltaY * k)))
    }

    override func keyDown(with e: NSEvent) {
        guard !e.isARepeat, let hid = macKeyToHid(kvk: e.keyCode) else { return }
        onInput(.key(hid, true, hidModifiers(UInt64(e.modifierFlags.rawValue))))
    }

    override func keyUp(with e: NSEvent) {
        guard let hid = macKeyToHid(kvk: e.keyCode) else { return }
        onInput(.key(hid, false, hidModifiers(UInt64(e.modifierFlags.rawValue))))
    }

    override func flagsChanged(with e: NSEvent) {
        guard let flag = modifierFlag(forKey: e.keyCode), let hid = macKeyToHid(kvk: e.keyCode) else { return }
        let raw = UInt64(e.modifierFlags.rawValue)
        onInput(.key(hid, raw & flag != 0, hidModifiers(raw)))
    }
}

/// Turns Annex-B frames from Rust into sample buffers for the layer (called on Rust's threads).
final class VideoSink: FfiRemoteVideo, @unchecked Sendable {
    private let layer: AVSampleBufferDisplayLayer
    private let lock = NSLock()
    private var format: CMVideoFormatDescription?
    private var parameterSets: [Data] = []
    private let askKeyframe: @Sendable () -> Void
    private(set) var size = CGSize.zero

    init(layer: AVSampleBufferDisplayLayer, askKeyframe: @escaping @Sendable () -> Void) {
        self.layer = layer
        self.askKeyframe = askKeyframe
    }

    func onHeader(codec: UInt8, width: UInt16, height: UInt16, rotation: UInt16) {
        lock.withLock { size = CGSize(width: Int(width), height: Int(height)) }
    }

    func onFrame(ptsUs: UInt64, flags: UInt8, data: Data) {
        lock.lock()
        defer { lock.unlock() }
        if flags & 2 != 0 {
            parameterSets = AnnexB.units(data).filter { [7, 8].contains(AnnexB.type($0)) }
            format = makeFormat()
            return
        }
        guard let format else { return }
        let avcc = AnnexB.avcc(data)
        guard !avcc.isEmpty, let sample = makeSample(avcc, format: format, pts: ptsUs) else { return }
        DispatchQueue.main.async { [layer, askKeyframe] in
            if layer.status == .failed {
                layer.flush()
                askKeyframe()
            }
            layer.enqueue(sample)
        }
    }

    private func makeFormat() -> CMVideoFormatDescription? {
        guard parameterSets.count >= 2 else { return nil }
        var fmt: CMVideoFormatDescription?
        let sets = parameterSets.map { [UInt8]($0) }
        let status: OSStatus = sets[0].withUnsafeBufferPointer { sps in
            sets[1].withUnsafeBufferPointer { pps in
                let ptrs = [sps.baseAddress!, pps.baseAddress!]
                let sizes = [sets[0].count, sets[1].count]
                return CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    allocator: nil, parameterSetCount: 2, parameterSetPointers: ptrs, parameterSetSizes: sizes,
                    nalUnitHeaderLength: 4, formatDescriptionOut: &fmt)
            }
        }
        return status == noErr ? fmt : nil
    }

    private func makeSample(_ data: Data, format: CMVideoFormatDescription, pts: UInt64) -> CMSampleBuffer? {
        var block: CMBlockBuffer?
        guard CMBlockBufferCreateWithMemoryBlock(allocator: nil, memoryBlock: nil, blockLength: data.count, blockAllocator: nil,
                                                 customBlockSource: nil, offsetToData: 0, dataLength: data.count, flags: 0,
                                                 blockBufferOut: &block) == noErr, let block else { return nil }
        let copied = data.withUnsafeBytes { CMBlockBufferReplaceDataBytes(with: $0.baseAddress!, blockBuffer: block, offsetIntoDestination: 0,
                                                                         dataLength: data.count) }
        guard copied == noErr else { return nil }
        var sample: CMSampleBuffer?
        var timing = CMSampleTimingInfo(duration: .invalid, presentationTimeStamp: CMTime(value: CMTimeValue(pts), timescale: 1_000_000),
                                        decodeTimeStamp: .invalid)
        var size = data.count
        guard CMSampleBufferCreateReady(allocator: nil, dataBuffer: block, formatDescription: format, sampleCount: 1,
                                        sampleTimingEntryCount: 1, sampleTimingArray: &timing, sampleSizeEntryCount: 1,
                                        sampleSizeArray: &size, sampleBufferOut: &sample) == noErr, let sample else { return nil }
        // show as soon as it arrives: no clock, lowest latency
        if let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: true) as? [NSMutableDictionary] {
            attachments.first?[kCMSampleAttachmentKey_DisplayImmediately] = true
        }
        return sample
    }
}

extension AppModel {
    /// P10.3: open (or bring forward) the remote-phone window for an Android phone.
    func openRemotePhone(_ peer: FfiPeer) {
        if let w = remoteWindows[peer.id] { return w.showWindow(nil) }
        let w = RemotePhoneWindow(model: self, peer: peer)
        remoteWindows[peer.id] = w
        w.start()
    }

    /// P10.4: Apple's iPhone Mirroring (macOS 15) for an iPhone; Ferry only opens it.
    static let iPhoneMirroring = URL(fileURLWithPath: "/System/Applications/iPhone Mirroring.app")

    func openIPhoneMirroring() {
        guard FileManager.default.fileExists(atPath: Self.iPhoneMirroring.path) else {
            showAlert("iPhone Mirroring isn't on this Mac", "It needs macOS 15 or later, and isn't available in the EU.")
            return
        }
        NSWorkspace.shared.open(Self.iPhoneMirroring)
    }
}
