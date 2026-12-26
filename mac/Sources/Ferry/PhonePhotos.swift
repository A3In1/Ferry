import AppKit
import FerryCore

/// Photos and scans from an Android phone: a photo or a document scan taken on the phone that lands
/// on this Mac's clipboard, ready to paste into a document, like Continuity Camera with an iPhone.
/// The phone allows each Mac under Photos and scans first. Photos already on it are in Browse Files.
extension AppModel {
    /// Menu: Take Photo / Scan Document. The result goes on the clipboard when it arrives.
    func askCapture(_ peer: FfiPeer, scan: Bool) {
        let f = DateFormatter()
        f.dateFormat = "HH.mm.ss"
        let name = captureName(scan: scan, phone: peer.name, time: f.string(from: Date()))
        let id = UUID().uuidString
        pendingCaptures.append(PendingCapture(peer: peer.id, name: name, id: id, at: Date()))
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

    /// A received file: if it is the photo or scan asked of the phone it came from, put it on the clipboard.
    func captureSaved(_ url: URL, from peer: String?) {
        pendingCaptures.removeAll { Date().timeIntervalSince($0.at) > 1800 } // CAPTURE_WAIT_S in the core
        guard let i = pendingCaptures.firstIndex(where: { $0.peer == peer && isCapture(saved: url.lastPathComponent, expected: $0.name) }) else { return }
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
    let peer: String
    let name: String
    let id: String
    let at: Date
}
