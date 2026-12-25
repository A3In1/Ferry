import Foundation

/// The Mac's side of the direct Wi-Fi link (P5.3), without CoreWLAN: the question before
/// leaving Wi-Fi, and the marker file that brings the previous Wi-Fi back after a crash.
public enum DirectJoin {
    /// Every network the core names for a direct link starts with this.
    public static let ssidPrefix = "DIRECT-Fy-"

    /// UserDefaults key for "Always for this device".
    public static func alwaysKey(peer: String) -> String { "direct.always.\(peer)" }

    /// The question before the Mac leaves its Wi-Fi. `purpose`: "files", "screen" or "camera".
    public static func prompt(current: String?, peer: String, bytes: UInt64, purpose: String) -> (title: String, info: String) {
        let wifi = current.map { "“\($0)”" } ?? "its Wi-Fi"
        let what: String
        switch purpose {
        case "screen": what = "for a faster screen link with \(peer)"
        case "camera": what = "to use \(peer) as a camera"
        default:
            let size = ByteCountFormatter.string(fromByteCount: Int64(clamping: bytes), countStyle: .file)
            what = bytes > 0 ? "to transfer \(size) with \(peer)" : "for a faster link with \(peer)"
        }
        let back = current.map { "It goes back to “\($0)” when the transfer ends." } ?? "It reconnects when the transfer ends."
        return ("Your Mac will leave \(wifi) \(what)",
                "\(back) While it's on \(peer)'s network, your Mac has no internet.")
    }

    /// Written before joining, removed after the previous Wi-Fi is back.
    public struct Marker: Codable, Equatable, Sendable {
        public var previous: String?
        public var joined: String
        public init(previous: String?, joined: String) {
            self.previous = previous
            self.joined = joined
        }
    }

    public static func encode(_ m: Marker) -> Data { (try? JSONEncoder().encode(m)) ?? Data() }

    public static func decode(_ d: Data) -> Marker? { try? JSONDecoder().decode(Marker.self, from: d) }

    /// At launch: a marker left behind means Ferry stopped while joined. Restore unless the Mac
    /// has since moved to some other network on its own.
    public static func needsRestore(_ m: Marker?, current: String?) -> Bool {
        guard let m else { return false }
        guard let current else { return true }
        return current.hasPrefix(ssidPrefix) || current == m.joined
    }
}
