import FerryCore
import FerryLogic
import Foundation
import Observation
import Security
import UniformTypeIdentifiers
import UIKit
import os

let logger = Logger(subsystem: "dev.ferry.ios", category: "app")

/// A line in Recent.
struct Line: Identifiable, Equatable {
    let id: String
    var text: String
    var progress: Double?
}

/// A question shown as an alert: pairing codes, or leaving Wi-Fi for a direct link.
struct Question: Identifiable {
    let id = UUID()
    let title: String
    let message: String
    let yes: String
    let answer: (Bool) -> Void
}

/// The iPhone and iPad app's state (P7). The node runs only while Ferry is open or a long send
/// holds a continued-processing task; files for unreachable devices wait in the queue.
@MainActor @Observable
final class AppModel {
    private(set) var node: FerryNode?
    private(set) var status = "Starting…"
    private(set) var peers: [FfiPeer] = []
    private(set) var lines: [Line] = []
    var question: Question?
    /// "Paste to <device>?" when the clipboard changed since the last offer (P7.6).
    var pasteOffer = false
    private var paste = PastePrompt()
    private var bluetooth: Bluetooth?
    private var startTask: Task<Void, Never>?
    private var totals: [String: UInt64] = [:]
    /// P11: this device as a camera on paired computers (off by default; only while on screen).
    var cameraOn = UserDefaults.standard.bool(forKey: "cameraOn") {
        didSet {
            UserDefaults.standard.set(cameraOn, forKey: "cameraOn")
            applyCamera()
        }
    }
    private let camera = PhoneCamera()
    /// P12: the last new-phone report from the old phone.
    var migrateReport: FfiEvent?

    /// P12: new-phone mode on this phone for `peer` (nil ends it).
    func migrateFrom(_ peer: FfiPeer?) {
        guard let node else { return }
        do {
            try node.setMigrateFrom(from: peer?.id, importer: peer.map { Migrate.Importer(from: $0.name) })
        } catch {
            put("migrate", "Couldn't start new-phone mode: \(error)")
        }
    }
    private var onScreen = true

    init() {
        startTask = Task { await start() }
    }

    private func start() async {
        let fm = FileManager.default
        let data = fm.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0].appending(path: "Ferry")
        // Documents is visible in the Files app (UIFileSharingEnabled): On My iPhone > Ferry
        let downloads = fm.urls(for: .documentDirectory, in: .userDomainMask)[0]
        do {
            try fm.createDirectory(at: data, withIntermediateDirectories: true)
            let node = try await FerryNode.start(
                dataDir: data.path,
                deviceName: UIDevice.current.name,
                downloadDir: downloads.path,
                delegate: Bridge(model: self),
                keyStore: AppKeys()
            )
            let pad = UIDevice.current.userInterfaceIdiom == .pad
            node.setPlatform(platform: pad ? "ipados" : "ios", osVersion: UIDevice.current.systemVersion)
            // joins a computer's or Android phone's network for big transfers (P7.5)
            node.setDirectLink(link: PhoneDirectLink(model: self))
            node.setLink(link: FfiLinkInfo(radios: [], bssid: nil, channelsMhz: [], canHost: false, canJoin: true))
            self.node = node
            status = ""
            bluetooth = Bluetooth(node: node)
            refresh()
            await sendQueued()
        } catch {
            logger.error("node failed to start: \(error, privacy: .public)")
            status = "Ferry couldn't start. Close it and open it again."
        }
    }

    func ready() async { await startTask?.value }

    func refresh() {
        guard let node else { return }
        peers = node.peers()
        applyCamera()
        // the share extension offers these
        let summary = peers.map { PeerSummary(id: $0.id, name: $0.name) }
        try? JSONEncoder().encode(summary).write(to: Shared.peersFile, options: .atomic)
    }

    func connected(_ peer: FfiPeer) -> Bool { node?.peerSession(peerId: peer.id) != nil }

    // MARK: foreground and background

    /// The camera is offered only while Ferry is on screen and Camera is on.
    func applyCamera() {
        guard let node else { return }
        let on = cameraOn && onScreen
        node.setCameraSource(source: on ? camera : nil)
        node.setCameraPeers(peerIds: on ? peers.map(\.id) : [])
    }

    func foreground() {
        onScreen = true
        applyCamera()
        bluetooth?.setScanning(true)
        let pb = UIPasteboard.general
        if paste.shouldOffer(changeCount: pb.changeCount, hasContent: pb.hasStrings || pb.hasURLs), !peers.isEmpty {
            pasteOffer = true
        }
        Task {
            await ready()
            if let node { await node.networkChanged(link: nil) }
            refresh()
            await sendQueued()
        }
    }

    func background() {
        // iOS suspends the app: only Bluetooth state restoration and long sends keep going
        bluetooth?.setScanning(false)
        // the camera can't run off screen: a running session ends (the computer keeps the last frame)
        onScreen = false
        applyCamera()
    }

    // MARK: pairing

    func pair(ticket: String) {
        guard let node else { return }
        Task {
            do {
                let p = try await node.pairWithTicket(ticket: ticket)
                put("pair", "Paired with \(p.name)")
                refresh()
            } catch {
                put("pair", "Couldn't pair: \(error)")
            }
        }
    }

    func pair(device: FfiPairingDevice, code: String) async -> String? {
        guard let node else { return "Ferry is still starting." }
        do {
            let p = try await node.pairWithCode(peerId: device.id, addrs: device.addrs, code: code)
            put("pair", "Paired with \(p.name)")
            refresh()
            return nil
        } catch FerryError.WrongCode {
            return "That code didn't match. Check the code on the other device."
        } catch FerryError.CodeBurnt {
            return "Too many wrong codes. Show a new code on the other device."
        } catch {
            return "Couldn't pair: \(error)"
        }
    }

    func confirmPairing(peerName: String, code: String) async -> Bool {
        await withCheckedContinuation { c in
            question = Question(title: "Pair with \(peerName)?",
                                message: "Check that \(peerName) shows the code \(code).",
                                yes: "Codes Match") { c.resume(returning: $0) }
        }
    }

    /// S5: a `ferry://pair` link from another app or a web page only opens a question, as on
    /// Android. Dialing at once would hand this phone's name, address and presence key to
    /// whoever made the link, before the person ever saw a code.
    func open(_ url: URL) {
        guard url.scheme == "ferry", url.host == "pair" else { return }
        let ticket = url.absoluteString
        let raw = URLComponents(url: url, resolvingAgainstBaseURL: false)?
            .queryItems?.first { $0.name == "n" }?.value ?? ""
        let name = Self.shownName(raw) ?? "another device"
        question = Question(title: "Pair with \(name)?",
                            message: "A link asked Ferry to pair with \(name). Only continue if you just showed a pairing code on your own device.",
                            yes: "Pair") { [weak self] ok in
            if ok { self?.pair(ticket: ticket) }
        }
    }

    /// A device name from a link, safe to show: no control or invisible characters (bidi
    /// overrides could disguise it), at most 64 characters; nil if nothing is left.
    nonisolated static func shownName(_ raw: String) -> String? {
        var kept = String.UnicodeScalarView()
        for sc in raw.unicodeScalars {
            if sc.properties.isDefaultIgnorableCodePoint || sc.properties.generalCategory == .control { continue }
            kept.append(sc)
            if kept.count == 64 { break }
        }
        let name = String(kept).trimmingCharacters(in: .whitespaces)
        return name.isEmpty ? nil : name
    }

    // MARK: sending

    /// Files picked in the app; long sends keep running in the background (P7.2).
    func send(_ urls: [URL], to peer: FfiPeer) {
        guard let node else { return }
        let tid = UUID().uuidString.replacingOccurrences(of: "-", with: "").lowercased()
        put(tid, "Sending to \(peer.name)…", progress: 0)
        let long = LongSend.start(id: tid, title: "Sending to \(peer.name)")
        Task {
            defer { long?.finish() }
            do {
                let r = try await node.sendFiles(peerId: peer.id, paths: urls.map(\.path), transferId: tid)
                put(tid, "Sent \(r.filesSent) file\(r.filesSent == 1 ? "" : "s") to \(peer.name)")
            } catch {
                let iphone = peer.platform == "ios" || peer.platform == "ipados"
                put(tid, iphone ? "Open Ferry on \(peer.name), then try again" : "Couldn't send to \(peer.name)")
                // keep it for later, like the share sheet does
                enqueue(urls, for: peer)
            }
            for u in urls where u.path.hasPrefix(FileManager.default.temporaryDirectory.path) {
                try? FileManager.default.removeItem(at: u)
            }
        }
    }

    private func enqueue(_ urls: [URL], for peer: FfiPeer) {
        let dir = Shared.outbox.appending(path: UUID().uuidString)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        var copies: [String] = []
        for u in urls {
            let dst = dir.appending(path: u.lastPathComponent)
            if (try? FileManager.default.copyItem(at: u, to: dst)) != nil { copies.append(dst.path) }
        }
        guard !copies.isEmpty else { return }
        var q = PhoneQueue.load(Shared.queueFile)
        q.add(QueuedSend(peerId: peer.id, peerName: peer.name, files: copies))
        try? q.save(Shared.queueFile)
    }

    /// Sends what the share extension (or a failed send) left, to devices reachable now.
    func sendQueued() async {
        guard let node else { return }
        var q = PhoneQueue.load(Shared.queueFile)
        for old in q.expire() { removeFiles(old) }
        for peer in peers {
            for item in q.pending(for: peer.id) {
                do {
                    if let link = item.link {
                        try await node.sendEvent(peerId: peer.id, event: .link(url: link))
                    } else {
                        _ = try await node.sendFiles(peerId: peer.id, paths: item.files, transferId: nil)
                    }
                    q.remove(item.id)
                    removeFiles(item)
                    put(item.id.uuidString, item.link == nil ? "Sent waiting files to \(peer.name)" : "Opened the link on \(peer.name)")
                } catch {
                    break // not reachable now; try again next time
                }
            }
        }
        try? q.save(Shared.queueFile)
    }

    private func removeFiles(_ item: QueuedSend) {
        if let first = item.files.first {
            try? FileManager.default.removeItem(at: URL(fileURLWithPath: first).deletingLastPathComponent())
        }
    }

    /// P7.6: the clipboard to a device: a link opens there, text lands on its clipboard.
    func sendClipboard(to peer: FfiPeer) {
        guard let node else { return }
        let pb = UIPasteboard.general
        let event: FfiEvent
        if let url = pb.url, url.scheme == "https" || url.scheme == "http" {
            event = .link(url: url.absoluteString)
        } else if let text = pb.string, !text.isEmpty {
            var id = Data(count: 16)
            id.withUnsafeMutableBytes { _ = SecRandomCopyBytes(kSecRandomDefault, 16, $0.baseAddress!) }
            event = .clipboardItem(id: id, reps: [FfiClipRep(mime: "text/plain;charset=utf-8", data: Data(text.utf8))],
                                   sensitive: false, expireS: 0)
        } else {
            return put("clip", "The clipboard is empty")
        }
        Task {
            do {
                try await node.sendEvent(peerId: peer.id, event: event)
                put("clip", "Sent the clipboard to \(peer.name)")
            } catch {
                put("clip", "Couldn't reach \(peer.name)")
            }
        }
    }

    func forget(_ peer: FfiPeer) {
        try? node?.forgetPeer(peerId: peer.id)
        refresh()
    }

    // MARK: events

    func handle(_ e: FfiFileEvent) {
        switch e {
        case let .offered(tid, names, total, _):
            totals[tid] = total
            put(tid, "Receiving \(names.first ?? "files")\(names.count > 1 ? " and \(names.count - 1) more" : "")", progress: 0)
        case let .sending(tid, _, total):
            totals[tid] = total
        case let .progress(tid, _, done, _):
            if let t = totals[tid], t > 0 {
                let p = Double(done) / Double(t)
                update(tid) { $0.progress = p }
                LongSend.progress(id: tid, fraction: p)
            }
        case let .saved(tid, _, path):
            update(tid) {
                $0.text = "Saved \(URL(fileURLWithPath: path).lastPathComponent) in Files › Ferry"
                $0.progress = nil
            }
        case let .failed(tid, _, error):
            update(tid) {
                $0.text = "Failed: \(error)"
                $0.progress = nil
            }
        case let .cancelled(tid, byPeer):
            update(tid) {
                $0.text = byPeer ? "Cancelled on the other device" : "Cancelled"
                $0.progress = nil
            }
        }
    }

    func handle(_ e: FfiEvent, from peer: String) {
        switch e {
        case .migrateReport:
            // P12: the old phone's report, shown on the new-phone screen
            migrateReport = e
        case let .clipboard(text):
            // Universal Clipboard covers Apple devices; this is text from Android or a PC
            UIPasteboard.general.string = text
            put("clip-in", "Copied text from \(name(of: peer))")
        case let .clipboardItem(_, reps, sensitive, expireS):
            var item: [String: Any] = [:]
            if let t = reps.first(where: { $0.mime.hasPrefix("text/plain") }), let s = String(data: t.data, encoding: .utf8) {
                item[UTType.utf8PlainText.identifier] = s
            }
            if let png = reps.first(where: { $0.mime == "image/png" }) { item[UTType.png.identifier] = png.data }
            guard !item.isEmpty else { return }
            // a sensitive item stays on this device (no Universal Clipboard) and expires
            var options: [UIPasteboard.OptionsKey: Any] = [:]
            if sensitive { options[.localOnly] = true }
            if expireS > 0 { options[.expirationDate] = Date().addingTimeInterval(TimeInterval(expireS)) }
            UIPasteboard.general.setItems([item], options: options)
            put("clip-in", sensitive ? "Copied a password from \(name(of: peer)) for \(expireS) seconds"
                                     : "Copied from \(name(of: peer))")
        case let .link(url):
            // asked first: a paired device mustn't open pages here unasked
            if let u = URL(string: url), u.scheme == "https" || u.scheme == "http", u.host?.isEmpty == false {
                question = Question(title: "Open a link from \(name(of: peer))?", message: u.absoluteString, yes: "Open") { yes in
                    if yes { UIApplication.shared.open(u) }
                }
            }
        default:
            break
        }
    }

    private func name(of id: String) -> String { peers.first { $0.id == id }?.name ?? "your device" }

    func put(_ id: String, _ text: String, progress: Double? = nil) {
        if let i = lines.firstIndex(where: { $0.id == id }) {
            lines[i].text = text
            lines[i].progress = progress
        } else {
            lines.insert(Line(id: id, text: text, progress: progress), at: 0)
            lines = Array(lines.prefix(8))
        }
    }

    private func update(_ id: String, _ f: (inout Line) -> Void) {
        if let i = lines.firstIndex(where: { $0.id == id }) { f(&lines[i]) }
    }

    /// Asks before joining another device's Wi-Fi (P7.5).
    func ask(title: String, message: String, yes: String) async -> Bool {
        await withCheckedContinuation { c in
            question = Question(title: title, message: message, yes: yes) { c.resume(returning: $0) }
        }
    }
}

/// Callbacks from Rust worker threads, hopping to the main actor.
final class Bridge: FerryDelegate {
    let model: AppModel

    init(model: AppModel) { self.model = model }

    func onFileEvent(event: FfiFileEvent) { Task { @MainActor in model.handle(event) } }
    func onEvent(peerId: String, event: FfiEvent) { Task { @MainActor in model.handle(event, from: peerId) } }
    func onScreenStream(peerId: String, stream: ScreenStream) { Task { await stream.finish() } }
    func onNotice(notice: FfiNotice) {}
    func confirmPairing(peerName: String, code: String) async -> Bool {
        let ok = await model.confirmPairing(peerName: peerName, code: code)
        if ok { await model.refresh() }
        return ok
    }
}

/// The core's key store over the Keychain (this device only, never synced).
final class AppKeys: FfiKeyStore {
    private let store = KeychainStore()
    func get(name: String) throws -> Data? {
        do { return try store.get(name) } catch { throw FerryError.Failed(reason: "\(error)") }
    }
    func put(name: String, value: Data) throws {
        do { try store.put(name, value) } catch { throw FerryError.Failed(reason: "\(error)") }
    }
    func delete(name: String) throws {
        do { try store.delete(name) } catch { throw FerryError.Failed(reason: "\(error)") }
    }
}
