import FerryCore
import Foundation
import NetworkExtension

/// P7.5: the iPhone joins a computer's or Android phone's network for a big transfer
/// (an iPhone never hosts). NEHotspotConfiguration with joinOnce: iOS drops the network when
/// Ferry leaves the foreground and goes back to the usual Wi-Fi by itself.
final class PhoneDirectLink: FfiDirectLink, @unchecked Sendable {
    private let model: AppModel
    private var joined: String?
    private let lock = NSLock()

    init(model: AppModel) { self.model = model }

    func host(ssid: String, passphrase: String, peerPlatform: String) async throws -> FfiHosted {
        throw FerryError.Failed(reason: "an iPhone doesn't host a direct link")
    }

    func stopHost() {}

    func allowJoin(peerId: String, peerName: String, bytes: UInt64, purpose: FfiPurpose) async -> Bool {
        let size = ByteCountFormatter.string(fromByteCount: Int64(clamping: bytes), countStyle: .file)
        let what = bytes > 0 ? "to receive \(size) from \(peerName)" : "for a faster link with \(peerName)"
        return await model.ask(title: "Connect directly to \(peerName)?",
                               message: "Your iPhone joins \(peerName)'s Wi-Fi \(what), then goes back to your usual Wi-Fi.",
                               yes: "Join")
    }

    func join(ssid: String, passphrase: String, channelMhz: UInt32) async throws {
        guard ssid.hasPrefix("DIRECT-Fy-") else { throw FerryError.Failed(reason: "not a Ferry network") }
        let config = NEHotspotConfiguration(ssid: ssid, passphrase: passphrase, isWEP: false)
        config.joinOnce = true
        do {
            try await NEHotspotConfigurationManager.shared.apply(config)
        } catch let e as NSError where e.domain == NEHotspotConfigurationErrorDomain
            && e.code == NEHotspotConfigurationError.alreadyAssociated.rawValue {
            // already on it
        } catch {
            throw FerryError.Failed(reason: "couldn't join: \(error.localizedDescription)")
        }
        lock.withLock { joined = ssid }
    }

    func leave() {
        let ssid = lock.withLock { () -> String? in
            defer { joined = nil }
            return joined
        }
        if let ssid { NEHotspotConfigurationManager.shared.removeConfiguration(forSSID: ssid) }
    }
}
