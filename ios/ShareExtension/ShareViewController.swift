import FerryLogic
import SwiftUI
import UIKit
import UniformTypeIdentifiers

/// P7.2 and P7.6: "Ferry" in the share sheet. The extension can't run the node, so it copies
/// what was shared into the app group's outbox and queues it for the device picked here; the
/// app sends it the next time it's open and the device is reachable. A single web link becomes
/// "Continue on": it opens on the other device.
final class ShareViewController: UIViewController {
    override func viewDidLoad() {
        super.viewDidLoad()
        let peers = (try? JSONDecoder().decode([PeerSummary].self, from: Data(contentsOf: Shared.peersFile))) ?? []
        let picker = PeerPicker(peers: peers,
                                pick: { [weak self] p in self?.queue(for: p) },
                                cancel: { [weak self] in self?.close() })
        let host = UIHostingController(rootView: picker)
        addChild(host)
        host.view.frame = view.bounds
        host.view.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        view.addSubview(host.view)
        host.didMove(toParent: self)
    }

    private func close() {
        extensionContext?.completeRequest(returningItems: nil)
    }

    private func queue(for peer: PeerSummary) {
        let providers = (extensionContext?.inputItems as? [NSExtensionItem] ?? []).flatMap { $0.attachments ?? [] }
        Task {
            let dir = Shared.outbox.appending(path: UUID().uuidString)
            try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
            var files: [String] = []
            var link: String?
            for p in providers {
                if p.hasItemConformingToTypeIdentifier(UTType.fileURL.identifier)
                    || p.hasItemConformingToTypeIdentifier(UTType.data.identifier),
                    let f = await Self.copyFile(p, into: dir) {
                    files.append(f.path)
                } else if p.hasItemConformingToTypeIdentifier(UTType.url.identifier),
                          let u = await Self.url(p), u.scheme == "https" || u.scheme == "http" {
                    link = u.absoluteString
                }
            }
            var q = PhoneQueue.load(Shared.queueFile)
            if !files.isEmpty {
                q.add(QueuedSend(peerId: peer.id, peerName: peer.name, files: files))
            } else if let link {
                q.add(QueuedSend(peerId: peer.id, peerName: peer.name, link: link))
            }
            try? q.save(Shared.queueFile)
            close()
        }
    }

    private static func copyFile(_ p: NSItemProvider, into dir: URL) async -> URL? {
        await withCheckedContinuation { c in
            _ = p.loadFileRepresentation(forTypeIdentifier: UTType.data.identifier) { url, _ in
                guard let url else { return c.resume(returning: nil) }
                let dst = dir.appending(path: url.lastPathComponent)
                // the provider deletes its file when this returns, so copy now
                c.resume(returning: (try? FileManager.default.copyItem(at: url, to: dst)) != nil ? dst : nil)
            }
        }
    }

    private static func url(_ p: NSItemProvider) async -> URL? {
        await withCheckedContinuation { c in
            _ = p.loadObject(ofClass: URL.self) { u, _ in c.resume(returning: u) }
        }
    }
}

private struct PeerPicker: View {
    let peers: [PeerSummary]
    let pick: (PeerSummary) -> Void
    let cancel: () -> Void

    var body: some View {
        NavigationStack {
            List {
                if peers.isEmpty {
                    Text("Open Ferry and pair a device first.").foregroundStyle(.secondary)
                }
                ForEach(peers) { p in
                    Button(p.name) { pick(p) }
                }
                Section {
                    Text("Ferry sends it the next time you open the app and the device is nearby.")
                        .font(.footnote).foregroundStyle(.secondary)
                }
            }
            .navigationTitle("Send with Ferry")
            .toolbar { Button("Cancel", action: cancel) }
        }
    }
}
