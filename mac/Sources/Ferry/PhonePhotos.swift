import AppKit
import FerryCore
import SwiftUI

/// Photos and scans from an Android phone: its recent photos in a window (copied here as an
/// ordinary transfer), and a photo or a document scan taken on the phone that lands on this
/// Mac's clipboard, ready to paste into a document, like Continuity Camera with an iPhone.
/// The phone allows each Mac under Photos and scans first.
@MainActor final class PhotosModel: ObservableObject {
    @Published var photos: [FfiPhoto] = []
    @Published var note = "Asking the phone…"
    @Published var picked: Set<String> = []
}

@MainActor final class PhotosWindow: PeerWindow {
    let state = PhotosModel()

    init(model: AppModel, peer: FfiPeer) {
        super.init(model: model, peer: peer, kind: "Recent Photos", size: NSSize(width: 520, height: 460),
                   minSize: NSSize(width: 340, height: 280))
        host(PhotosView(state: state) { [weak self] in self?.copyPicked() })
        present()
    }

    private func copyPicked() {
        let ids = Array(state.picked)
        guard !ids.isEmpty else { return }
        model.broadcast(.photoGet(ids: ids), to: [peerId], failure: "The photos weren't copied.")
        model.notify(ids.count == 1 ? "Copying the photo" : "Copying \(ids.count) photos", "They go to your Downloads folder.")
        state.picked = []
    }
}

struct PhotosView: View {
    @ObservedObject var state: PhotosModel
    let copy: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if !state.note.isEmpty {
                Text(state.note).foregroundStyle(.secondary)
            }
            ScrollView {
                LazyVGrid(columns: [GridItem(.adaptive(minimum: 96), spacing: 6)], spacing: 6) {
                    ForEach(state.photos, id: \.id) { p in
                        let on = state.picked.contains(p.id)
                        Button {
                            if on { state.picked.remove(p.id) } else { state.picked.insert(p.id) }
                        } label: {
                            ZStack(alignment: .topLeading) {
                                thumb(p).frame(width: 96, height: 96).clipped()
                                Image(systemName: on ? "checkmark.circle.fill" : "circle")
                                    .foregroundStyle(.white, on ? Color.accentColor : .black.opacity(0.4))
                                    .padding(4)
                            }
                            .clipShape(RoundedRectangle(cornerRadius: 6))
                        }
                        .buttonStyle(.plain)
                        .help(p.name)
                        .accessibilityLabel(p.name)
                        .accessibilityAddTraits(on ? .isSelected : [])
                    }
                }
            }
            HStack {
                Spacer()
                Button("Copy to This Mac", action: copy)
                    .disabled(state.picked.isEmpty)
                    .keyboardShortcut(.defaultAction)
            }
        }
        .padding()
    }

    @ViewBuilder private func thumb(_ p: FfiPhoto) -> some View {
        if let img = NSImage(data: p.preview) {
            Image(nsImage: img).resizable().scaledToFill()
        } else {
            Rectangle().fill(.quaternary)
        }
    }
}

extension AppModel {
    /// Menu: Recent Photos…
    func openPhotos(_ peer: FfiPeer) {
        showWindow(\.photoWindows, for: peer) { PhotosWindow(model: self, peer: peer) }
        photoWindows[peer.id]?.state.note = "Asking the phone…"
        broadcast(.photoListRequest(limit: 24), to: [peer.id], failure: "Ferry couldn't ask \(peer.name) for its photos.")
    }

    func photoList(_ photos: [FfiPhoto], note: String, from peer: String) {
        guard let w = photoWindows[peer] else { return }
        w.state.photos = photos
        w.state.picked = w.state.picked.intersection(photos.map(\.id))
        w.state.note = note.isEmpty ? (photos.isEmpty ? "No photos on the phone." : "") : note
    }

    /// Menu: Take Photo / Scan Document. The result goes on the clipboard when it arrives.
    func askCapture(_ peer: FfiPeer, scan: Bool) {
        let f = DateFormatter()
        f.dateFormat = "HH.mm.ss"
        let name = captureName(scan: scan, phone: peer.name, time: f.string(from: Date()))
        let id = UUID().uuidString
        pendingCaptures.append(PendingCapture(name: name, id: id, at: Date()))
        broadcast(.captureRequest(scan: scan, id: id, name: name), to: [peer.id],
                  failure: "Ferry couldn't ask \(peer.name) for a \(scan ? "scan" : "photo").")
        notify(scan ? "Scan the document on \(peer.name)" : "Take the photo on \(peer.name)",
               "It goes on this Mac's clipboard when it arrives, ready to paste.")
    }

    func captureResult(id: String, ok: Bool, detail: String) {
        guard !ok, let i = pendingCaptures.firstIndex(where: { $0.id == id }) else { return }
        pendingCaptures.remove(at: i)
        notify("No photo from the phone", detail.isEmpty ? "The phone didn't send it." : String(detail.prefix(200)))
    }

    /// A received file: if it is a photo or scan asked for here, put it on the clipboard.
    func captureSaved(_ url: URL) {
        pendingCaptures.removeAll { Date().timeIntervalSince($0.at) > 300 }
        guard let i = pendingCaptures.firstIndex(where: { isCapture(saved: url.lastPathComponent, expected: $0.name) }) else { return }
        pendingCaptures.remove(at: i)
        let pb = NSPasteboard.general
        pb.clearContents()
        // a photo pastes as a picture; a scan as its PDF file
        if url.pathExtension.lowercased() == "jpg", let img = NSImage(contentsOf: url) {
            pb.writeObjects([img])
        } else {
            pb.writeObjects([url as NSURL])
        }
        notify("\(url.lastPathComponent) is on the clipboard", "Paste it into your document. It's also in Downloads.")
    }
}

struct PendingCapture {
    let name: String
    let id: String
    let at: Date
}
