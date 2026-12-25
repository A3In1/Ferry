import AppKit
import ApplicationServices
import FerryCore
import FerryLogic
import UserNotifications

/// P9: Share Cursor to a computer (Windows, Linux or another Mac) over FSP2. Pushing past the chosen
/// edge parks and hides the Mac pointer, and the mouse and keyboard drive the other computer until
/// its pointer comes back out of the same edge or Control-Option-Escape. The core sends motion
/// in datagrams, clicks and keys in order, and a heartbeat, so the other side releases every key
/// if this Mac goes quiet.
@MainActor final class ComputerCrossing {
    let peerId: String
    let edge: ScreenEdge
    private let model: AppModel
    private var tap: CFMachPort?
    private var watch: CFMachPort?
    private var sources: [CFRunLoopSource] = []
    private var observers: [(NotificationCenter, NSObjectProtocol)] = []
    private var push = EdgePush()
    private var link: ControlLink?
    private var opening = false
    private var crossed = false
    private var parkedAt = CGPoint.zero
    private var armedAt = Date.distantPast
    /// Why crossing can't work right now, for the menu (nil = fine).
    private(set) var problem: String?

    init?(model: AppModel, peerId: String, edge: ScreenEdge) {
        self.model = model
        self.peerId = peerId
        self.edge = edge
        let types: [CGEventType] = [.mouseMoved, .leftMouseDown, .leftMouseUp, .leftMouseDragged, .rightMouseDown, .rightMouseUp,
                                    .rightMouseDragged, .otherMouseDown, .otherMouseUp, .otherMouseDragged, .scrollWheel,
                                    .keyDown, .keyUp, .flagsChanged]
        guard let tap = addTap(.defaultTap, .headInsertEventTap, types, { _, type, event, me in
            let c = Unmanaged<ComputerCrossing>.fromOpaque(me!).takeUnretainedValue()
            let swallow = MainActor.assumeIsolated { c.handle(type, event) }
            return swallow ? nil : Unmanaged.passUnretained(event)
        }) else { return nil }
        CGEvent.tapEnable(tap: tap, enable: false)
        self.tap = tap
        guard let watch = addTap(.listenOnly, .tailAppendEventTap, [.mouseMoved], { _, type, event, me in
            let c = Unmanaged<ComputerCrossing>.fromOpaque(me!).takeUnretainedValue()
            MainActor.assumeIsolated { c.watched(type, event) }
            return Unmanaged.passUnretained(event)
        }) else {
            CFMachPortInvalidate(tap)
            return nil
        }
        self.watch = watch
        let ws = NSWorkspace.shared.notificationCenter
        for (center, name) in [(ws, NSWorkspace.willSleepNotification), (ws, NSWorkspace.sessionDidResignActiveNotification),
                               (NotificationCenter.default, NSApplication.didChangeScreenParametersNotification),
                               (DistributedNotificationCenter.default(), Notification.Name("com.apple.screenIsLocked"))] {
            observers.append((center, center.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.takeBack("\(name.rawValue)") }
            }))
        }
    }

    private func addTap(_ options: CGEventTapOptions, _ place: CGEventTapPlacement, _ types: [CGEventType],
                        _ callback: CGEventTapCallBack) -> CFMachPort? {
        guard let tap = CGEvent.tapCreate(tap: .cgSessionEventTap, place: place, options: options,
                                          eventsOfInterest: types.reduce(0) { $0 | 1 << $1.rawValue }, callback: callback,
                                          userInfo: Unmanaged.passUnretained(self).toOpaque()) else { return nil }
        guard let source = CFMachPortCreateRunLoopSource(nil, tap, 0) else {
            CFMachPortInvalidate(tap)
            return nil
        }
        CFRunLoopAddSource(CFRunLoopGetMain(), source, .commonModes)
        sources.append(source)
        return tap
    }

    func stop() {
        takeBack("Share Cursor turned off")
        link?.end()
        link = nil
        for t in [tap, watch].compactMap(\.self) { CFMachPortInvalidate(t) }
        for s in sources {
            CFRunLoopRemoveSource(CFRunLoopGetMain(), s, .commonModes)
            CFRunLoopSourceInvalidate(s)
        }
        sources = []
        tap = nil
        watch = nil
        for (center, o) in observers { center.removeObserver(o) }
        observers = []
    }

    private func watched(_ type: CGEventType, _ event: CGEvent) {
        if type == .tapDisabledByTimeout || type == .tapDisabledByUserInput {
            if let watch { CGEvent.tapEnable(tap: watch, enable: true) }
            return
        }
        guard type == .mouseMoved, !crossed else { return }
        let p = event.location, dx = event.getDoubleValueField(.mouseEventDeltaX)
        guard edge == .right ? dx > 0 : dx < 0, let bounds = display(at: p),
              pushesEdge(edge, x: p.x, dx: dx, screenMinX: bounds.minX, screenMaxX: bounds.maxX)
        else { return push.reset() }
        guard display(at: CGPoint(x: edge == .right ? bounds.maxX + 1 : bounds.minX - 1, y: p.y)) == nil else {
            push.reset()
            problem = "another display is past the \(edge.rawValue) edge; choose the other edge in Settings → Cursor Crosses At"
            return
        }
        guard push.push(dx, at: ProcessInfo.processInfo.systemUptime) else { return }
        guard let link else {
            armedAt = .now
            return open()
        }
        cross(link, at: p, bounds: bounds)
    }

    private func open() {
        guard let node = model.node, !opening else { return }
        opening = true
        let name = model.peer(peerId)?.name ?? "the other computer"
        MacAuth.confirm("use \(name) with this Mac's mouse and keyboard") { [weak self] ok in
            guard let self, ok else {
                self?.opening = false
                return
            }
            armedAt = .now // the prompt may have taken a while: still cross once it's ready
            let listener = Listener(self)
            Task {
                do {
                    let l = try await node.openControl(peerId: self.peerId, listener: listener)
                    self.link = l
                    self.problem = nil
                    logger.notice("cursor: control link to \(name, privacy: .public) ready (\(l.targetWidth())x\(l.targetHeight()))")
                    // still pushing at the edge: cross now
                    if Date.now.timeIntervalSince(self.armedAt) < 2, let p = CGEvent(source: nil)?.location,
                       let b = self.display(at: p) {
                        self.cross(l, at: p, bounds: b)
                    }
                } catch {
                    self.problem = "\(name) didn't answer: \(error)"
                    logger.notice("cursor: control link failed: \(error, privacy: .public)")
                }
                self.opening = false
            }
        }
    }

    private func cross(_ link: ControlLink, at p: CGPoint, bounds: CGRect) {
        guard !crossed, AXIsProcessTrusted() else { return }
        let fraction = Float((p.y - bounds.minY) / max(bounds.height, 1))
        link.cross(edge: edge == .right ? .left : .right, fraction: fraction)
        crossed = true
        parkedAt = p
        if let tap { CGEvent.tapEnable(tap: tap, enable: true) }
        CGDisplayHideCursor(CGMainDisplayID())
        CGAssociateMouseAndMouseCursorPosition(0)
        logger.notice("cursor: crossed to \(self.model.peer(self.peerId)?.name ?? "computer", privacy: .public)")
    }

    /// The pointer is ours again; `at` puts it on our edge where it came back.
    func takeBack(_ why: String, at fraction: Float? = nil) {
        guard crossed else { return }
        crossed = false
        if fraction == nil { link?.takeBack() }
        if let tap { CGEvent.tapEnable(tap: tap, enable: false) }
        CGAssociateMouseAndMouseCursorPosition(1)
        if let fraction, let b = display(at: parkedAt) {
            let x = edge == .right ? b.maxX - 3 : b.minX + 2
            CGWarpMouseCursorPosition(CGPoint(x: x, y: b.minY + CGFloat(fraction) * b.height))
        }
        CGDisplayShowCursor(CGMainDisplayID())
        push.reset()
        logger.notice("cursor: back from the computer (\(why, privacy: .public))")
    }

    fileprivate func ended(_ reason: UInt8, _ detail: String) {
        takeBack("the session ended")
        link = nil
        if reason == 3 {
            let name = model.peer(peerId)?.name ?? "the other computer"
            problem = "\(name) doesn't allow this Mac's mouse and keyboard yet"
            model.showAlert("Allow this Mac on \(name)",
                            "On \(name), open Ferry and turn on \"Can use my mouse and keyboard\" for this Mac.")
        }
    }

    private func handle(_ type: CGEventType, _ event: CGEvent) -> Bool {
        if type == .tapDisabledByTimeout || type == .tapDisabledByUserInput {
            if crossed, !tapSurvives(tap, type) { takeBack("event tap disabled by macOS (\(type.rawValue))") }
            return false
        }
        guard crossed, let link else { return false }
        switch type {
        case .mouseMoved, .leftMouseDragged, .rightMouseDragged, .otherMouseDragged:
            link.motion(dx: Float(event.getDoubleValueField(.mouseEventDeltaX)),
                        dy: Float(event.getDoubleValueField(.mouseEventDeltaY)))
        case .leftMouseDown, .leftMouseUp, .rightMouseDown, .rightMouseUp, .otherMouseDown, .otherMouseUp:
            let down = [.leftMouseDown, .rightMouseDown, .otherMouseDown].contains(type)
            if let b = wireButton(event.getIntegerValueField(.mouseEventButtonNumber)) { link.button(button: b, down: down) }
        case .scrollWheel:
            let precise = event.getIntegerValueField(.scrollWheelEventIsContinuous) != 0
            let dy = precise ? event.getDoubleValueField(.scrollWheelEventPointDeltaAxis1) / 10
                : event.getDoubleValueField(.scrollWheelEventDeltaAxis1)
            let dx = precise ? event.getDoubleValueField(.scrollWheelEventPointDeltaAxis2) / 10
                : event.getDoubleValueField(.scrollWheelEventDeltaAxis2)
            link.scroll(dx: Float(dx), dy: Float(dy), flags: precise ? 1 : 0)
        case .keyDown, .keyUp:
            let kvk = UInt16(event.getIntegerValueField(.keyboardEventKeycode))
            if type == .keyDown, isTakeBackKey(kvk, flags: event.flags.rawValue) {
                takeBack("Control-Option-Escape")
                break
            }
            if event.getIntegerValueField(.keyboardEventAutorepeat) != 0 { break } // the other side repeats
            if let hid = macKeyToHid(kvk: kvk) {
                link.key(hidUsage: hid, down: type == .keyDown, modifiers: hidModifiers(event.flags.rawValue))
            }
        case .flagsChanged:
            let kvk = UInt16(event.getIntegerValueField(.keyboardEventKeycode))
            if let flag = modifierFlag(forKey: kvk), let hid = macKeyToHid(kvk: kvk) {
                link.key(hidUsage: hid, down: event.flags.rawValue & flag != 0, modifiers: hidModifiers(event.flags.rawValue))
            }
        default: break
        }
        return true
    }

    private func display(at p: CGPoint) -> CGRect? {
        var id = CGDirectDisplayID(), n: UInt32 = 0
        CGGetDisplaysWithPoint(p, 1, &id, &n)
        return n > 0 ? CGDisplayBounds(id) : nil
    }
}

/// Rust calls back on its own threads; hop to the main actor.
private final class Listener: FfiControlListener, @unchecked Sendable {
    private weak var crossing: ComputerCrossing?

    @MainActor init(_ crossing: ComputerCrossing) { self.crossing = crossing }

    func onReturned(edge: FfiEdge, fraction: Float) {
        Task { @MainActor [weak crossing] in crossing?.takeBack("came back", at: fraction) }
    }

    func onEnded(reason: UInt8, detail: String) {
        Task { @MainActor [weak crossing] in crossing?.ended(reason, detail) }
    }
}

/// P9 target: another computer's mouse and keyboard, posted on this Mac (needs Accessibility).
final class MacInjector: FfiInjector, @unchecked Sendable {
    private let lock = NSLock()
    private var held = Set<UInt8>()
    private var position = CGPoint.zero
    private var modifiers: UInt8 = 0
    private var scrolled = ScrollPixels()
    private let onEnter: @Sendable (Bool) -> Void

    /// `onEnter(true)` when the other pointer arrives, `false` when it leaves.
    init(onEnter: @escaping @Sendable (Bool) -> Void) { self.onEnter = onEnter }

    /// Every display together, in global points.
    private var desk: CGRect {
        var ids = [CGDirectDisplayID](repeating: 0, count: 16), n: UInt32 = 0
        CGGetActiveDisplayList(16, &ids, &n)
        return ids.prefix(Int(n)).map { CGDisplayBounds($0) }.reduce(CGRect.null) { $0.union($1) }
    }

    func width() -> UInt32 { UInt32(max(desk.width, 1)) }
    func height() -> UInt32 { UInt32(max(desk.height, 1)) }

    func act(action: FfiControlAction) {
        lock.lock()
        defer { lock.unlock() }
        let d = desk
        switch action {
        case let .enter(x, y), let .moveTo(x, y):
            if case .enter = action { onEnter(true) }
            position = CGPoint(x: d.minX + CGFloat(x) * (d.width - 1), y: d.minY + CGFloat(y) * (d.height - 1))
            let (type, button): (CGEventType, CGMouseButton) =
                held.contains(1) ? (.leftMouseDragged, .left) : held.contains(2) ? (.rightMouseDragged, .right)
                : held.isEmpty ? (.mouseMoved, .left) : (.otherMouseDragged, .center)
            CGEvent(mouseEventSource: nil, mouseType: type, mouseCursorPosition: position, mouseButton: button)?.post(tap: .cghidEventTap)
        case let .button(button, down):
            guard let n = cgButton(button) else { return }
            if down { held.insert(button) } else { held.remove(button) }
            let type: CGEventType = switch n {
            case 0: down ? .leftMouseDown : .leftMouseUp
            case 1: down ? .rightMouseDown : .rightMouseUp
            default: down ? .otherMouseDown : .otherMouseUp
            }
            let e = CGEvent(mouseEventSource: nil, mouseType: type, mouseCursorPosition: position,
                            mouseButton: CGMouseButton(rawValue: UInt32(n)) ?? .center)
            e?.setIntegerValueField(.mouseEventButtonNumber, value: n)
            e?.post(tap: .cghidEventTap)
        case let .key(hidUsage, down, mods):
            modifiers = mods
            guard let kvk = hidToMacKey(hid: hidUsage),
                  let e = CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(kvk), keyDown: down) else { return }
            // arrows keep the marks macOS gives them, or Control-arrow doesn't switch Spaces
            e.flags = CGEventFlags(rawValue: cgFlags(mods)).union(e.flags.intersection([.maskSecondaryFn, .maskNumericPad]))
            e.post(tap: .cghidEventTap)
        case let .scroll(dx, dy, _):
            let px = scrolled.take(dx: dx, dy: dy)
            guard px.x != 0 || px.y != 0 else { return }
            CGEvent(scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 2, wheel1: px.y,
                    wheel2: px.x, wheel3: 0)?.post(tap: .cghidEventTap)
        case .leave:
            onEnter(false)
        }
    }
}

extension AppModel {
    /// P9, S7: computers allowed to use this Mac's mouse and keyboard (none by default).
    var remoteInputPeers: [String] {
        get { UserDefaults.standard.stringArray(forKey: "remoteInput") ?? [] }
        set { UserDefaults.standard.set(newValue, forKey: "remoteInput") }
    }

    func allowsRemoteInput(_ peer: String) -> Bool { remoteInputPeers.contains(peer) }

    func setRemoteInput(_ allowed: Bool, peer: String) {
        var p = remoteInputPeers.filter { $0 != peer }
        if allowed { p.append(peer) }
        remoteInputPeers = p
        if !allowed { stopRemoteInput() }
    }

    /// An FSP2 stream from a computer: play its mouse and keyboard here if allowed.
    func serveRemoteInput(_ stream: ScreenStream, from peer: String) {
        let allowed = allowsRemoteInput(peer) && AXIsProcessTrusted()
        let name = self.peer(peer)?.name ?? "Another computer"
        let injector = MacInjector { [weak self] inside in
            Task { @MainActor in self?.remoteInputShown(inside ? name : nil) }
        }
        let task = Task.detached {
            do { try await stream.serveControl(injector: injector, allowed: allowed) } catch {
                logger.notice("remote input from \(name, privacy: .public) ended: \(error, privacy: .public)")
            }
        }
        remoteInputTasks.append(task)
    }

    /// Ends every session in which another computer uses this Mac (Control-Option-Escape).
    func stopRemoteInput() {
        for t in remoteInputTasks { t.cancel() }
        remoteInputTasks = []
        remoteInputShown(nil)
    }

    /// The indicator: a notification while another computer is using this Mac, and the hotkey.
    func remoteInputShown(_ who: String?) {
        if let who {
            notify("\(who) is using this Mac's mouse and keyboard", "Press Control-Option-Escape to stop it.", id: "remote-input")
            if remoteInputMonitor == nil {
                remoteInputMonitor = NSEvent.addGlobalMonitorForEvents(matching: .keyDown) { [weak self] e in
                    guard isTakeBackKey(e.keyCode, flags: UInt64(e.modifierFlags.rawValue)) else { return }
                    MainActor.assumeIsolated { self?.stopRemoteInput() }
                }
            }
        } else {
            if let m = remoteInputMonitor { NSEvent.removeMonitor(m) }
            remoteInputMonitor = nil
            if canNotify { UNUserNotificationCenter.current().removeDeliveredNotifications(withIdentifiers: ["remote-input"]) }
        }
    }
}
