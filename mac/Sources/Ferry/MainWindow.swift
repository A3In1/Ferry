import FerryCore
import FerryLogic
import ServiceManagement
import SwiftUI

/// AppModel isn't observable: `n` moves whenever it changes, and the views below read it to redraw.
@MainActor @Observable final class Live {
    var n = 0
    var page = Page.home
    /// The device the window and the menu-bar panel are about; nil = the first connected one.
    var peerId: String?
    /// The phone this Mac asked to ring, so the button can stop it.
    var ringing: String?
}

enum Page: String, CaseIterable, Identifiable {
    case home = "Home", messages = "Messages", calls = "Calls", files = "Files"
    case camera = "Camera and Sound", control = "Mouse and Keyboard", nearby = "Share Nearby"
    case devices = "Devices", settings = "Settings"
    var id: Self { self }
    var icon: String {
        switch self {
        case .home: "house"; case .messages: "message"; case .calls: "phone"; case .files: "folder"
        case .camera: "camera"; case .control: "cursorarrow"; case .nearby: "dot.radiowaves.left.and.right"
        case .devices: "laptopcomputer.and.iphone"; case .settings: "gearshape"
        }
    }
}

/// What the window and the panel need: state, and the actions that live in the app delegate.
@MainActor struct Hub {
    let model: AppModel
    let live: Live
    let updates: Updates
    let pair: () -> Void
    let open: (Page) -> Void
    let about: () -> Void
    let toggleLogin: () -> Void

    var peer: FfiPeer? {
        model.peers.first { $0.id == live.peerId } ?? model.peers.first { model.node?.route(peerId: $0.id) != nil } ?? model.peers.first
    }

    /// A switch over a model property that has no change signal of its own.
    func binding(_ get: @escaping @MainActor () -> Bool, _ set: @escaping @MainActor (Bool) -> Void) -> Binding<Bool> {
        Binding(get: { get() }, set: { set($0); live.n += 1 })
    }

    var status: String {
        guard let peer else { return "" }
        var text = model.connection(peer.id).0
        if let b = model.battery[peer.id] { text += ", \(b.percent)% battery\(b.charging ? ", charging" : "")" }
        return text
    }

    var connected: Bool { peer.map { model.connection($0.id).0.hasPrefix("Connected") } ?? false }

    struct Quick: Identifiable {
        let id: String
        var short: String
        let icon: String
        var on = false
        var help = ""
        var enabled = true
        let run: @MainActor () -> Void
    }

    /// The buttons for `peer`; `short` is the panel's label.
    func quick(_ peer: FfiPeer) -> [Quick] {
        let clip = Quick(id: "Send Clipboard", short: "Clipboard", icon: "doc.on.clipboard",
                         help: model.clipboardHasText ? "Send the text or link you copied to \(peer.name)" : "The clipboard has no text to send",
                         enabled: model.clipboardHasText) { model.sendClipboard(to: peer.id) }
        if ["ios", "ipados"].contains(peer.platform) {
            return [clip, Quick(id: "iPhone Mirroring", short: "Mirroring", icon: "iphone",
                                help: "Apple's iPhone Mirroring shows and controls \(peer.name) on this Mac") { model.openIPhoneMirroring() }]
        }
        let sharing = model.cursorPeer == peer.id
        let cursor = Quick(id: "Share Cursor", short: "Cursor", icon: "cursorarrow.motionlines", on: sharing,
                           help: "Move the pointer past the \(model.cursorEdge.rawValue) edge of the screen to use it on \(peer.name)") {
            model.cursorPeer = sharing ? nil : peer.id
            live.n += 1
        }
        if isComputer(peer.platform) { return [clip, cursor] }
        let rings = live.ringing == peer.id, dnd = model.phoneDnd[peer.id] == true
        var all = [
            clip,
            Quick(id: rings ? "Stop Ringing" : "Ring Phone", short: rings ? "Stop" : "Ring", icon: rings ? "bell.slash" : "bell", on: rings,
                  help: "Rings \(peer.name) at full volume, even when it's on silent") {
                model.ring(!rings, peer: peer.id)
                live.ringing = rings ? nil : peer.id
            },
            Quick(id: "Take Photo", short: "Take Photo", icon: "camera",
                  help: "Take a photo on \(peer.name). It goes on this Mac's clipboard, ready to paste.") { model.askCapture(peer, scan: false) },
            Quick(id: "Scan Document", short: "Scan", icon: "doc.viewfinder",
                  help: "Scan a document on \(peer.name). The PDF goes on this Mac's clipboard, ready to paste.") { model.askCapture(peer, scan: true) },
            cursor,
            Quick(id: "Do Not Disturb", short: "Do Not Disturb", icon: "moon", on: dnd, help: "Turn Do Not Disturb on or off on \(peer.name)") {
                model.setPhoneDnd(!dnd, peer: peer.id)
            },
            // last, so the panel (nine tiles) drops it when the hotspot is there
            Quick(id: "Share Wi-Fi…", short: "Wi-Fi", icon: "wifi",
                  help: "Send this Mac's Wi-Fi network and its password to \(peer.name). Ferry asks first.") { model.shareWifi(with: peer) },
        ]
        // Instant hotspot: only once the phone has shared its hotspot with this Mac
        if let h = model.phoneHotspot, h.phones.contains(peer.id) {
            let joined = h.joinedSSID != nil
            all.insert(Quick(id: joined ? "Leave Hotspot" : h.trying ? "Joining Hotspot…" : "Use Phone Hotspot", short: "Hotspot",
                             icon: "personalhotspot", on: joined,
                             help: joined ? "Go back to your usual Wi-Fi" : "Join \(peer.name)'s hotspot. The phone asks you to turn it on with one tap.") {
                if joined { h.leave() } else { h.useNow(peer.id) }
                live.n += 1
            }, at: all.count - 1)
        }
        return all
    }
}

// MARK: pieces

extension Color {
    fileprivate static func pair(_ light: Int, _ dark: Int) -> Color {
        Color(nsColor: NSColor(name: nil) { look in
            let v = look.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua ? dark : light
            return NSColor(srgbRed: CGFloat(v >> 16 & 255) / 255, green: CGFloat(v >> 8 & 255) / 255, blue: CGFloat(v & 255) / 255, alpha: 1)
        })
    }
    static let page = pair(0xF2F2F7, 0x000000), card = pair(0xFFFFFF, 0x1C1C1E), side = pair(0xE9E9EE, 0x161618)
    static let accentText = pair(0x0066CC, 0x2997FF)
}

/// Capsule buttons: blue for the one main action, grey for the rest.
private struct Pill: ButtonStyle {
    var main = false
    @Environment(\.isEnabled) private var enabled

    func makeBody(configuration: Configuration) -> some View {
        configuration.label.fontWeight(.medium).lineLimit(1)
            .foregroundStyle(main ? Color.white : configuration.role == .destructive ? .red : .primary)
            .padding(.horizontal, 16).frame(minHeight: 32)
            .background(main ? Color.ferryBlue : Color.primary.opacity(0.08), in: .capsule)
            .contentShape(.capsule)
            .opacity(enabled ? configuration.isPressed ? 0.7 : 1 : 0.45)
    }
}

private struct Card<Content: View>: View {
    var title: String?
    @ViewBuilder let content: Content

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if let title { Text(title).font(.headline).accessibilityAddTraits(.isHeader) }
            content
        }
        .padding(16)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.card, in: .rect(cornerRadius: 16, style: .continuous))
    }
}

/// A name, what it does, and its control at the end.
private struct SettingRow<End: View>: View {
    let name: String
    var about: String?
    @ViewBuilder let end: End

    var body: some View {
        HStack(spacing: 16) {
            VStack(alignment: .leading, spacing: 2) {
                Text(name)
                if let about { Text(about).font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true) }
            }
            Spacer(minLength: 0)
            end
        }
        .padding(.vertical, 3)
        .frame(minHeight: 32)
    }
}

@MainActor private func switchRow(_ name: String, _ about: String? = nil, _ on: Binding<Bool>) -> some View {
    SettingRow(name: name, about: about) {
        Toggle(name, isOn: on).toggleStyle(.switch).labelsHidden().tint(.green).accessibilityHint(about ?? "")
    }
}

/// The device's calls and music, in the window and the panel.
private struct Happening: View {
    let hub: Hub
    let peer: FfiPeer

    var body: some View {
        let _ = hub.live.n
        let model = hub.model
        if let who = model.activeCalls[peer.id] {
            Card {
                HStack {
                    Label("On a call with \(who)", systemImage: "phone.fill").lineLimit(1)
                    Spacer()
                    if model.talkOnMac, model.talk.ready {
                        let toMac = !model.talk.audioOnMac
                        Button(toMac ? "Move to Mac" : "Move to Phone") { model.moveCallAudio(toMac: toMac) }
                    }
                    Button("Hang Up", role: .destructive) { model.callCommand(.decline, peer: peer.id) }
                }
            }
        }
        if let np = model.nowPlaying[peer.id] {
            Card {
                HStack(spacing: 4) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(np.title.isEmpty ? np.app : np.title).fontWeight(.medium).lineLimit(1)
                        Text(np.artist.isEmpty ? np.app : np.artist).font(.callout).foregroundStyle(.secondary).lineLimit(1)
                    }
                    Spacer()
                    control("backward.fill", "Previous Track", .previous)
                    control(np.playing ? "pause.fill" : "play.fill", np.playing ? "Pause" : "Play", .playPause)
                    control("forward.fill", "Next Track", .next)
                }
            }
        }
    }

    private func control(_ icon: String, _ name: String, _ cmd: FfiMediaCmd) -> some View {
        Button { hub.model.media(cmd, peer: peer.id) } label: { Image(systemName: icon).frame(width: 34, height: 30).contentShape(.rect) }
            .buttonStyle(.plain).help(name).accessibilityLabel(name)
    }
}

/// Things that need the user: Ferry didn't start, notifications are off, a phone on USB isn't paired.
private struct Problems: View {
    let hub: Hub

    var body: some View {
        let _ = hub.live.n
        let model = hub.model
        if model.node == nil { note(model.startFailed ? "Ferry couldn't start. Quit Ferry and open it again." : model.status) }
        if model.notificationsOff {
            note("Notifications are off, so macOS hides your phone's messages, calls and the files that arrive.", "Turn On…") { model.openNotificationSettings() }
        }
        if model.bluetoothEnabled, let text = model.bluetoothNote { note(text) }
        if model.talkOnMac, let text = model.talk.problem { note(text) }
        if let peer = hub.peer, model.cursorPeer == peer.id, let text = model.crossing?.problem ?? model.computerCrossing?.problem { note(text) }
        if model.usbLinks.contains(where: { !$0.serial.hasPrefix("ble:") && model.peer($0.peerId) == nil }) {
            note("A phone on USB isn't paired yet.", "Pair over USB") { model.pairOverUSB() }
        }
    }

    private func note(_ text: String, _ button: String? = nil, _ run: @escaping () -> Void = {}) -> some View {
        HStack {
            Text(text).fixedSize(horizontal: false, vertical: true)
            Spacer(minLength: 8)
            if let button { Button(button, action: run) }
        }
        .padding(.horizontal, 14).padding(.vertical, 10)
        .background(Color.ferryBlue.opacity(0.13), in: .rect(cornerRadius: 12, style: .continuous))
    }
}

/// Running transfers, then what happened lately.
private struct RecentList: View {
    let hub: Hub
    let limit: Int

    var body: some View {
        let _ = hub.live.n
        let running = hub.model.transferList.items
        let lines = hub.model.lines.filter { l in !running.contains { $0.id == l.id } }.prefix(limit)
        if running.isEmpty, lines.isEmpty {
            Text("Nothing sent or received yet. Drop files here or on the Ferry icon to send them.").foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
        ForEach(running) { t in TransferRow(transfer: t) { hub.model.cancel(t) } }
        ForEach(lines, id: \.id) { l in
            Label { Text(l.text).lineLimit(2).truncationMode(.middle) } icon: { Image(systemName: l.symbol).foregroundStyle(.secondary) }
                .padding(.vertical, 2)
        }
    }
}

// MARK: the window

struct MainView: View {
    let hub: Hub
    @State private var query = ""
    @State private var dropping = false

    /// What the search finds: words people look for, and the page that has it.
    private static let features: [(String, Page)] = [
        ("Send Files", .home), ("Send Clipboard", .home), ("Ring Phone", .home), ("Take Photo", .home), ("Scan Document", .home),
        ("Do Not Disturb", .home), ("Share Wi-Fi", .home), ("Phone Hotspot", .home), ("Now Playing", .home), ("Transfers", .home),
        ("Text Messages", .messages), ("Recent Calls", .calls), ("Browse Phone Files", .files),
        ("Phone Camera", .camera), ("Play Phone Sound", .camera),
        ("Share Cursor", .control), ("Phone as a Remote", .control), ("Require Mac Password", .control),
        ("Receive from Anyone", .nearby), ("Send to Someone Nearby", .nearby), ("Share Files by Link", .nearby),
        ("Pair a Phone", .devices), ("Pair over USB", .devices), ("Forget a Device", .devices),
        ("Sync Clipboard", .settings), ("Bluetooth", .settings), ("Focus Sync", .settings), ("Join Hotspot When Offline", .settings),
        ("Talk on the Mac", .settings), ("Open at Login", .settings), ("Check for Updates", .settings), ("Quit Ferry", .settings),
    ]

    var body: some View {
        let _ = hub.live.n
        HStack(spacing: 0) {
            sidebar.frame(width: 232).background(Color.side)
            Color.primary.opacity(0.1).frame(width: 1)
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    Problems(hub: hub)
                    page
                }
                .buttonStyle(Pill())
                .padding(28).padding(.top, 8)
                .frame(maxWidth: 1000, alignment: .leading)
                .frame(maxWidth: .infinity)
            }
            .background(Color.page)
            .id(hub.live.page) // each page starts at its top
        }
        .ignoresSafeArea()
        .overlay { if dropping { RoundedRectangle(cornerRadius: 12).strokeBorder(Color.ferryBlue, lineWidth: 3) } }
        .dropDestination(for: URL.self) { urls, _ in
            let files = urls.filter(\.isFileURL)
            guard let peer = hub.peer, !files.isEmpty else { return false }
            hub.model.send(files, to: peer)
            return true
        } isTargeted: { dropping = $0 }
    }

    private var sidebar: some View {
        VStack(alignment: .leading, spacing: 2) {
            TextField("Search features", text: $query).textFieldStyle(.roundedBorder).controlSize(.large).padding(.bottom, 8)
                .onSubmit { if let f = found.first { go(f.1) } }
                .onExitCommand { query = "" }
            if query.isEmpty {
                if hub.model.peers.count > 1 {
                    Picker("Device", selection: Binding(get: { hub.peer?.id }, set: { hub.live.peerId = $0 })) {
                        ForEach(hub.model.peers, id: \.id) { Text($0.name).tag(Optional($0.id)) }
                    }
                    .labelsHidden().padding(.bottom, 6)
                }
                ForEach(Page.allCases) { p in
                    if p == .camera || p == .devices { Spacer().frame(height: 14) }
                    item(p.rawValue, p, current: hub.live.page == p)
                }
            } else {
                ForEach(found, id: \.0) { item($0.0, $0.1, current: false) }
                if found.isEmpty { Text("Nothing found").foregroundStyle(.secondary).padding(10) }
            }
            Spacer()
        }
        .padding(.horizontal, 10).padding(.top, 44).padding(.bottom, 12)
    }

    private var found: [(String, Page)] { Self.features.filter { $0.0.localizedCaseInsensitiveContains(query) } }

    private func go(_ p: Page) {
        query = ""
        hub.open(p)
    }

    private func item(_ name: String, _ p: Page, current: Bool) -> some View {
        Button { go(p) } label: {
            HStack(spacing: 10) {
                Image(systemName: p.icon).foregroundStyle(Color.accentText).frame(width: 20)
                Text(name).fontWeight(current ? .semibold : .regular).lineLimit(1)
                Spacer()
                if p == .messages, let peer = hub.peer, let n = hub.model.phoneTexts[peer.id]?.unread, n > 0 {
                    Text("\(n)").font(.callout).foregroundStyle(.secondary).accessibilityLabel("\(n) unread")
                }
            }
            .padding(.horizontal, 10).frame(height: 32)
            .background(current ? Color.primary.opacity(0.1) : .clear, in: .rect(cornerRadius: 8, style: .continuous))
            .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(current ? .isSelected : [])
    }

    private func title(_ text: String, _ about: String? = nil) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(text).font(.system(size: 28, weight: .bold)).accessibilityAddTraits(.isHeader)
            if let about { Text(about).foregroundStyle(.secondary) }
        }
    }

    @ViewBuilder private var page: some View {
        switch hub.live.page {
        case .home, .messages, .calls, .files: home // the last three have windows of their own
        case .camera: camera
        case .control: control
        case .nearby: nearby
        case .devices: devices
        case .settings: settings
        }
    }

    @ViewBuilder private var home: some View {
        if let peer = hub.peer {
            HStack(spacing: 16) {
                VStack(alignment: .leading, spacing: 4) {
                    Text(peer.name).font(.system(size: 28, weight: .bold)).lineLimit(1).accessibilityAddTraits(.isHeader)
                    HStack(spacing: 7) {
                        Circle().fill(hub.connected ? Color.green : Color.secondary).frame(width: 8, height: 8).accessibilityHidden(true)
                        Text(hub.status).foregroundStyle(.secondary)
                    }
                }
                Spacer()
                Button("Send Files…") { hub.model.chooseAndSend(to: peer) }
                    .buttonStyle(Pill(main: true)).keyboardShortcut("o")
            }
            HStack(alignment: .top, spacing: 16) {
                DeviceArt(platform: peer.platform, width: isComputer(peer.platform) ? 200 : 560)
                    .padding(24).frame(width: 250)
                    .background(Color.card, in: .rect(cornerRadius: 16, style: .continuous))
                VStack(spacing: 14) {
                    LazyVGrid(columns: [GridItem(.adaptive(minimum: 165), spacing: 10)], spacing: 10) {
                        ForEach(hub.quick(peer)) { q in
                            Button(action: q.run) {
                                HStack(spacing: 10) {
                                    Image(systemName: q.icon).foregroundStyle(q.on ? Color.white : .accentText).frame(width: 20)
                                    Text(q.id).fontWeight(.medium).lineLimit(1)
                                    Spacer(minLength: 0)
                                }
                                .foregroundStyle(q.on ? Color.white : .primary)
                                .padding(.horizontal, 14).frame(height: 52)
                                .background(q.on ? Color.ferryBlue : .card, in: .rect(cornerRadius: 14, style: .continuous))
                                .contentShape(.rect)
                            }
                            .buttonStyle(.plain).disabled(!q.enabled).opacity(q.enabled ? 1 : 0.45).help(q.help)
                            .accessibilityAddTraits(q.on ? .isSelected : [])
                        }
                    }
                    Happening(hub: hub, peer: peer)
                    Card(title: "Recent") { RecentList(hub: hub, limit: 8) }
                }
            }
        } else {
            VStack(spacing: 12) {
                DeviceArt(platform: "android", width: 380).padding(.bottom, 12)
                Text("Connect your phone").font(.system(size: 28, weight: .bold)).accessibilityAddTraits(.isHeader)
                Text("Send files, share the clipboard, and see texts, calls and notifications on this Mac.").foregroundStyle(.secondary)
                Button("Add a Device…", action: hub.pair).buttonStyle(Pill(main: true)).disabled(hub.model.node == nil).padding(.top, 6)
            }
            .multilineTextAlignment(.center).frame(maxWidth: .infinity).padding(.top, 40)
        }
    }

    private var none: some View { Card { Text("Add a phone or computer first.").foregroundStyle(.secondary) } }

    @ViewBuilder private var camera: some View {
        title("Camera and Sound")
        if let peer = hub.peer, !isComputer(peer.platform) {
            let apple = ["ios", "ipados"].contains(peer.platform)
            Card {
                SettingRow(name: "Use \(peer.name) as a camera", about: apple ? "Continuity Camera: pick it as the camera in any app" : "Turn on Camera in Ferry on the phone first") {
                    Button(apple ? "How It Works…" : "Open…") { apple ? hub.model.explainContinuityCamera(peer) : hub.model.openPhoneCamera(peer) }
                }
                if !apple {
                    Divider()
                    SettingRow(name: "Play the phone's sound on this Mac", about: "Turn on Sound in Ferry on the phone first; Android asks there") {
                        Button(hub.model.phoneSounds[peer.id] == nil ? "Play" : "Stop") { hub.model.togglePhoneSound(peer) }
                            .accessibilityLabel(hub.model.phoneSounds[peer.id] == nil ? "Play Phone Sound" : "Stop Phone Sound")
                    }
                }
            }
        } else if hub.peer == nil { none } else { Card { Text("Pick a phone in the sidebar to use its camera and sound.").foregroundStyle(.secondary) } }
    }

    @ViewBuilder private var control: some View {
        let model = hub.model
        title("Mouse and Keyboard")
        if let peer = hub.peer, !["ios", "ipados"].contains(peer.platform) {
            let computer = isComputer(peer.platform)
            Card {
                switchRow("Share Cursor with \(peer.name)",
                          "Move the pointer past the \(model.cursorEdge.rawValue) edge of the screen. \(computer ? "Control-Option-Escape" : "Escape") brings it back.",
                          hub.binding({ model.cursorPeer == peer.id }) { model.cursorPeer = $0 ? peer.id : nil })
                Divider()
                SettingRow(name: "Cursor crosses at") {
                    Picker("Cursor crosses at", selection: Binding(get: { model.cursorEdge }, set: { model.cursorEdge = $0; hub.live.n += 1 })) {
                        ForEach(ScreenEdge.allCases, id: \.self) { Text($0 == .left ? "Left Edge" : "Right Edge").tag($0) }
                    }
                    .pickerStyle(.segmented).labelsHidden().fixedSize()
                }
                Divider()
                switchRow("Require Mac password for Share Cursor", "Touch ID or your password before it starts, remembered for 5 minutes",
                          hub.binding({ MacAuth.required }) { if $0 != MacAuth.required { MacAuth.required.toggle() } })
            }
            Card {
                if computer {
                    switchRow("\(peer.name) can use this Mac's mouse and keyboard", "Control-Option-Escape stops it",
                              hub.binding({ model.allowsRemoteInput(peer.id) }) { model.setRemoteInput($0, peer: peer.id) })
                } else {
                    switchRow("Use \(peer.name) as a remote", "A touchpad and keyboard for this Mac, and your “Ferry” Shortcuts",
                              hub.binding({ model.allowsRemote(peer.id) }) { model.setPhoneRemote($0, peer: peer) })
                }
            }
        } else if let peer = hub.peer {
            Card { SettingRow(name: "Use \(peer.name) from this Mac", about: "Through Apple's iPhone Mirroring") { Button("Open") { model.openIPhoneMirroring() } } }
        } else { none }
    }

    @ViewBuilder private var nearby: some View {
        let model = hub.model, receiving = model.dropWindow != nil, targets = model.dropTargets()
        title("Share Nearby", "For devices that aren't paired. You're asked about every file sent to you.")
        Card {
            SettingRow(name: receiving ? "Receiving from anyone" : "Receive from anyone for 10 minutes", about: "From Ferry or a web browser on the same network") {
                Button(receiving ? "Show…" : "Start") { receiving ? model.showDropWindow() : model.openDrop() }
            }
            Divider()
            SettingRow(name: "Share files by link", about: "Anyone with the link can download them for 10 minutes") { Button("Choose Files…") { model.shareByLink() } }
        }
        .disabled(model.node == nil)
        Card(title: "Send to someone nearby") {
            if targets.isEmpty { Text("Nobody nearby is receiving. Ask them to turn on Receive from Anyone in Ferry.").foregroundStyle(.secondary) }
            ForEach(targets, id: \.id) { d in SettingRow(name: d.name) { Button("Send…") { model.sendDrop(to: d) }.accessibilityLabel("Send to \(d.name)") } }
        }
    }

    @ViewBuilder private var devices: some View {
        let model = hub.model
        title("Devices")
        Card {
            if model.peers.isEmpty { Text("No paired devices yet.").foregroundStyle(.secondary) }
            ForEach(model.peers, id: \.id) { p in
                HStack(spacing: 14) {
                    DeviceArt(platform: p.platform, width: 64).frame(width: 64)
                    VStack(alignment: .leading, spacing: 2) {
                        Text(p.name)
                        Text(model.connection(p.id).0).font(.callout).foregroundStyle(.secondary)
                    }
                    Spacer()
                    Button("Open") { hub.live.peerId = p.id; hub.open(.home) }.accessibilityLabel("Open \(p.name)")
                    Button("Forget…", role: .destructive) { model.forget(p); hub.live.n += 1 }.accessibilityLabel("Forget \(p.name)")
                }
                if p.id != model.peers.last?.id { Divider() }
            }
        }
        HStack {
            Button("Add a Device…", action: hub.pair).buttonStyle(Pill(main: true)).keyboardShortcut("n")
            Button("Pair over USB…") { model.pairOverUSB() }.disabled(model.usbUnavailable)
                .help(model.usbUnavailable ? "Pairing over USB needs Android platform-tools (adb) on this Mac"
                    : "Plug your phone into this Mac with a USB cable to pair without scanning")
        }
        .disabled(model.node == nil)
    }

    @ViewBuilder private var settings: some View {
        let model = hub.model, updates = hub.updates, hasPhone = !model.peers.isEmpty
        title("Settings")
        Card {
            switchRow("Sync clipboard", model.syncClipboard && model.clipboardDenied
                ? "Ferry can't read the clipboard. Allow it in System Settings → Privacy & Security → Paste from Other Apps."
                : "Text you copy here goes to your phone. Text copied on the phone always comes to the Mac.",
                hub.binding({ model.syncClipboard }) { model.syncClipboard = $0 })
            Divider()
            switchRow("Use Bluetooth", "Reach your phone when it isn't on the same Wi-Fi", hub.binding({ model.bluetoothEnabled }) { model.bluetoothEnabled = $0 })
            if let h = model.phoneHotspot, !h.phones.isEmpty {
                Divider()
                switchRow("Join phone hotspot when offline", "When this Mac has no network, ask the phone to turn on its hotspot",
                          hub.binding({ h.automatic }) { h.automatic = $0 })
            }
            Divider()
            SettingRow(name: "Focus sync", about: "Have your phone follow this Mac's Focus") { Button("Set Up…") { model.showFocusSetup() }.disabled(!hasPhone) }
            Divider()
            switchRow("Talk on the Mac (trial)", model.talkOnMacBlocked
                ? "This version of macOS doesn't let apps play a phone call's sound. To talk away from the phone, connect earphones to the phone."
                : "Answer calls with this Mac's microphone and speakers. Pair the phone in System Settings → Bluetooth first. While it's on, "
                    + "the phone may send every call's audio here.", hub.binding({ model.talkOnMac }) { model.talkOnMac = $0 })
                .disabled(!hasPhone || model.talkOnMacBlocked)
        }
        Card {
            switchRow("Open at login", nil, hub.binding({ SMAppService.mainApp.status == .enabled }) { _ in hub.toggleLogin() })
            Divider()
            switchRow("Check for updates automatically", updates.feed == nil ? "Updates aren't set up for this build yet" : nil,
                      hub.binding({ updates.automatic }) { updates.automatic = $0 }).disabled(updates.feed == nil)
            Divider()
            SettingRow(name: "Ferry \(Updates.version)") {
                Button(updates.available.map { "Update to \($0)…" } ?? "Check for Updates…") { updates.check() }.disabled(!updates.canCheck)
            }
        }
        HStack {
            Button("About Ferry", action: hub.about)
            Button("Quit Ferry") { NSApp.terminate(nil) }.keyboardShortcut("q")
        }
    }
}

// MARK: the menu-bar panel

struct PanelView: View {
    let hub: Hub
    let close: () -> Void

    var body: some View {
        let _ = hub.live.n
        VStack(spacing: 10) {
            Problems(hub: hub)
            if let peer = hub.peer {
                Card {
                    HStack(spacing: 12) {
                        DeviceArt(platform: peer.platform, width: isComputer(peer.platform) ? 70 : 96)
                        VStack(alignment: .leading, spacing: 2) {
                            if hub.model.peers.count > 1 {
                                Menu(peer.name) { ForEach(hub.model.peers, id: \.id) { p in Button(p.name) { hub.live.peerId = p.id } } }
                                    .menuStyle(.borderlessButton).font(.headline).fixedSize()
                            } else {
                                Text(peer.name).font(.headline).lineLimit(1)
                            }
                            Text(hub.status).font(.callout).foregroundStyle(.secondary).lineLimit(2)
                        }
                        Spacer(minLength: 0)
                        Button("Send") { close(); hub.model.chooseAndSend(to: peer) }
                            .buttonStyle(Pill(main: true)).accessibilityLabel("Send files to \(peer.name)")
                    }
                }
                LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 10), count: 3), spacing: 10) {
                    if !isComputer(peer.platform), !["ios", "ipados"].contains(peer.platform) {
                        tile("Messages", "message", badge: hub.model.phoneTexts[peer.id]?.unread ?? 0) { close(); hub.open(.messages) }
                        tile("Files", "folder") { close(); hub.open(.files) }
                    }
                    ForEach(hub.quick(peer).prefix(7)) { q in
                        tile(q.short, q.icon, on: q.on, enabled: q.enabled, help: q.help) {
                            if !["Ring", "Stop", "Cursor", "Do Not Disturb"].contains(q.short) { close() }
                            q.run()
                        }
                    }
                }
                Happening(hub: hub, peer: peer)
                Card { RecentList(hub: hub, limit: 3) }
            } else {
                Card {
                    Text("Connect your phone").font(.headline)
                    Text("Send files, share the clipboard, and see texts and calls on this Mac.").foregroundStyle(.secondary)
                    Button("Add a Device…") { close(); hub.pair() }.buttonStyle(Pill(main: true)).disabled(hub.model.node == nil)
                }
            }
            HStack(spacing: 10) {
                footer("Open Ferry") { hub.open(hub.live.page) }
                footer("Settings") { hub.open(.settings) }
            }
        }
        .buttonStyle(Pill())
        .padding(10)
        .frame(width: 340)
        .background(Color.page)
    }

    private func footer(_ name: String, _ run: @escaping () -> Void) -> some View {
        Button { close(); run() } label: { Text(name).fontWeight(.medium).frame(maxWidth: .infinity) }
    }

    private func tile(_ name: String, _ icon: String, on: Bool = false, enabled: Bool = true, badge: Int = 0, help: String = "",
                      _ run: @escaping () -> Void) -> some View {
        Button(action: run) {
            VStack(spacing: 7) {
                Image(systemName: icon).font(.system(size: 18)).frame(height: 22)
                Text(badge > 0 ? "\(name) \(badge)" : name).font(.callout).lineLimit(1).minimumScaleFactor(0.8).padding(.horizontal, 4)
            }
            .foregroundStyle(on ? Color.white : .primary)
            .frame(maxWidth: .infinity).frame(height: 66)
            .background(on ? Color.ferryBlue : .card, in: .rect(cornerRadius: 14, style: .continuous))
            .contentShape(.rect)
        }
        .buttonStyle(.plain).disabled(!enabled).opacity(enabled ? 1 : 0.45).help(help)
        .accessibilityLabel(badge > 0 ? "\(name), \(badge) unread" : name)
        .accessibilityAddTraits(on ? .isSelected : [])
    }
}
