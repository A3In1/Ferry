import CoreWLAN
import FerryCore
import FerryLogic
import Foundation
import Network

/// Instant hotspot on the Mac: an Android phone shared its hotspot with this Mac (kept in the
/// Keychain only), and when the Mac has no network the phone is asked to turn it on (Android
/// lets no app do that itself, so the phone shows a one-tap notification) and the Mac joins it.
/// When to ask and when to try joining is the core's `HotspotWatch`, the same rules as Windows
/// and Linux.
@MainActor
final class PhoneHotspot {
    private let node: FerryNode
    private let keychain = KeychainStore(service: "dev.ferry.hotspot")
    private let watch = HotspotWatch()
    private let monitor = NWPathMonitor()
    private var online = true
    private var timer: Timer?
    private var joining = false
    private let started = Date()
    /// Phones that shared their hotspot with this Mac.
    private(set) var phones: Set<String> = []
    /// The phone the person picked, if any.
    private var picked: String?
    /// The network we joined (so Leave knows what to leave).
    private(set) var joinedSSID: String?
    weak var model: AppModel?

    struct Details: Codable { let ssid: String; let password: String }

    init(node: FerryNode, peers: [String]) {
        self.node = node
        phones = Set(peers.filter { (try? keychain.get($0)) != nil })
        monitor.pathUpdateHandler = { [weak self] path in
            let up = path.status == .satisfied
            Task { @MainActor in self?.online = up }
        }
        monitor.start(queue: DispatchQueue(label: "dev.ferry.hotspot"))
        timer = Timer.scheduledTimer(withTimeInterval: 5, repeats: true) { [weak self] _ in
            Task { @MainActor in self?.tick() }
        }
    }

    deinit { monitor.cancel() }

    /// The person's switch "Join Phone Hotspot When Offline" (off until turned on).
    var automatic: Bool {
        get { UserDefaults.standard.bool(forKey: "instantHotspot") }
        set { UserDefaults.standard.set(newValue, forKey: "instantHotspot") }
    }

    private var nowMs: UInt64 { UInt64(max(0, Date().timeIntervalSince(started)) * 1000) }

    /// A phone shared its hotspot (or stopped sharing it: an empty name).
    func received(ssid: String, password: String, from peer: String, name: String) {
        if ssid.isEmpty {
            try? keychain.delete(peer)
            phones.remove(peer)
            return
        }
        guard hotspotDetailsProblem(ssid: ssid, password: password) == nil,
              let data = try? JSONEncoder().encode(Details(ssid: ssid, password: password)) else { return }
        let had = phones.contains(peer)
        do { try keychain.put(peer, data) } catch {
            logger.notice("hotspot not kept: \(error, privacy: .public)")
            return
        }
        phones.insert(peer)
        if !had {
            model?.notify("\(name) shared its hotspot", "Choose Use Phone Hotspot in Ferry when there's no internet here.")
        }
    }

    func forget(_ peer: String) {
        try? keychain.delete(peer)
        phones.remove(peer)
    }

    private func details(_ peer: String) -> Details? {
        (try? keychain.get(peer)).flatMap { $0 }.flatMap { try? JSONDecoder().decode(Details.self, from: $0) }
    }

    /// Menu: Use Phone Hotspot.
    func useNow(_ peer: String) {
        picked = peer
        watch.useNow(nowMs: nowMs)
        tick()
    }

    /// Menu: Leave Phone Hotspot. The Mac goes back to a preferred network on its own.
    func leave() {
        watch.leftByHand()
        if let wifi = CWWiFiClient.shared().interface(), let ssid = joinedSSID, wifi.ssid() == ssid {
            wifi.disassociate()
        }
        joinedSSID = nil
        model?.onChange()
    }

    var trying: Bool { watch.trying(nowMs: nowMs) }

    private func tick() {
        guard let peer = picked.flatMap({ phones.contains($0) ? $0 : nil }) ?? phones.sorted().first else { return }
        let reachable = node.peerSession(peerId: peer) != nil
        let step = watch.tick(online: online, phoneReachable: reachable, hasDetails: true, automatic: automatic, nowMs: nowMs)
        let name = model?.peerName(peer) ?? "your phone"
        switch step {
        case .nothing:
            break
        case let .askPhone(automatic):
            let node = node
            Task {
                do {
                    try await node.sendEvent(peerId: peer, event: .hotspotRequest(automatic: automatic))
                    model?.notify("No internet here", "Asked \(name) to turn on its hotspot. Ferry joins it once it's on.")
                } catch {
                    logger.notice("hotspot request: \(error, privacy: .public)")
                }
            }
        case .tryJoin:
            guard !joining, let d = details(peer) else { return }
            joining = true
            Task.detached {
                let ok = Self.join(d)
                await MainActor.run {
                    self.joining = false
                    if ok {
                        self.joinedSSID = d.ssid
                        self.model?.notify("Joined \(name)'s hotspot", "Choose Leave Hotspot in Ferry to go back to your usual Wi-Fi.")
                        self.model?.onChange()
                    }
                }
            }
        }
    }

    /// Scans for the phone's network and joins it. macOS hides network names from apps
    /// without Location access, so the scan may find nothing; the person then joins from the
    /// Wi-Fi menu (the notification says the hotspot is on).
    nonisolated private static func join(_ d: Details) -> Bool {
        // never an open network (details kept before those were refused): anyone could use its name
        guard hotspotDetailsProblem(ssid: d.ssid, password: d.password) == nil else { return false }
        guard let wifi = CWWiFiClient.shared().interface(), wifi.powerOn() else { return false }
        guard let network = (try? wifi.scanForNetworks(withName: d.ssid))?.first else { return false }
        do {
            try wifi.associate(to: network, password: d.password)
            return true
        } catch {
            return false
        }
    }
}
