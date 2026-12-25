import AppKit
import CoreWLAN
import FerryCore
import FerryLogic
import Foundation
import os

/// P5.3: the Mac joins a phone's network for a big transfer when the two share no Wi-Fi.
///
/// A Mac never hosts (macOS doesn't let an app start a network); the phone hosts and the core
/// sends the network name and passphrase inside the encrypted session. Joining replaces the
/// Mac's Wi-Fi, so Ferry asks first (Allow once, Always for this device, Decline), writes a
/// marker with the previous network, and goes back to it when the core says the link is idle,
/// or at the next launch if Ferry stopped while joined.
///
/// The phone's network has no internet and hands out no DNS, so nothing else on the Mac tries
/// to use it; macOS still treats it as the Wi-Fi network while joined.
final class MacDirectLink: FfiDirectLink, @unchecked Sendable {
    private let markerURL: URL
    private let log = Logger(subsystem: "dev.ferry.mac", category: "direct")
    private let lock = NSLock()

    init(dataDir: URL) {
        markerURL = dataDir.appending(path: "direct-wifi.json")
    }

    private var wifi: CWInterface? { CWWiFiClient.shared().interface() }

    /// At launch: Ferry stopped while on a phone's network, so go back to the previous Wi-Fi.
    func restoreAfterCrash() {
        let marker = (try? Data(contentsOf: markerURL)).flatMap(DirectJoin.decode)
        if DirectJoin.needsRestore(marker, current: wifi?.ssid()) {
            log.notice("restoring Wi-Fi after an interrupted direct link")
            restore(marker)
        } else if marker != nil {
            try? FileManager.default.removeItem(at: markerURL)
        }
    }

    func host(ssid: String, passphrase: String, peerPlatform: String) async throws -> FfiHosted {
        throw FerryError.Failed(reason: "a Mac doesn't host a direct link")
    }

    func stopHost() {}

    func allowJoin(peerId: String, peerName: String, bytes: UInt64, purpose: FfiPurpose) async -> Bool {
        // without names the phone's network can't be found, nor the old one again: don't ask in vain
        guard await canSeeWifiNames() else {
            log.notice("no direct link: Ferry has no Location access, so macOS hides Wi-Fi names")
            return false
        }
        let key = DirectJoin.alwaysKey(peer: peerId)
        if UserDefaults.standard.bool(forKey: key) { return true }
        let current = wifi?.ssid()
        let what: String = switch purpose {
        case .files: "files"
        case .screen: "screen"
        case .camera: "camera"
        }
        let p = DirectJoin.prompt(current: current, peer: peerName, bytes: bytes, purpose: what)
        let choice: NSApplication.ModalResponse = await MainActor.run {
            let alert = NSAlert()
            alert.messageText = p.title
            alert.informativeText = p.info
            alert.addButton(withTitle: "Allow Once")
            alert.addButton(withTitle: "Always for This Device")
            alert.addButton(withTitle: "Decline").keyEquivalent = "\u{1b}"
            NSApp.activate()
            return alert.runModal()
        }
        switch choice {
        case .alertFirstButtonReturn: return true
        case .alertSecondButtonReturn:
            UserDefaults.standard.set(true, forKey: key)
            return true
        default: return false
        }
    }

    func join(ssid: String, passphrase: String, channelMhz: UInt32) async throws {
        guard ssid.hasPrefix(DirectJoin.ssidPrefix) else { throw FerryError.Failed(reason: "not a Ferry network") }
        guard let wifi, wifi.powerOn() else { throw FerryError.Failed(reason: "Wi-Fi is off") }
        let marker = DirectJoin.Marker(previous: wifi.ssid(), joined: ssid)
        try DirectJoin.encode(marker).write(to: markerURL, options: .atomic)
        var found: CWNetwork?
        for attempt in 0..<4 {
            if attempt > 0 { try await Task.sleep(for: .seconds(1)) }
            found = (try? wifi.scanForNetworks(withName: ssid))?.first
            if found != nil { break }
        }
        guard let network = found else {
            try? FileManager.default.removeItem(at: markerURL)
            // macOS hides network names from apps without Location access
            log.notice("the phone's network wasn't found")
            throw FerryError.Failed(reason: "the phone's network wasn't found (Ferry may need Location access)")
        }
        do {
            try wifi.associate(to: network, password: passphrase)
            log.notice("joined a direct link")
        } catch {
            restore(marker)
            throw FerryError.Failed(reason: "couldn't join: \(error.localizedDescription)")
        }
    }

    func leave() {
        let marker = (try? Data(contentsOf: markerURL)).flatMap(DirectJoin.decode)
        restore(marker)
    }

    /// Leaves the phone's network and rejoins the previous Wi-Fi (its password comes from the
    /// keychain; if that fails, macOS rejoins a preferred network on its own).
    private func restore(_ marker: DirectJoin.Marker?) {
        lock.lock()
        defer { lock.unlock() }
        guard let wifi else { return }
        if let s = wifi.ssid(), s.hasPrefix(DirectJoin.ssidPrefix) || s == marker?.joined {
            wifi.disassociate()
        }
        if let previous = marker?.previous,
           let network = (try? wifi.scanForNetworks(withName: previous))?.first {
            do { try wifi.associate(to: network, password: nil) } catch {
                log.notice("previous Wi-Fi not rejoined directly; macOS will pick a preferred network")
            }
        }
        try? FileManager.default.removeItem(at: markerURL)
    }
}
