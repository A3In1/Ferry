import CoreWLAN
import FerryCore
import Foundation
import Network

/// P1 (T6): tells the core about every network change, so iroh rebinds without reconnecting and
/// each paired phone gets our new LinkInfo (or a fresh handshake with our new addresses).
/// The first path report at launch is skipped: nothing changed yet.
final class NetworkWatch: @unchecked Sendable {
    private let node: FerryNode
    private let monitor = NWPathMonitor()
    private let queue = DispatchQueue(label: "dev.ferry.network")
    // touched only on `queue`
    private var started = false
    private var pending: DispatchWorkItem?

    init(node: FerryNode) {
        self.node = node
        monitor.pathUpdateHandler = { [weak self] _ in self?.changed() }
        monitor.start(queue: queue)
    }

    deinit { monitor.cancel() }

    private func changed() {
        guard started else {
            started = true
            return
        }
        pending?.cancel()
        let node = node
        let work = DispatchWorkItem {
            let link = NetworkWatch.link()
            Task { await node.networkChanged(link: link) }
        }
        pending = work
        // Interfaces report in bursts while a network comes up; let addresses settle first.
        queue.asyncAfter(deadline: .now() + 2, execute: work)
    }

    /// The Mac's Wi-Fi band and BSSID. macOS gives the BSSID only with Location access (asked for
    /// by Share Wi-Fi); without it the network tag stays empty and phones just don't learn
    /// "same access point".
    static func link() -> FfiLinkInfo {
        var radios: [String] = []
        var bssid: String?
        var canJoin = false
        if let wifi = CWWiFiClient.shared().interface(), wifi.powerOn() {
            canJoin = true // P5: joins a phone's network; a Mac never hosts
            switch wifi.wlanChannel()?.channelBand {
            case .band2GHz: radios.append("wifi_2g")
            case .band5GHz: radios.append("wifi_5g")
            case .band6GHz: radios.append("wifi_6g")
            default: break
            }
            bssid = wifi.bssid()
        }
        return FfiLinkInfo(radios: radios, bssid: bssid, channelsMhz: [], canHost: false, canJoin: canJoin)
    }
}
