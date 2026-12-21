import AVFoundation
import FerryCore
import SwiftUI
import UniformTypeIdentifiers

struct ContentView: View {
    @Environment(AppModel.self) private var model
    @State private var pairing = false
    @State private var sendTo: FfiPeer?
    @State private var newPhone = false

    var body: some View {
        @Bindable var model = model
        NavigationStack {
            List {
                if !model.status.isEmpty {
                    Text(model.status).foregroundStyle(.secondary)
                }
                Section("Devices") {
                    if model.peers.isEmpty {
                        Text("No paired devices yet.").foregroundStyle(.secondary)
                    }
                    ForEach(model.peers, id: \.id) { p in
                        DeviceRow(peer: p, connected: model.connected(p)) { sendTo = p }
                            .swipeActions {
                                Button("Forget", role: .destructive) { model.forget(p) }
                            }
                    }
                }
                Section {
                    Toggle("Use as a camera on computers", isOn: $model.cameraOn)
                        .onChange(of: model.cameraOn) { _, on in
                            if on { AVCaptureDevice.requestAccess(for: .video) { _ in } }
                        }
                } footer: {
                    Text("Only while Ferry is open on screen. With a Mac, Continuity Camera works on its own, without Ferry.")
                }
                if model.peers.contains(where: { ["android", "ios", "ipados"].contains($0.platform) }) {
                    Button("Moving to a new phone…") { newPhone = true }
                }
                if !model.lines.isEmpty {
                    Section("Recent") {
                        ForEach(model.lines) { l in
                            VStack(alignment: .leading) {
                                Text(l.text)
                                if let p = l.progress { ProgressView(value: p) }
                            }
                        }
                    }
                }
            }
            .navigationTitle("Ferry")
            .toolbar {
                Button("Pair", systemImage: "plus") { pairing = true }
            }
            .refreshable { model.refresh() }
            .sheet(isPresented: $pairing) { PairView() }
            .sheet(isPresented: $newPhone) { NewPhoneView() }
            .fileImporter(isPresented: Binding(get: { sendTo != nil }, set: { if !$0 { sendTo = nil } }),
                          allowedContentTypes: [.item], allowsMultipleSelection: true) { result in
                guard let peer = sendTo, case let .success(urls) = result else { return }
                model.send(copies(of: urls), to: peer)
                sendTo = nil
            }
            .alert(item: $model.question) { q in
                Alert(title: Text(q.title), message: Text(q.message),
                      primaryButton: .default(Text(q.yes)) { q.answer(true) },
                      secondaryButton: .cancel { q.answer(false) })
            }
            .confirmationDialog("Send what you copied?", isPresented: $model.pasteOffer, titleVisibility: .visible) {
                ForEach(model.peers, id: \.id) { p in
                    Button("Send to \(p.name)") { model.sendClipboard(to: p) }
                }
            }
        }
    }

    /// The picker hands out security-scoped URLs; the core reads copies in our temp folder.
    private func copies(of urls: [URL]) -> [URL] {
        urls.compactMap { u in
            let ok = u.startAccessingSecurityScopedResource()
            defer { if ok { u.stopAccessingSecurityScopedResource() } }
            let dst = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString).appending(path: u.lastPathComponent)
            try? FileManager.default.createDirectory(at: dst.deletingLastPathComponent(), withIntermediateDirectories: true)
            return (try? FileManager.default.copyItem(at: u, to: dst)) != nil ? dst : nil
        }
    }
}

private struct DeviceRow: View {
    @Environment(AppModel.self) private var model
    let peer: FfiPeer
    let connected: Bool
    let sendFiles: () -> Void

    var body: some View {
        HStack {
            VStack(alignment: .leading) {
                Text(peer.name)
                Text(connected ? "Connected" : "Not connected").font(.caption).foregroundStyle(.secondary)
            }
            Spacer()
            Menu("Send", systemImage: "paperplane") {
                Button("Files…", systemImage: "doc", action: sendFiles)
                Button("Clipboard", systemImage: "doc.on.clipboard") { model.sendClipboard(to: peer) }
            }
            .labelStyle(.iconOnly)
        }
    }
}
