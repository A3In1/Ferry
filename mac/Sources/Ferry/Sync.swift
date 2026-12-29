import AppKit
import FerryCore
import Security
import FerryLogic
import UserNotifications

/// Phase 2 "everyday sync": phone notifications, clipboard, now playing, battery, ring, links.
extension AppModel {
    static let syncClipboardKey = "syncClipboard"

    var syncClipboard: Bool {
        get { UserDefaults.standard.bool(forKey: Self.syncClipboardKey) } // default off
        set {
            UserDefaults.standard.set(newValue, forKey: Self.syncClipboardKey)
            updateClipboardPoll()
        }
    }

    /// Starts or stops the poll to match `syncClipboard`. Turning it on only picks up changes made from then on.
    func updateClipboardPoll() {
        guard syncClipboard != (clipboardPoll != nil) else { return }
        clipboardPoll?.cancel()
        clipboardPoll = nil
        guard syncClipboard else { return }
        seenClipboardChange = NSPasteboard.general.changeCount
        clipboardPoll = Task { while (try? await Task.sleep(for: .seconds(1), tolerance: .milliseconds(500))) != nil { pollClipboard() } }
    }

    // MARK: incoming (via Bridge.onEvent)

    func handle(_ event: FfiEvent, from peer: String) {
        lastHeard[peer] = .now
        stoppedPhones.remove(peer)
        switch event {
        case let .notification(key, appName, package, title, text, buttons):
            postPhoneNotification(peer: peer, key: key, app: appName, package: package, title: title, text: text, buttons: buttons)
        case let .notificationRemoved(key):
            guard canNotify else { return }
            UNUserNotificationCenter.current().removeDeliveredNotifications(withIdentifiers: [phoneID(peer, key)])
        case let .clipboard(text):
            putClipboard(text: text, png: nil, sensitive: false, expireS: 0)
        case let .clipboardItem(_, reps, sensitive, expireS):
            let text = reps.first { $0.mime.hasPrefix("text/plain") }.flatMap { String(data: $0.data, encoding: .utf8) }
            let png = reps.first { $0.mime == "image/png" }?.data
            guard text != nil || png != nil else { return }
            putClipboard(text: text, png: png, sensitive: sensitive, expireS: expireS)
        case let .code(code, sender, _, expireS):
            offerCode(code, sender: sender, expireS: expireS, peer: peer) // Messages.swift
        case let .nowPlaying(active, appName, title, artist, playing):
            nowPlaying[peer] = active ? NowPlaying(title: title, artist: artist, app: appName, playing: playing) : nil
            onChange()
        case let .battery(percent, charging):
            battery[peer] = (percent, charging)
            onChange()
        case let .link(url):
            guard let url = webURL(url) else { return logger.notice("ignored non-web link from phone: \(url)") }
            // Offered, not opened: a paired device mustn't open pages here while nobody is looking.
            let who = peerName(peer) ?? "your phone"
            if canNotify {
                notify("Link from \(who)", "Click to open \(url.absoluteString)", id: Notifications.linkPrefix + UUID().uuidString) {
                    $0.threadIdentifier = "link"
                    $0.userInfo = [Notifications.urlKey: url.absoluteString]
                }
            } else if confirm("Open a link from \(who)?", url.absoluteString, "Open") {
                NSWorkspace.shared.open(url)
            }
        case .smsThreads, .smsMessages, .smsNew, .smsRead, .call, .callLog:
            handleTexts(event, from: peer) // Messages.swift
        case let .fsList(path, entries, error):
            handleFiles(path: path, entries: entries, error: error, from: peer) // Files.swift
        case let .hotspotDetails(ssid, password):
            guard self.peer(peer)?.platform == "android" else { return } // only Android phones share one
            phoneHotspot?.received(ssid: ssid, password: password, from: peer, name: peerName(peer) ?? "Your phone")
            onChange()
        case let .captureResult(id, ok, detail):
            captureResult(id: id, ok: ok, detail: detail)
        case let .dnd(on):
            phoneDndChanged(on, peer: peer) // WifiFocus.swift
        case let .phoneRunning(running):
            logger.notice("phone \(running ? "running" : "stopped", privacy: .public) Ferry")
            if !running {
                stoppedPhones.insert(peer)
                lastHeard[peer] = nil
                battery[peer] = nil
                nowPlaying[peer] = nil
                activeCalls[peer] = nil
            } else if messageWindows[peer] != nil {
                refreshTexts(peer) // it may have changed while Ferry was stopped
            }
            onChange()
        case .commandListRequest:
            answerCommandList(peer) // PhoneRemote.swift
        case let .runCommand(id):
            runPhoneCommand(id, from: peer)
        case .notificationAction, .mediaCommand, .ring, .smsThreadsRequest, .smsMessagesRequest, .smsSend, .smsMarkRead, .callCommand,
             .callLogRequest, .fsListRequest, .fsGet, .wifiNetwork, .callDial, .phoneLinkState, .migrateReport, .commandList, .commandResult,
             .hotspotRequest, .photoListRequest, .photoList, .photoGet, .captureRequest,
             .unlockEnroll, .unlockRequest, .unlockAnswer: // unlocking: Linux lock screens only for now
            break // computer → phone, phone → phone, or only asked for on Windows and Linux (photoList)
        }
    }

    // MARK: outgoing

    /// Sends to `peerIds` (default: every paired phone) off the main actor. `failure` set = the user asked
    /// for it, so failures get an alert opening with that sentence ("The message wasn't sent."); nil =
    /// background sync, failures are only logged.
    func broadcast(_ event: FfiEvent, to peerIds: [String]? = nil, failure: String? = nil) {
        Task {
            await ready() // Services can launch us
            refreshPeers()
            guard let node else {
                if failure != nil { showNotRunning() }
                return
            }
            let targets = peerIds ?? peers.map(\.id)
            if targets.isEmpty, failure != nil {
                showAlert("No phone paired", "Open Ferry from the menu bar and choose Add a Device first.")
            }
            let named = targets.map { ($0, peerName($0) ?? "phone") }
            // A send to an unreachable phone takes ~10 s to fail; keep it off the main actor.
            Task.detached {
                let errors: [String] = await withTaskGroup(of: String?.self) { group in
                    for (id, name) in named {
                        group.addTask {
                            do { try await node.sendEvent(peerId: id, event: event); return nil } catch {
                                logger.error("sending (\(failure ?? "sync", privacy: .public)) to \(name) failed: \(error, privacy: .public)")
                                return name
                            }
                        }
                    }
                    return await group.reduce(into: [String]()) { if let e = $1 { $0.append(e) } }
                }
                // Alert only if nothing got through: another paired phone being offline is normal.
                if let failure, !errors.isEmpty, errors.count == named.count {
                    let one = errors.count == 1
                    let hint = one ? await self.reachHint(errors[0]) : "Make sure your phones are nearby and running Ferry, then try again."
                    await self.showAlert(one ? "Couldn't reach \(errors[0])" : "Couldn't reach your phones", "\(failure) \(hint)")
                }
            }
        }
    }

    /// Services "Send link to phone" and the menu's "Send Clipboard": a lone web URL goes as a
    /// link (the phone opens it), anything else as clipboard text. `peers` nil = every paired phone.
    func sendText(_ text: String?, to peers: [String]? = nil, sensitive: Bool = false) {
        guard let text, !text.isEmpty else { showAlert("Nothing to send", "Select or copy some text first."); return }
        if let url = webURL(text) { return broadcast(.link(url: url.absoluteString), to: peers, failure: "The link wasn't sent.") }
        guard text.utf8.count <= clipboardLimit else {
            showAlert("The text is too long", "Ferry can send up to 1 MB of text at a time.")
            return
        }
        broadcast(clipboardItem(text, sensitive: sensitive), to: peers, failure: "The text wasn't sent.")
    }

    /// The user's own Send Clipboard: a password manager's item goes too, marked sensitive (the phone
    /// hides it from its clipboard preview and clears it after 60 s). Automatic sync never sends those.
    func sendClipboard(to peer: String) {
        let pb = NSPasteboard.general
        let secret = !Set((pb.types ?? []).map(\.rawValue)).isDisjoint(with: secretPasteboardTypes)
        sendText(pb.string(forType: .string), to: [peer], sensitive: secret)
    }

    /// P8.3: one copy as text; sensitive ones expire on the other side after 60 s.
    func clipboardItem(_ text: String, sensitive: Bool) -> FfiEvent {
        var id = Data(count: 16)
        id.withUnsafeMutableBytes { _ = SecRandomCopyBytes(kSecRandomDefault, 16, $0.baseAddress!) }
        return .clipboardItem(id: id, reps: [FfiClipRep(mime: "text/plain;charset=utf-8", data: Data(text.utf8))],
                              sensitive: sensitive, expireS: sensitive ? sensitiveExpiry : 0)
    }

    /// Puts what a device sent on the clipboard. Sensitive items carry the concealed type, so clipboard
    /// managers skip them, and both kinds clear after `expireS` if nothing was copied since.
    func putClipboard(text: String?, png: Data?, sensitive: Bool, expireS: UInt32) {
        let pb = NSPasteboard.general
        pb.clearContents()
        if let text { pb.setString(text, forType: .string) }
        if let png { pb.setData(png, forType: .png) }
        if sensitive { pb.setData(Data(), forType: NSPasteboard.PasteboardType(concealedPasteboardType)) }
        let change = pb.changeCount
        seenClipboardChange = change // our own write: don't send it back
        // A sensitive item always clears within sensitiveExpiry, whatever the sender asked.
        let wait = sensitive ? min(expireS == 0 ? sensitiveExpiry : expireS, sensitiveExpiry) : expireS
        guard wait > 0 else { return }
        Task {
            try? await Task.sleep(for: .seconds(Int(wait)))
            if NSPasteboard.general.changeCount == change { NSPasteboard.general.clearContents() }
        }
    }

    /// The clipboard has text (checks types only, so it never triggers the paste-privacy prompt).
    var clipboardHasText: Bool { NSPasteboard.general.types?.contains(.string) == true }

    /// Every 1 s while syncing. Reading changeCount/types never triggers the macOS 15.4+ pasteboard-privacy alert;
    /// reading the string does (once, then System Settings → Privacy & Security → Paste from Other Apps).
    func pollClipboard() {
        let pb = NSPasteboard.general
        let change = pb.changeCount
        guard change != seenClipboardChange else { return }
        seenClipboardChange = change
        guard syncClipboard, !peers.isEmpty else { return }
        if #available(macOS 15.4, *), pb.accessBehavior == .alwaysDeny { return }
        let types = Set((pb.types ?? []).map(\.rawValue))
        guard types.isDisjoint(with: secretPasteboardTypes), // password managers
              let text = pb.string(forType: .string), !text.isEmpty, text.utf8.count <= clipboardLimit
        else { return }
        for peer in peers.map(\.id) {
            if clipboardSending.contains(peer) { clipboardNext[peer] = text } else { pushClipboard(text, to: peer) }
        }
    }

    /// One synced copy in flight per phone: copies made meanwhile collapse into the newest, sent
    /// when this one is done. An unreachable phone takes ~10 s to fail, so they'd otherwise pile up
    /// (and could land out of order once it's back).
    private func pushClipboard(_ text: String, to peer: String) {
        clipboardSending.insert(peer)
        Task {
            await ready()
            if let node {
                let event = self.clipboardItem(text, sensitive: false)
                do { try await Task.detached { try await node.sendEvent(peerId: peer, event: event) }.value } catch {
                    logger.error("clipboard sync to \(self.peerName(peer) ?? "phone") failed: \(error, privacy: .public)")
                }
            }
            clipboardSending.remove(peer)
            if let next = clipboardNext.removeValue(forKey: peer) { pushClipboard(next, to: peer) }
        }
    }

    /// True when the user denied pasteboard access to Ferry (sync can't read anything).
    var clipboardDenied: Bool {
        if #available(macOS 15.4, *) { return NSPasteboard.general.accessBehavior == .alwaysDeny }
        return false
    }

    func media(_ cmd: FfiMediaCmd, peer: String) {
        broadcast(.mediaCommand(cmd: cmd), to: [peer])
    }

    func ring(_ start: Bool, peer: String) {
        broadcast(.ring(start: start), to: [peer], failure: start ? "The phone didn't ring." : "The phone didn't stop ringing.")
    }

    // MARK: phone notifications

    private func phoneID(_ peer: String, _ key: String) -> String { "\(Notifications.phonePrefix)\(peer)|\(key)" }

    private func postPhoneNotification(
        peer: String, key: String, app: String, package: String, title: String, text: String, buttons: [FfiNotifButton]
    ) {
        guard canNotify else { return }
        let category = category(for: buttons)
        // Title: who/what; subtitle: the app (and phone, with several). Grouped per phone and app.
        let phone = peers.count > 1 ? peerName(peer) : nil
        notify(title.isEmpty ? app : title, text, id: phoneID(peer, key), waitForCategories: true) {
            $0.subtitle = [title.isEmpty ? nil : app, phone].compactMap(\.self).joined(separator: " · ")
            $0.threadIdentifier = "n|\(peer)|\(package)"
            $0.categoryIdentifier = category
            $0.userInfo = [Notifications.peerKey: peer, Notifications.keyKey: key]
        }
    }

    /// One category per distinct button set; `.customDismissAction` so a dismiss here dismisses on the phone.
    private var maxNotificationCategories: Int { 200 }

    private func category(for buttons: [FfiNotifButton]) -> String {
        let id = categoryID(buttons.map { ($0.id, $0.title, $0.reply) })
        if categories[id] == nil {
            let actions = buttons.map { b -> UNNotificationAction in
                let aid = Notifications.buttonPrefix + b.id
                return b.reply
                    ? UNTextInputNotificationAction(identifier: aid, title: b.title, textInputButtonTitle: "Send", textInputPlaceholder: b.title)
                    : UNNotificationAction(identifier: aid, title: b.title)
            }
            // A handful of button sets per app; a phone sending endless new ones mustn't grow this
            // (and the set registered with macOS) without limit.
            if categories.count >= maxNotificationCategories { categories.removeAll() }
            categories[id] = UNNotificationCategory(identifier: id, actions: actions, intentIdentifiers: [], options: [.customDismissAction])
            registerCategories()
        }
        return id
    }

    /// setNotificationCategories replaces the whole set, so always pass the union.
    func registerCategories() {
        guard canNotify else { return }
        let received = UNNotificationCategory(
            identifier: Notifications.received,
            actions: [UNNotificationAction(identifier: Notifications.showAction, title: "Show in Finder")],
            intentIdentifiers: []
        )
        UNUserNotificationCenter.current().setNotificationCategories(Set(categories.values).union([received] + textCategories))
    }

    /// From the notification delegate: button, reply or dismiss on a phone notification.
    func phoneNotificationResponse(peer: String, key: String, action: String, reply: String) {
        if action == UNNotificationDismissActionIdentifier {
            broadcast(.notificationAction(key: key, buttonId: "", replyText: "", dismiss: true), to: [peer])
        } else if action.hasPrefix(Notifications.buttonPrefix) {
            let button = String(action.dropFirst(Notifications.buttonPrefix.count))
            broadcast(.notificationAction(key: key, buttonId: button, replyText: reply, dismiss: false), to: [peer],
                      failure: reply.isEmpty ? "The action wasn't sent to the phone." : "Your reply wasn't sent.")
        } // body click: nothing to do on the phone
    }
}
