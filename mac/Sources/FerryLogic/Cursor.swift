import CoreGraphics

/// The Mac screen edge the phone sits beyond for cursor crossing.
public enum ScreenEdge: String, CaseIterable, Sendable { case left, right }

/// True when the pointer is pinned at `edge` of its screen and still pushing into it.
/// x is in global CG coordinates; the cursor stops at maxX - 1 on the right.
public func pushesEdge(_ edge: ScreenEdge, x: Double, dx: Double, screenMinX: Double, screenMaxX: Double) -> Bool {
    switch edge {
    case .right: dx > 0 && x >= screenMaxX - 1
    case .left: dx < 0 && x <= screenMinX
    }
}

/// A small dead zone before crossing: the pointer has to keep pushing into the edge for `distance`
/// points (without a pause longer than `window`), so throwing it at a scroll bar doesn't cross.
public struct EdgePush: Sendable {
    public let distance: Double, window: Double
    private var pushed = 0.0, last = -Double.infinity

    public init(distance: Double = 8, window: Double = 0.4) {
        self.distance = distance
        self.window = window
    }

    /// One push of `d` points at time `t` (seconds); true = cross now.
    public mutating func push(_ d: Double, at t: Double) -> Bool {
        if t - last > window { pushed = 0 }
        last = t
        pushed += abs(d)
        guard pushed >= distance else { return false }
        pushed = 0
        return true
    }

    public mutating func reset() { pushed = 0 }
}

/// Rate limit for cursor updates: at most one per `interval`; moves in between are merged
/// (the cursor keeps sub-pixel positions, so nothing is lost).
public struct Pacer: Sendable {
    public let interval: Double
    private var last = -Double.infinity

    public init(interval: Double) { self.interval = interval }

    /// Seconds until the next send may go (0 = now).
    public func wait(now: Double) -> Double { max(0, last + interval - now) }

    public mutating func sent(at now: Double) { last = now }
}

/// The phone pointer while crossed, in phone px (INFO width/height). Mac deltas (already shaped by
/// the Mac's pointer acceleration) are scaled so the phone's long side spans the Mac screen's height,
/// and y maps proportionally both ways, so going over and straight back returns to the same height.
public struct VirtualCursor: Equatable, Sendable {
    public let width, height, scale: Double
    public let edge: ScreenEdge
    public private(set) var x, y: Double
    /// Mac points past the phone's Mac-side edge before it goes back (a small dead zone like `EdgePush`'s).
    public static let exitPush = 4.0

    /// `entryY`: 0...1 down the Mac screen where the pointer left it.
    public init(width: Int, height: Int, edge: ScreenEdge, macScreenHeight: Double, entryY: Double) {
        self.width = Double(width)
        self.height = Double(height)
        self.edge = edge
        scale = Double(max(width, height)) / max(macScreenHeight, 1)
        x = edge == .right ? 0 : self.width
        y = min(max(entryY, 0), 1) * self.height
    }

    /// Applies a Mac mouse delta (points). False = it went back past the phone's Mac-side edge.
    /// Pushing back is kept (up to the dead zone) while the cursor sits at that edge.
    public mutating func move(dx: Double, dy: Double) -> Bool {
        let slack = Self.exitPush * scale
        x = min(max(x + dx * scale, -slack), width + slack)
        y = min(max(y + dy * scale, 0), height)
        if edge == .right ? x <= -slack : x >= width + slack { return false }
        // Past the far edge snaps back at once; past the Mac-side edge waits for the dead zone.
        x = edge == .right ? min(x, width) : max(x, 0)
        return true
    }

    public var normalized: (x: Float, y: Float) { (Float(min(max(x, 0), width) / width), Float(y / height)) }
}

// MARK: P9 cursor and keyboard to another computer (FSP2)

/// The peer is a computer (cursor and keyboard go over with FSP2; phones use Share Cursor).
public func isComputer(_ platform: String) -> Bool { ["macos", "windows", "linux"].contains(platform) }

/// HID modifier bits (as on the wire) from CGEventFlags raw bits. Left and right aren't told
/// apart by the flags, so both map to the left key.
public func hidModifiers(_ flags: UInt64) -> UInt8 {
    var m: UInt8 = 0
    if flags & 0x40000 != 0 { m |= 0x01 } // control
    if flags & 0x20000 != 0 { m |= 0x02 } // shift
    if flags & 0x80000 != 0 { m |= 0x04 } // option
    if flags & 0x100000 != 0 { m |= 0x08 } // command
    return m
}

/// CGEventFlags raw bits for HID modifier bits (either side).
public func cgFlags(_ hid: UInt8) -> UInt64 {
    var f: UInt64 = 0
    if hid & 0x11 != 0 { f |= 0x40000 }
    if hid & 0x22 != 0 { f |= 0x20000 }
    if hid & 0x44 != 0 { f |= 0x80000 }
    if hid & 0x88 != 0 { f |= 0x100000 }
    return f
}

/// A CGMouseButton number (0 left, 1 right, 2 middle, 3 back, 4 forward) as the wire button.
public func wireButton(_ cg: Int64) -> UInt8? {
    switch cg {
    case 0: 1
    case 1: 2
    case 2: 3
    case 3: 4
    case 4: 5
    default: nil
    }
}

/// Scroll lines from the wire as whole pixels, 10 to a line, keeping the fraction for the next
/// one: rounding each to lines loses a slow scroll and makes the rest jump.
public struct ScrollPixels {
    private var restX = 0.0, restY = 0.0

    public init() {}

    public mutating func take(dx: Float, dy: Float) -> (x: Int32, y: Int32) {
        restX += Double(dx) * 10
        restY += Double(dy) * 10
        // clamped: Int32 of a huge or broken number would crash
        guard restX.isFinite, restY.isFinite else { restX = 0; restY = 0; return (0, 0) }
        let x = max(-10_000, min(10_000, restX.rounded(.towardZero)))
        let y = max(-10_000, min(10_000, restY.rounded(.towardZero)))
        restX = abs(restX) > 10_000 ? 0 : restX - x
        restY = abs(restY) > 10_000 ? 0 : restY - y
        return (Int32(x), Int32(y))
    }
}

/// The wire button as a CGMouseButton number.
public func cgButton(_ wire: UInt8) -> Int64? {
    (1...5).contains(wire) ? Int64(wire) - 1 : nil
}

/// Is this kVK a modifier key, and which CGEventFlags bit does it hold down?
public func modifierFlag(forKey kvk: UInt16) -> UInt64? {
    switch kvk {
    case 0x3B, 0x3E: 0x40000 // control
    case 0x38, 0x3C: 0x20000 // shift
    case 0x3A, 0x3D: 0x80000 // option
    case 0x37, 0x36: 0x100000 // command
    case 0x39: 0x10000 // caps lock
    default: nil
    }
}

/// Control-Option-Escape: take the pointer back, or stop another computer's.
public func isTakeBackKey(_ kvk: UInt16, flags: UInt64) -> Bool {
    kvk == 0x35 && flags & 0x40000 != 0 && flags & 0x80000 != 0
}
