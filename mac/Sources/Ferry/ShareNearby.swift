import AppKit
import CoreImage.CIFilterBuiltins
import FerryCore
import SwiftUI

/// P13.3: sharing with devices that aren't paired. For 10 minutes Ferry nearby lists this Mac,
/// and a browser on the same network can use the share page (link and QR code); every offer is
/// asked about here before anything is saved.
final class DropBridge: FfiDropHandler {
    let model: AppModel

    init(model: AppModel) { self.model = model }

    func ask(from: String, browser: Bool, names: [String], totalBytes: UInt64) async -> Bool {
        await model.askDrop(from: from, browser: browser, names: names, total: totalBytes)
    }

    func onSaved(from: String, path: String) {
        let url = URL(filePath: path)
        quarantine(url) // the core's download mark does nothing on macOS
        Task { @MainActor in
            model.notify("Received from \(from)", url.lastPathComponent) { $0.threadIdentifier = "drop" }
        }
    }

    func onFailed(from: String, error: String) {
        Task { @MainActor in model.notify("A file from \(from) didn't arrive", error) { $0.threadIdentifier = "drop" } }
    }

    func onClosed() {
        Task { @MainActor in
            model.dropWindow = nil
            model.onChange()
        }
    }
}

@MainActor @Observable final class DropState {
    var window: FfiDropWindow?
}

extension AppModel {
    func askDrop(from: String, browser: Bool, names: [String], total: UInt64) -> Bool {
        let what = names.count == 1 ? "“\(names[0])” (\(byteCount(total)))" : "\(names.count) files (\(byteCount(total)))"
        let how = browser ? "a web browser on your network" : "Ferry on a device nearby that isn't paired"
        // Not showAlert: there Return is Accept, and this alert can come up while someone types,
        // sent by a stranger. Return and Escape decline; Accept needs a click.
        let alert = NSAlert()
        alert.messageText = "\(from) wants to send you \(what)"
        alert.informativeText = "It comes from \(how). The name is what they typed, so only accept if you expect it. Files go to Downloads."
        alert.addButton(withTitle: "Accept").keyEquivalent = ""
        alert.addButton(withTitle: "Decline").keyEquivalent = "\r"
        NSApp.activate()
        return alert.runModal() == .alertFirstButtonReturn
    }

    /// Menu "Receive from Anyone…": opens (or extends) the 10-minute window and shows its link.
    func openDrop() {
        Task {
            await ready()
            guard let node else { return showNotRunning() }
            do {
                dropWindow = try await node.openDrop()
                onChange()
                showDropWindow()
            } catch {
                showAlert("Couldn't start receiving from anyone", "\(error)")
            }
        }
    }

    func closeDrop() {
        node?.closeDrop()
        dropWindow = nil
        dropPanel?.close()
        onChange()
    }

    func shareByLink() {
        guard let urls = chooseFiles("Choose files anyone with the link can download for 10 minutes", button: "Share") else { return }
        Task {
            guard let node else { return showNotRunning() }
            do {
                dropWindow = try await node.shareFiles(paths: urls.map(\.path))
                onChange()
                showDropWindow()
            } catch {
                showAlert("Couldn't share those files", "\(error)")
            }
        }
    }

    /// Menu "Send to Someone Nearby": devices receiving from anyone now.
    func dropTargets() -> [FfiPairingDevice] { node?.dropTargets() ?? [] }

    func sendDrop(to d: FfiPairingDevice) {
        guard let urls = chooseFiles("Choose files to send to \(d.name)", button: "Send") else { return }
        Task {
            guard let node else { return showNotRunning() }
            notify("Waiting for \(d.name) to accept…", "They're asked before anything is saved.") { $0.threadIdentifier = "drop" }
            do {
                let saved = try await node.sendDrop(peerId: d.id, addrs: d.addrs, paths: urls.map(\.path))
                notify("\(d.name) accepted", saved.count == 1 ? saved[0] : "\(saved.count) files") { $0.threadIdentifier = "drop" }
            } catch {
                showAlert("\(d.name) didn't get the files", "\(error)")
            }
        }
    }

    func showDropWindow() {
        if let p = dropPanel { p.makeKeyAndOrderFront(nil); NSApp.activate(); return }
        let w = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 420, height: 520), styleMask: [.titled, .closable],
                         backing: .buffered, defer: false)
        w.title = "Receive from Anyone"
        w.isReleasedWhenClosed = false
        w.contentView = NSHostingView(rootView: DropView(model: self))
        w.center()
        dropPanel = w
        w.makeKeyAndOrderFront(nil)
        NSApp.activate()
    }
}

/// A QR code for a link (Core Image), crisp at any size.
func qrImage(_ text: String) -> NSImage? {
    let f = CIFilter.qrCodeGenerator()
    f.message = Data(text.utf8)
    f.correctionLevel = "M"
    guard let ci = f.outputImage?.transformed(by: CGAffineTransform(scaleX: 8, y: 8)) else { return nil }
    let rep = NSCIImageRep(ciImage: ci)
    let img = NSImage(size: rep.size)
    img.addRepresentation(rep)
    return img
}

struct DropView: View {
    let model: AppModel

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            if let w = model.dropWindow {
                let until = Date(timeIntervalSince1970: Double(w.untilUnixMs) / 1000)
                Text("Receiving from anyone until \(until.formatted(date: .omitted, time: .shortened)).").font(.headline)
                Text("Ferry on a nearby device lists this Mac. A phone or computer without Ferry can scan this code, "
                    + "or open the link in a browser on the same network. You're asked before anything is saved.")
                    .fixedSize(horizontal: false, vertical: true)
                if let link = w.urls.first {
                    HStack {
                        Spacer()
                        if let img = qrImage(link) {
                            Image(nsImage: img).interpolation(.none).resizable().frame(width: 200, height: 200)
                        }
                        Spacer()
                    }
                    ForEach(w.urls, id: \.self) { u in
                        HStack {
                            Text(u).font(.system(.caption, design: .monospaced)).textSelection(.enabled).lineLimit(2)
                            Spacer()
                            Button("Copy") {
                                NSPasteboard.general.clearContents()
                                NSPasteboard.general.setString(u, forType: .string)
                            }
                        }
                    }
                } else {
                    Text("This Mac isn't on a network, so there's no link for a browser.").foregroundStyle(.secondary)
                }
                if !w.shared.isEmpty {
                    Text("Shared by link: " + w.shared.joined(separator: ", ")).foregroundStyle(.secondary)
                }
                Text("The page is plain HTTP on your network: someone who can watch its traffic could see what is sent.")
                    .font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                HStack {
                    Button("Share Files by Link…") { model.shareByLink() }
                    Spacer()
                    Button("Stop Receiving") { model.closeDrop() }
                }
            } else {
                Text("Not receiving from anyone.").font(.headline)
                Button("Receive for 10 Minutes") { model.openDrop() }
            }
        }
        .padding(20)
        .frame(width: 420)
    }
}
