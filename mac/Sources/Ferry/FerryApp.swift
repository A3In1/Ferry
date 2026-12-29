import AppKit
import CoreImage.CIFilterBuiltins
import FerryCore
import FerryLogic
import ServiceManagement
import SwiftUI
import UserNotifications

/// Menu-bar agent. AppKit `NSStatusItem` (not `MenuBarExtra`) so the icon can take file drops.
@main @MainActor
final class AppDelegate: NSObject, NSApplicationDelegate, NSWindowDelegate {
    static func main() {
        let app = NSApplication.shared
        let delegate = AppDelegate()
        app.delegate = delegate
        app.setActivationPolicy(.accessory) // LSUIElement does this in the bundle; this covers `swift run`
        withExtendedLifetime(delegate) { app.run() }
    }

    private let model = AppModel()
    private lazy var updates = Updates(model: model)
    private let statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
    private let live = Live()
    private let panel = NSPopover()
    private var mainWindow: NSWindow?
    private var pairWindow: NSWindow?

    func application(_ application: NSApplication, open urls: [URL]) {
        urls.forEach(model.openURL)
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        let button = statusItem.button!
        button.image = NSImage(systemSymbolName: "ferry", accessibilityDescription: "Ferry")
        button.toolTip = "Ferry — Drop files here to send them to your phone"
        // The button's window forwards drag callbacks to its delegate (the NSDraggingDestination methods below).
        button.window?.registerForDraggedTypes([.fileURL])
        button.window?.delegate = self

        button.target = self
        button.action = #selector(iconClicked)
        button.sendAction(on: [.leftMouseUp, .rightMouseUp])

        NSApp.servicesProvider = self
        NSUpdateDynamicServices()

        if model.canNotify {
            let center = UNUserNotificationCenter.current()
            center.delegate = self
            model.registerCategories()
            center.requestAuthorization(options: [.alert, .sound]) { _, _ in }
        }

        model.onChange = { [weak self] in self?.live.n += 1 }
        updates.onChange = { [weak self] in self?.live.n += 1 }
        model.onPaired = { [weak self] name in
            self?.pairWindow?.close()
            self?.model.notify("Paired with \(name)", "Click the Ferry icon in the menu bar to read messages and send files.") {
                $0.threadIdentifier = "pairing"
            }
        }
        // nothing paired yet: show what to do, instead of only an icon in the menu bar
        Task {
            await model.ready()
            if model.peers.isEmpty { open(.home) }
        }
    }

    // MARK: the panel and the window

    private lazy var hub = Hub(model: model, live: live, updates: updates,
                               pair: { [weak self] in self?.showPairWindow() }, open: { [weak self] in self?.open($0) },
                               about: { [weak self] in self?.showAbout() }, toggleLogin: { [weak self] in self?.toggleLaunchAtLogin() })

    /// Click: the panel. Right-click or Control-click: a short menu with Quit.
    @objc private func iconClicked() {
        if panel.isShown { return panel.performClose(nil) }
        let button = statusItem.button!, event = NSApp.currentEvent
        if event?.type == .rightMouseUp || event?.modifierFlags.contains(.control) == true {
            let menu = NSMenu()
            menu.items = [ClosureItem("Open Ferry") { [weak self] in self.map { $0.open($0.live.page) } }, .separator(),
                          ClosureItem("Quit Ferry", key: "q") { NSApp.terminate(nil) }]
            menu.popUp(positioning: nil, at: NSPoint(x: 0, y: button.isFlipped ? button.bounds.maxY + 6 : -6), in: button)
            return
        }
        refresh()
        if panel.contentViewController == nil {
            let host = NSHostingController(rootView: PanelView(hub: hub) { [weak self] in self?.panel.performClose(nil) })
            host.sizingOptions = [.preferredContentSize] // grows and shrinks with what's shown
            panel.contentViewController = host
            panel.behavior = .transient
        }
        panel.show(relativeTo: button.bounds, of: button, preferredEdge: .minY)
        panel.contentViewController?.view.window?.makeKey()
    }

    private func refresh() {
        model.refreshPeers()
        model.checkNotifications()
        live.n += 1
    }

    /// Messages, Calls and Files open in their own window; the rest are pages of the main one.
    private func open(_ page: Page) {
        refresh()
        if [.messages, .calls, .files].contains(page) {
            guard let peer = hub.peer, !isComputer(peer.platform), !["ios", "ipados"].contains(peer.platform) else {
                model.showAlert("\(page.rawValue) needs an Android phone", hub.peer == nil ? "Add your phone first, in Devices."
                    : "\(hub.peer!.name) doesn't share this with Ferry. Pick an Android phone in the sidebar.")
                return
            }
            if page == .files { return model.openFiles(peer) }
            model.texts(peer.id).showCalls = page == .calls
            return model.openMessages(peer)
        }
        live.page = page
        if mainWindow == nil {
            let w = EditingWindow(contentRect: NSRect(x: 0, y: 0, width: 1040, height: 700),
                                  styleMask: [.titled, .closable, .miniaturizable, .resizable, .fullSizeContentView], backing: .buffered, defer: false)
            w.title = "Ferry"
            w.titleVisibility = .hidden
            w.titlebarAppearsTransparent = true
            w.isReleasedWhenClosed = false
            w.contentMinSize = NSSize(width: 760, height: 500)
            w.contentView = NSHostingView(rootView: MainView(hub: hub))
            if !w.setFrameUsingName("Main") { w.center() }
            w.setFrameAutosaveName("Main")
            mainWindow = w
        }
        NSApp.activate()
        mainWindow?.makeKeyAndOrderFront(nil)
    }

    /// Opening Ferry again from Finder or Spotlight shows its window.
    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        open(live.page)
        return false
    }

    private func showAbout() {
        NSApp.activate()
        let credits = NSAttributedString(string: "Core \(coreVersion())", attributes: [
            .font: NSFont.systemFont(ofSize: NSFont.smallSystemFontSize), .foregroundColor: NSColor.secondaryLabelColor,
        ])
        NSApp.orderFrontStandardAboutPanel(options: [.credits: credits])
    }

    private func toggleLaunchAtLogin() {
        let service = SMAppService.mainApp
        do {
            if service.status == .enabled { try service.unregister() } else { try service.register() }
        } catch {
            logger.error("Open at Login: \(error, privacy: .public)")
            model.showAlert("Couldn't change Open at Login", "You can add or remove Ferry in System Settings → General → Login Items.")
        }
        if service.status == .requiresApproval { SMAppService.openSystemSettingsLoginItems() }
    }

    private func showPairWindow() {
        if let pairWindow, pairWindow.isVisible {
            NSApp.activate()
            return pairWindow.makeKeyAndOrderFront(nil)
        }
        let window = EditingWindow(contentViewController: NSHostingController(rootView: PairView(model: model) { [weak self] in
            self?.pairWindow?.close()
        }))
        window.title = "Pair Your Phone"
        window.styleMask = [.titled, .closable]
        window.isReleasedWhenClosed = false
        window.center()
        pairWindow = window
        NSApp.activate()
        window.makeKeyAndOrderFront(nil)
    }

    // MARK: sending (drop + Services)

    private func send(_ urls: [URL]) {
        guard !urls.isEmpty else { return }
        Task {
            await model.ready() // Services can launch us; wait for the node before routing
            model.refreshPeers()
            if let peer = model.preferredPeer {
                model.send(urls, to: peer)
            } else if model.node == nil {
                model.showNotRunning()
            } else if model.peers.isEmpty {
                model.showAlert("No phone paired", "Open Ferry from the menu bar and choose Add a Device first.")
            } else {
                let chooser = NSMenu()
                for peer in model.peers {
                    chooser.addItem(ClosureItem("Send to \(peer.name)") { self.model.send(urls, to: peer) })
                }
                let button = statusItem.button!
                chooser.popUp(positioning: nil, at: NSPoint(x: 0, y: button.isFlipped ? button.bounds.maxY + 6 : -6), in: button)
            }
        }
    }

    private func fileURLs(_ pasteboard: NSPasteboard) -> [URL] {
        pasteboard.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL] ?? []
    }

    /// Finder → Services → "Send with Ferry" (NSServices in Info.plist, NSMessage = sendFiles).
    @objc func sendFiles(_ pasteboard: NSPasteboard, userData: String?, error: AutoreleasingUnsafeMutablePointer<NSString?>) {
        send(fileURLs(pasteboard))
    }

    /// Any app → Services → "Send link to phone" (NSMessage = sendLink): a web URL as a link, else text.
    @objc func sendLink(_ pasteboard: NSPasteboard, userData: String?, error: AutoreleasingUnsafeMutablePointer<NSString?>) {
        let url = (pasteboard.readObjects(forClasses: [NSURL.self]) as? [URL])?.first
        model.sendText(pasteboard.string(forType: .string) ?? url?.absoluteString)
    }
}

// MARK: drop onto the menu-bar icon

extension AppDelegate: NSDraggingDestination {
    func draggingEntered(_ sender: any NSDraggingInfo) -> NSDragOperation {
        guard !fileURLs(sender.draggingPasteboard).isEmpty else { return [] }
        statusItem.button?.highlight(true)
        return .copy
    }

    func draggingExited(_ sender: (any NSDraggingInfo)?) {
        statusItem.button?.highlight(false)
    }

    func performDragOperation(_ sender: any NSDraggingInfo) -> Bool {
        statusItem.button?.highlight(false)
        let urls = fileURLs(sender.draggingPasteboard)
        send(urls)
        return !urls.isEmpty
    }
}

// MARK: notifications

extension AppDelegate: UNUserNotificationCenterDelegate {
    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter, willPresent notification: UNNotification
    ) async -> UNNotificationPresentationOptions {
        [.banner, .list, .sound]
    }

    /// Phone notifications ("n|…"): buttons, replies and dismisses go back to the phone.
    /// Texts ("s|…") and calls ("c|…"): reply, copy code, answer/decline; a click on a text opens its thread.
    /// Received-file notifications: body click and "Show in Finder" both reveal the files.
    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse) async {
        let id = response.notification.request.identifier, info = response.notification.request.content.userInfo
        let action = response.actionIdentifier, reply = (response as? UNTextInputNotificationResponse)?.userText ?? ""
        if id.hasPrefix(Notifications.smsPrefix) || id.hasPrefix(Notifications.callPrefix) {
            guard let peer = info[Notifications.peerKey] as? String else { return }
            let address = info[Notifications.addressKey] as? String ?? "", code = info[Notifications.codeKey] as? String ?? ""
            let thread = info[Notifications.threadKey] as? Int64
            await MainActor.run {
                model.textsResponse(peer: peer, action: action, reply: reply, address: address, code: code, thread: thread)
            }
            return
        }
        if id.hasPrefix(Notifications.phonePrefix) {
            guard let peer = info[Notifications.peerKey] as? String, let key = info[Notifications.keyKey] as? String else { return }
            await MainActor.run { model.phoneNotificationResponse(peer: peer, key: key, action: action, reply: reply) }
            return
        }
        if id.hasPrefix(Notifications.linkPrefix) {
            guard action == UNNotificationDefaultActionIdentifier,
                  let text = info[Notifications.urlKey] as? String, let url = webURL(text) else { return }
            await MainActor.run { _ = NSWorkspace.shared.open(url) }
            return
        }
        if id == Notifications.update {
            if action != UNNotificationDismissActionIdentifier { await MainActor.run { updates.check() } }
            return
        }
        guard action != UNNotificationDismissActionIdentifier, let paths = info[Notifications.pathsKey] as? [String] else { return }
        await MainActor.run {
            NSWorkspace.shared.activateFileViewerSelecting(paths.map { URL(filePath: $0) })
        }
    }
}

/// Menu item that runs a closure (avoids a selector per item).
@MainActor final class ClosureItem: NSMenuItem {
    private let handler: @MainActor () -> Void

    init(_ title: String, key: String = "", handler: @escaping @MainActor () -> Void) {
        self.handler = handler
        super.init(title: title, action: #selector(fire), keyEquivalent: key)
        target = self
    }

    required init(coder: NSCoder) { fatalError("not used") }

    @objc private func fire() { handler() }

}

/// The pairing QR (a single-use ticket, valid 10 minutes) and what to do on the phone.
struct PairView: View {
    let model: AppModel
    let close: () -> Void
    @State private var ticket: Result<String, Error>?
    @State private var copied = false
    /// Typed-code pairing (T16): the 8 digits shown instead of the QR code.
    @State private var showCode = false
    @State private var code: String?
    @State private var warning: String?
    @State private var typing = false

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Picker("", selection: $showCode) {
                Text("QR Code").tag(false)
                Text("8-Digit Code").tag(true)
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .onChange(of: showCode) { _, on in on ? newTypedCode() : model.node?.stopPairingCode() }
            if let warning {
                Label(warning, systemImage: "exclamationmark.triangle")
                    .font(.callout).foregroundStyle(.orange).fixedSize(horizontal: false, vertical: true)
            }
            if showCode { codePanel } else { qrPanel }
            HStack {
                Button(showCode ? "New Code" : "New QR Code") { showCode ? newTypedCode() : newCode() }
                Button("Enter a Code…") { typing = true }
                Spacer()
                Button("Done", action: close).keyboardShortcut(.defaultAction)
            }
        }
        .padding(20)
        .frame(width: 530)
        .background { Button("", action: close).keyboardShortcut(.cancelAction).opacity(0) } // Escape closes too
        .sheet(isPresented: $typing) { TypeCodeView(model: model) { typing = false } }
        .onAppear {
            newCode()
            model.onPairingNotice = { notice in
                switch notice {
                case .ticketReplaced(let t):
                    ticket = .success(t)
                    copied = false
                    warning = "Several invalid pairing attempts reached this Mac, so it made a new QR code. The old one no longer works."
                case .wrongCode(let attempts):
                    warning = "A wrong code was typed (\(attempts) of 3). After 3 the code stops working."
                case .codeBurnt:
                    code = nil
                    warning = "Three wrong codes were typed, so that code stopped working. If they weren't all yours, someone nearby tried to pair."
                case .presenceChanged, .remotePhone, .camera:
                    break
                }
            }
        }
        .onDisappear {
            model.onPairingNotice = { _ in }
            // Nothing on screen = nothing anyone can pair with.
            model.node?.stopPairingCode()
            model.node?.cancelPairingTicket()
            model.refreshPeers()
        }
    }

    private var qrPanel: some View {
        VStack(alignment: .leading, spacing: 16) {
            HStack(alignment: .top, spacing: 20) {
                qr.frame(width: 220, height: 220)
                VStack(alignment: .leading, spacing: 12) {
                    Text("On your phone").font(.headline)
                    step(1, "Install Ferry on your Android phone and open it.")
                    step(2, "Tap Scan QR and point the camera at this code.")
                    step(3, "Check that both screens show the same code, then confirm on both.")
                    Text("Your phone will see this Mac as “\(model.node?.deviceName() ?? "this Mac")”. Each code works once, for 10 minutes.")
                        .font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                }
                .frame(width: 250, alignment: .leading)
            }
            DisclosureGroup("Can't scan the code?") {
                VStack(alignment: .leading, spacing: 8) {
                    Text("Copy the pairing link and paste it into Ferry on your phone (Paste pairing link instead). "
                        + "Or plug the phone into this Mac with a USB cable and choose Pair over USB. "
                        + "Or choose 8-Digit Code above and type it on the other device.")
                        .font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                    HStack {
                        Button(copied ? "Copied" : "Copy Pairing Link") {
                            guard case .success(let t) = ticket else { return }
                            NSPasteboard.general.clearContents()
                            NSPasteboard.general.setString(t, forType: .string)
                            copied = true
                        }
                        .disabled((try? ticket?.get()) == nil)
                        Button("Pair over USB…") { model.pairOverUSB() }.disabled(model.usbUnavailable)
                    }
                }
                .padding(.top, 6)
            }
        }
    }

    private var codePanel: some View {
        VStack(alignment: .leading, spacing: 12) {
            if let code {
                Text("\(code.prefix(4)) \(code.suffix(4))")
                    .font(.system(size: 44, weight: .bold, design: .monospaced))
                    .textSelection(.enabled)
                    .accessibilityLabel(code.map(String.init).joined(separator: " "))
                    .frame(maxWidth: .infinity)
            } else {
                Text("No code is showing.").foregroundStyle(.secondary).frame(maxWidth: .infinity)
            }
            step(1, "On the other device, choose Type a Code.")
            step(2, "Pick “\(model.node?.deviceName() ?? "this Mac")” and type these 8 digits.")
            Text("For devices that can't scan a QR code. Both devices must be on the same Wi-Fi. The code works once, "
                + "for 10 minutes, and stops after 3 wrong tries.")
                .font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
        }
    }

    private func newTypedCode() {
        code = model.node?.startPairingCode()
        warning = nil
    }

    @ViewBuilder private var qr: some View {
        switch ticket {
        case .success(let t):
            if let image = qrImage(t) {
                Image(nsImage: image).interpolation(.none).resizable().accessibilityLabel("Pairing QR code")
            }
        case .failure:
            VStack(spacing: 8) {
                Image(systemName: "exclamationmark.triangle").font(.title)
                Text("Couldn't create a pairing code.").multilineTextAlignment(.center)
                Button("Try Again", action: newCode)
            }
            .foregroundStyle(.secondary)
        case nil:
            ProgressView()
        }
    }

    private func step(_ n: Int, _ text: String) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Text("\(n)").font(.callout.bold().monospacedDigit()).foregroundStyle(.secondary)
            Text(text).fixedSize(horizontal: false, vertical: true)
        }
    }

    private func newCode() {
        ticket = model.newTicket()
        copied = false
        warning = nil
        if case .failure(let e) = ticket { logger.error("pairing ticket: \(e, privacy: .public)") }
    }

    private func qrImage(_ text: String) -> NSImage? {
        let filter = CIFilter.qrCodeGenerator()
        filter.message = Data(text.utf8)
        filter.correctionLevel = "M"
        guard let out = filter.outputImage,
              let cg = CIContext().createCGImage(out, from: out.extent) else { return nil }
        // 1 px per module; `.interpolation(.none)` scales it up without blurring.
        return NSImage(cgImage: cg, size: out.extent.size)
    }
}

/// Typed-code pairing, typing side (T16): pick a device that shows a code, type its digits.
struct TypeCodeView: View {
    let model: AppModel
    let close: () -> Void
    @State private var devices: [FfiPairingDevice] = []
    @State private var picked: String?
    @State private var text = ""
    @State private var busy = false
    @State private var error: String?

    private var target: FfiPairingDevice? {
        devices.first { $0.id == picked } ?? (devices.count == 1 ? devices[0] : nil)
    }

    private var digits: String? {
        let d = text.filter { !$0.isWhitespace && $0 != "-" }
        return d.count == 8 && d.allSatisfy(\.isASCII) && d.allSatisfy(\.isNumber) ? d : nil
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Type a Pairing Code").font(.headline)
            Text("On the other device, choose to show an 8-digit code.").font(.callout).foregroundStyle(.secondary)
            if devices.isEmpty {
                HStack(spacing: 8) {
                    ProgressView().controlSize(.small)
                    Text("Looking for devices showing a code on this network…")
                }
            } else {
                Picker("Device", selection: Binding(get: { target?.id }, set: { picked = $0 })) {
                    ForEach(devices, id: \.id) { d in Text(d.name).tag(Optional(d.id)) }
                }
            }
            TextField("Code", text: $text)
                .font(.system(.title2, design: .monospaced))
                .disabled(busy)
            if let error {
                Text(error).font(.callout).foregroundStyle(.red).fixedSize(horizontal: false, vertical: true)
            }
            HStack {
                Spacer()
                Button("Cancel", action: close).disabled(busy)
                Button("Pair", action: pair).keyboardShortcut(.defaultAction).disabled(busy || digits == nil || target == nil)
            }
        }
        .padding(20)
        .frame(width: 400)
        .task {
            while !Task.isCancelled {
                devices = model.node?.pairingDevices() ?? []
                try? await Task.sleep(for: .seconds(1))
            }
        }
    }

    private func pair() {
        guard let node = model.node, let t = target, let c = digits else { return }
        busy = true
        error = nil
        Task {
            do {
                let peer = try await node.pairWithCode(peerId: t.id, addrs: t.addrs, code: c)
                model.refreshPeers()
                model.onPaired(peer.name)
                close()
            } catch FerryError.WrongCode {
                error = "That code is wrong. Check the digits and try again."
                text = ""
            } catch FerryError.CodeBurnt {
                error = "Three wrong codes were typed, so that code stopped working. If they weren't all yours, someone "
                    + "nearby tried to pair. Show a new code on \(t.name)."
                text = ""
            } catch {
                logger.error("code pairing failed: \(error, privacy: .public)")
                self.error = "Couldn't pair with \(t.name). Check that it still shows the code and is on this Wi-Fi."
            }
            busy = false
        }
    }
}
