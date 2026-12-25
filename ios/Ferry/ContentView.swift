import AVFoundation
import FerryCore
import FerryLogic
import PhotosUI
import SwiftUI
import UniformTypeIdentifiers

struct ContentView: View {
    @Environment(AppModel.self) private var model
    @State private var tab = Tabs.home
    @State private var pairing = false
    @State private var sendTo: FfiPeer?

    enum Tabs { case home, camera, devices }

    var body: some View {
        @Bindable var model = model
        TabView(selection: $tab) {
            Tab("Home", systemImage: "house", value: Tabs.home) {
                HomeView(pair: { pairing = true }, sendFiles: { sendTo = $0 }, openCamera: { tab = .camera })
            }
            Tab("Camera", systemImage: "camera", value: Tabs.camera) { CameraView() }
            Tab("Devices", systemImage: "laptopcomputer.and.iphone", value: Tabs.devices) {
                DevicesView(pair: { pairing = true }, sendFiles: { sendTo = $0 })
            }
        }
        .tint(.ferryBlue)
        .sheet(isPresented: $pairing) { PairView() }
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

    /// The picker hands out security-scoped URLs; the core reads copies in our temp folder.
    private func copies(of urls: [URL]) -> [URL] {
        urls.compactMap { u in
            let ok = u.startAccessingSecurityScopedResource()
            defer { if ok { u.stopAccessingSecurityScopedResource() } }
            return try? temporaryCopy(of: u)
        }
    }
}

private func temporaryCopy(of u: URL) throws -> URL {
    let dst = FileManager.default.temporaryDirectory.appending(path: UUID().uuidString).appending(path: u.lastPathComponent)
    try FileManager.default.createDirectory(at: dst.deletingLastPathComponent(), withIntermediateDirectories: true)
    try FileManager.default.copyItem(at: u, to: dst)
    return dst
}

/// A photo or video picked in Photos, copied to our temp folder before the picker's file goes away.
private struct PickedMedia: Transferable {
    let url: URL
    static var transferRepresentation: some TransferRepresentation {
        FileRepresentation(importedContentType: .movie) { PickedMedia(url: try temporaryCopy(of: $0.file)) }
        FileRepresentation(importedContentType: .image) { PickedMedia(url: try temporaryCopy(of: $0.file)) }
    }
}

// MARK: Home

private struct HomeView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.horizontalSizeClass) private var width
    let pair: () -> Void
    let sendFiles: (FfiPeer) -> Void
    let openCamera: () -> Void
    @State private var chosen: String?
    @State private var choosingPhotos = false
    @State private var photos: [PhotosPickerItem] = []

    private var shown: FfiPeer? {
        model.peers.first { $0.id == chosen } ?? model.peers.first { model.connected($0) } ?? model.peers.first
    }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(spacing: 28) {
                    if !model.status.isEmpty { Text(model.status).foregroundStyle(.secondary) }
                    if let p = shown {
                        let layout = width == .regular ? AnyLayout(HStackLayout(alignment: .top, spacing: 32)) : AnyLayout(VStackLayout(spacing: 28))
                        layout {
                            device(p).frame(maxWidth: .infinity)
                            recent.frame(maxWidth: .infinity)
                        }
                    } else {
                        empty
                        if !model.lines.isEmpty { recent }
                    }
                }
                .padding(.horizontal, 20)
                .padding(.vertical, 12)
            }
            .background(Color(.systemGroupedBackground))
            .navigationTitle("Ferry")
            .toolbar { Button("Add a device", systemImage: "plus", action: pair) }
            .refreshable { model.refresh() }
        }
    }

    private func device(_ p: FfiPeer) -> some View {
        let connected = model.connected(p)
        return VStack(spacing: 20) {
            DeviceArt(platform: p.platform, width: width == .regular ? 340 : 250)
            VStack(spacing: 4) {
                if model.peers.count > 1 {
                    Menu {
                        ForEach(model.peers, id: \.id) { o in Button(o.name) { chosen = o.id } }
                    } label: {
                        HStack(spacing: 6) {
                            Text(p.name).font(.title2.bold())
                            Image(systemName: "chevron.up.chevron.down").font(.footnote.weight(.semibold)).foregroundStyle(.secondary)
                        }
                    }
                    .tint(.primary)
                    .accessibilityHint("Choose another device")
                } else {
                    Text(p.name).font(.title2.bold())
                }
                HStack(spacing: 6) {
                    Circle().fill(connected ? Color.green : Color(.systemGray)).frame(width: 8, height: 8).accessibilityHidden(true)
                    Text(connected ? "Connected" : "Not connected").font(.subheadline).foregroundStyle(.secondary)
                }
            }
            HStack(spacing: 8) {
                Tile(name: "Files", icon: "folder", main: true) { sendFiles(p) }
                Tile(name: "Clipboard", icon: "doc.on.clipboard") { model.sendClipboard(to: p) }
                Tile(name: "Photos", icon: "photo") { choosingPhotos = true }
                Tile(name: "Camera", icon: "camera", action: openCamera)
            }
        }
        .photosPicker(isPresented: $choosingPhotos, selection: $photos)
        .onChange(of: photos) { _, items in
            guard !items.isEmpty else { return }
            photos = []
            Task {
                var urls: [URL] = []
                for i in items { if let m = try? await i.loadTransferable(type: PickedMedia.self) { urls.append(m.url) } }
                if urls.count < items.count { model.put("photos", "Couldn't read \(items.count - urls.count) of the photos you picked") }
                if !urls.isEmpty { model.send(urls, to: p) }
            }
        }
    }

    private var recent: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("Recent").font(.title3.weight(.semibold)).accessibilityAddTraits(.isHeader)
            VStack(alignment: .leading, spacing: 0) {
                if model.lines.isEmpty {
                    Text("Files you send and receive show up here.").font(.subheadline).foregroundStyle(.secondary).padding(16)
                }
                ForEach(model.lines) { l in
                    if l != model.lines.first { Divider().padding(.leading, 68) }
                    LineRow(line: l)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Color(.secondarySystemGroupedBackground), in: .rect(cornerRadius: 20, style: .continuous))
        }
    }

    private var empty: some View {
        VStack(spacing: 10) {
            DeviceArt(platform: "macos", width: 230).padding(.bottom, 14)
            Text("Connect your computer").font(.title.bold())
            Text("Open Ferry on your other device and choose Add a device. Then scan the QR code it shows, or type its code.")
                .foregroundStyle(.secondary)
            Button(action: pair) { Text("Add a device").font(.headline).frame(maxWidth: .infinity, minHeight: 34) }
                .buttonStyle(.borderedProminent)
                .buttonBorderShape(.capsule)
                .padding(.top, 14)
        }
        .multilineTextAlignment(.center)
        .frame(maxWidth: 420)
        .padding(.top, 24)
    }
}

private struct Tile: View {
    let name: String
    let icon: String
    var main = false
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            VStack(spacing: 6) {
                Image(systemName: icon).font(.system(size: 20)).frame(height: 24)
                Text(name).font(.footnote.weight(.medium)).lineLimit(1).minimumScaleFactor(0.8)
            }
            .frame(maxWidth: .infinity, minHeight: 68)
            .foregroundStyle(main ? AnyShapeStyle(.white) : AnyShapeStyle(.link))
            .background(main ? Color.ferryBlue : Color(.secondarySystemGroupedBackground), in: .rect(cornerRadius: 16, style: .continuous))
        }
        .buttonStyle(.plain)
    }
}

private struct LineRow: View {
    let line: Line

    private var icon: String {
        if line.text.hasPrefix("Sen") { return "arrow.up" }
        if line.text.hasPrefix("Receiving") || line.text.hasPrefix("Saved") { return "arrow.down" }
        if line.text.hasPrefix("Copied") { return "doc.on.clipboard" }
        return line.text.hasPrefix("Couldn't") || line.text.hasPrefix("Failed") ? "exclamationmark" : "link"
    }

    var body: some View {
        HStack(spacing: 12) {
            Image(systemName: icon)
                .foregroundStyle(line.progress == nil ? AnyShapeStyle(.secondary) : AnyShapeStyle(.link))
                .frame(width: 40, height: 40)
                .background(Color(.tertiarySystemFill), in: .rect(cornerRadius: 10, style: .continuous))
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 6) {
                HStack(alignment: .firstTextBaseline) {
                    Text(line.text).lineLimit(3)
                    if let p = line.progress {
                        Spacer()
                        Text(p, format: .percent.precision(.fractionLength(0))).font(.subheadline).monospacedDigit().foregroundStyle(.secondary)
                    }
                }
                if let p = line.progress { ProgressView(value: p).accessibilityHidden(true) }
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 10)
        .accessibilityElement(children: .combine)
    }
}

// MARK: Camera

private struct CameraView: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        @Bindable var model = model
        NavigationStack {
            List {
                Section {
                    VStack(spacing: 10) {
                        Image(systemName: model.cameraOn ? "camera.fill" : "camera")
                            .font(.system(size: 52)).foregroundStyle(.link).frame(height: 72).accessibilityHidden(true)
                        Text(model.cameraOn ? "Ready for your computers" : "Use this camera on your computers").font(.title2.bold())
                        Text(model.cameraOn ? "Keep Ferry open here, then start the camera from Ferry on the computer." : "Turn it on here, then start it from Ferry on the computer.")
                            .foregroundStyle(.secondary)
                    }
                    .multilineTextAlignment(.center)
                    .frame(maxWidth: .infinity)
                }
                .listRowBackground(Color.clear)
                Section {
                    Toggle("Use as a camera on computers", isOn: $model.cameraOn)
                        .tint(.green)
                        .onChange(of: model.cameraOn) { _, on in
                            if on { AVCaptureDevice.requestAccess(for: .video) { _ in } }
                        }
                } footer: {
                    Text("Only while Ferry is open on screen. With a Mac, Continuity Camera works on its own, without Ferry.")
                }
            }
            .navigationTitle("Camera")
        }
    }
}

// MARK: Devices

private struct DevicesView: View {
    @Environment(AppModel.self) private var model
    let pair: () -> Void
    let sendFiles: (FfiPeer) -> Void
    @State private var newPhone = false
    @State private var forgetting: FfiPeer?

    var body: some View {
        NavigationStack {
            List {
                Section {
                    ForEach(model.peers, id: \.id) { p in
                        row(p).swipeActions { Button("Forget", role: .destructive) { model.forget(p) } }
                    }
                    Button("Add a device", action: pair)
                }
                if model.peers.contains(where: { ["android", "ios", "ipados"].contains($0.platform) }) {
                    Section { Button("Moving to a new phone…") { newPhone = true } }
                }
            }
            .navigationTitle("Devices")
            .refreshable { model.refresh() }
            .sheet(isPresented: $newPhone) { NewPhoneView() }
            .alert("Forget \(forgetting?.name ?? "")?", isPresented: Binding(get: { forgetting != nil }, set: { if !$0 { forgetting = nil } }), presenting: forgetting) { p in
                Button("Forget", role: .destructive) { model.forget(p) }
                Button("Cancel", role: .cancel) {}
            } message: { _ in Text("To use them together again, pair them again.") }
        }
    }

    private func row(_ p: FfiPeer) -> some View {
        HStack(spacing: 14) {
            DeviceArt(platform: p.platform, width: 60).frame(width: 60, height: 38)
            VStack(alignment: .leading) {
                Text(p.name)
                Text(model.connected(p) ? "Connected" : "Not connected").font(.footnote).foregroundStyle(.secondary)
            }
            Spacer()
            Menu {
                Button("Send files…", systemImage: "folder") { sendFiles(p) }
                Button("Send clipboard", systemImage: "doc.on.clipboard") { model.sendClipboard(to: p) }
                Button("Forget…", systemImage: "trash", role: .destructive) { forgetting = p }
            } label: { Image(systemName: "ellipsis.circle").font(.title3).frame(minWidth: 44, minHeight: 44) }
            .accessibilityLabel("Actions for \(p.name)")
        }
    }
}
