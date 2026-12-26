import AppKit
import FerryCore

/// The phone as a remote for this Mac: with **Use as a Remote** allowed for a phone, its touchpad,
/// keyboard, slide and media buttons move this Mac's pointer and type here (FSP2, the same path and
/// the same Control-Option-Escape as another computer), and it can run the Shortcuts in the
/// Shortcuts folder named “Ferry”. Both are off for every phone until allowed in its menu.
extension AppModel {
    static let shortcutsFolder = "Ferry"

    var commandPeers: [String] {
        get { UserDefaults.standard.stringArray(forKey: "commandPeers") ?? [] }
        set { UserDefaults.standard.set(newValue, forKey: "commandPeers") }
    }

    func allowsRemote(_ peer: String) -> Bool { allowsRemoteInput(peer) && commandPeers.contains(peer) }

    /// Menu toggle for a phone: mouse and keyboard, and the “Ferry” Shortcuts.
    func setPhoneRemote(_ allowed: Bool, peer: FfiPeer) {
        if allowed {
            guard confirm("Let \(peer.name) control this Mac?",
                          "It can move the pointer, click, type, and run the Shortcuts in the Shortcuts folder named “Ferry”. "
                              + "A notification shows while it does, and Control-Option-Escape stops it.", "Allow") else { return }
        }
        setRemoteInput(allowed, peer: peer.id)
        var p = commandPeers.filter { $0 != peer.id }
        if allowed { p.append(peer.id) }
        commandPeers = p
        onChange()
    }

    /// The Shortcuts in the “Ferry” folder; their names are their ids.
    private func ferryShortcuts() async -> [String] {
        let r = await runShortcuts(["list", "--folder-name", Self.shortcutsFolder])
        return r.ok ? r.out.split(separator: "\n").map(String.init).filter { !$0.isEmpty } : []
    }

    func answerCommandList(_ peer: String) {
        Task {
            let allowed = commandPeers.contains(peer)
            let names = allowed ? await ferryShortcuts() : []
            let note = !allowed ? "Allow this phone as a remote in Ferry on the Mac, under Mouse and Keyboard."
                : names.isEmpty ? "Put Shortcuts in a folder named “Ferry” in the Shortcuts app on the Mac." : ""
            broadcast(.commandList(commands: names.map { FfiSavedCommand(id: $0, name: $0) }, note: note), to: [peer])
        }
    }

    func runPhoneCommand(_ id: String, from peer: String) {
        Task {
            // Only a Shortcut in the Ferry folder, by its exact name, and only for an allowed phone.
            guard commandPeers.contains(peer), await ferryShortcuts().contains(id) else {
                return broadcast(.commandResult(id: id, ok: false, detail: "Not allowed on the Mac"), to: [peer])
            }
            let r = await runShortcuts(["run", id])
            broadcast(.commandResult(id: id, ok: r.ok, detail: r.ok ? "" : "The Shortcut failed"), to: [peer])
            if r.ok { notify("\(peerName(peer) ?? "Your phone") ran “\(id)”", "From the Shortcuts folder “Ferry”.") { $0.threadIdentifier = "remote" } }
        }
    }
}

private func runShortcuts(_ args: [String]) async -> (ok: Bool, out: String) {
    await Task.detached {
        let p = Process()
        p.executableURL = URL(filePath: "/usr/bin/shortcuts")
        p.arguments = args
        let pipe = Pipe()
        p.standardOutput = pipe
        p.standardError = FileHandle.nullDevice
        do { try p.run() } catch { return (false, "") }
        let data = pipe.fileHandleForReading.readDataToEndOfFile()
        p.waitUntilExit()
        return (p.terminationStatus == 0, String(decoding: data, as: UTF8.self))
    }.value
}
