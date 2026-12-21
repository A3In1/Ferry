import Foundation

/// P7.2 (iPhone and iPad): sends that wait until the other device can be reached. The share
/// extension adds to it (it can't run the node in its small memory budget); the app sends what
/// waits whenever it is open and the device is reachable. Saved as JSON in the app group.
public struct QueuedSend: Codable, Equatable, Sendable, Identifiable {
    public var id: UUID
    public var peerId: String
    public var peerName: String
    /// Copies inside the app group's outbox folder (the extension's own files go away).
    public var files: [String]
    /// "Continue on" from the share sheet: a web link to open on the other device.
    public var link: String?
    public var created: Date

    public init(id: UUID = UUID(), peerId: String, peerName: String, files: [String] = [], link: String? = nil,
                created: Date = Date()) {
        self.id = id
        self.peerId = peerId
        self.peerName = peerName
        self.files = files
        self.link = link
        self.created = created
    }
}

public struct PhoneQueue: Codable, Equatable, Sendable {
    public private(set) var items: [QueuedSend] = []

    public init(items: [QueuedSend] = []) { self.items = items }

    /// Sends older than this are dropped (and their copies deleted by the app).
    public static let maxAge: TimeInterval = 7 * 24 * 3600

    public mutating func add(_ s: QueuedSend) { items.append(s) }

    public mutating func remove(_ id: UUID) { items.removeAll { $0.id == id } }

    /// What to try now for `peer`, oldest first.
    public func pending(for peer: String) -> [QueuedSend] {
        items.filter { $0.peerId == peer }.sorted { $0.created < $1.created }
    }

    /// Drops expired sends; returns them so their files can be deleted.
    public mutating func expire(now: Date = Date()) -> [QueuedSend] {
        let old = items.filter { now.timeIntervalSince($0.created) > Self.maxAge }
        items.removeAll { now.timeIntervalSince($0.created) > Self.maxAge }
        return old
    }

    public static func load(_ url: URL) -> PhoneQueue {
        guard let d = try? Data(contentsOf: url), let q = try? JSONDecoder().decode(PhoneQueue.self, from: d) else {
            return PhoneQueue()
        }
        return q
    }

    public func save(_ url: URL) throws {
        try JSONEncoder().encode(self).write(to: url, options: .atomic)
    }
}

/// The paired devices the share extension may offer, written by the app (the extension has no node).
public struct PeerSummary: Codable, Equatable, Sendable, Identifiable {
    public var id: String
    public var name: String
    public init(id: String, name: String) {
        self.id = id
        self.name = name
    }
}

/// P7.6: when the app comes forward, offer to paste the clipboard to a device only if it
/// changed since the last offer and holds something (iOS shows its own paste permission).
public struct PastePrompt: Sendable {
    private var lastOffered: Int?

    public init() {}

    /// `changeCount` is UIPasteboard's; `hasContent` from `hasStrings` or `hasURLs`.
    public mutating func shouldOffer(changeCount: Int, hasContent: Bool) -> Bool {
        guard hasContent, changeCount != lastOffered else { return false }
        lastOffered = changeCount
        return true
    }
}
