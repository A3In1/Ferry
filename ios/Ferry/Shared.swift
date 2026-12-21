import Foundation

/// Paths shared by the app and the share extension (app group `group.dev.ferry.ios`).
enum Shared {
    static let group = "group.dev.ferry.ios"

    static var container: URL {
        FileManager.default.containerURL(forSecurityApplicationGroupIdentifier: group)
            ?? FileManager.default.temporaryDirectory
    }

    /// Copies of shared files waiting to be sent.
    static var outbox: URL { container.appending(path: "outbox") }
    static var queueFile: URL { container.appending(path: "queue.json") }
    /// Paired devices for the extension's picker.
    static var peersFile: URL { container.appending(path: "peers.json") }
}
