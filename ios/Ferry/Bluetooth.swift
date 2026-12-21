import CoreBluetooth
import FerryCore
import FerryLogic
import Foundation

/// P7.4: the iPhone as Bluetooth central with inverted roles. A backgrounded iPhone can only
/// scan for fixed UUIDs, so computers and Android phones advertise the fixed Ferry service
/// while an iPhone is paired. The iPhone reads its presence characteristic (nonce || tag) to
/// know which paired device it is, then the L2CAP PSM, opens the channel and hands it to the
/// core as a `ble:` bridge.
final class Bluetooth: NSObject, CBCentralManagerDelegate, CBPeripheralDelegate, @unchecked Sendable {
    static let service = CBUUID(string: "F377E501-0000-1000-8000-00805F9B34FB")
    static let presence = CBUUID(string: "F377E502-0000-1000-8000-00805F9B34FB")
    static let psm = CBUUID(string: CBUUIDL2CAPPSMCharacteristicString)

    private let node: FerryNode
    private let queue = DispatchQueue(label: "dev.ferry.bluetooth")
    private var central: CBCentralManager!
    /// Peripherals being looked at or linked, so CoreBluetooth keeps them alive.
    private var peripherals: [UUID: CBPeripheral] = [:]
    private var linked: Set<UUID> = []
    private var pumps: [UUID: StreamPump] = [:]

    init(node: FerryNode) {
        self.node = node
        super.init()
        central = CBCentralManager(delegate: self, queue: queue,
                                   options: [CBCentralManagerOptionRestoreIdentifierKey: "dev.ferry.ios.central"])
    }

    /// Coming forward scans again at once; in the background the scan keeps running (with iOS's
    /// coalesced results), so going back does nothing here.
    func setScanning(_ on: Bool) {
        guard on else { return }
        queue.async { [self] in scan() }
    }

    private func scan() {
        guard central.state == .poweredOn else { return }
        // the fixed UUID works in the background too (iOS coalesces results there)
        central.scanForPeripherals(withServices: [Self.service], options: nil)
    }

    func centralManagerDidUpdateState(_ central: CBCentralManager) {
        if central.state == .poweredOn { scan() }
    }

    func centralManager(_ central: CBCentralManager, willRestoreState dict: [String: Any]) {
        for p in (dict[CBCentralManagerRestoredStatePeripheralsKey] as? [CBPeripheral]) ?? [] {
            peripherals[p.identifier] = p
            p.delegate = self
        }
    }

    func centralManager(_ central: CBCentralManager, didDiscover p: CBPeripheral,
                        advertisementData: [String: Any], rssi RSSI: NSNumber) {
        guard peripherals[p.identifier] == nil, !linked.contains(p.identifier) else { return }
        peripherals[p.identifier] = p
        p.delegate = self
        central.connect(p)
    }

    func centralManager(_ central: CBCentralManager, didConnect p: CBPeripheral) {
        p.discoverServices([Self.service])
    }

    func centralManager(_ central: CBCentralManager, didFailToConnect p: CBPeripheral, error: (any Error)?) {
        peripherals[p.identifier] = nil
    }

    func centralManager(_ central: CBCentralManager, didDisconnectPeripheral p: CBPeripheral, error: (any Error)?) {
        peripherals[p.identifier] = nil
        linked.remove(p.identifier)
        pumps.removeValue(forKey: p.identifier)?.close()
    }

    func peripheral(_ p: CBPeripheral, didDiscoverServices error: (any Error)?) {
        guard let s = p.services?.first(where: { $0.uuid == Self.service }) else { return drop(p) }
        p.discoverCharacteristics([Self.presence, Self.psm], for: s)
    }

    func peripheral(_ p: CBPeripheral, didDiscoverCharacteristicsFor s: CBService, error: (any Error)?) {
        // presence first: only a paired device gets the channel opened
        guard let c = s.characteristics?.first(where: { $0.uuid == Self.presence }) else { return drop(p) }
        p.readValue(for: c)
    }

    func peripheral(_ p: CBPeripheral, didUpdateValueFor c: CBCharacteristic, error: (any Error)?) {
        guard error == nil, let v = c.value else { return drop(p) }
        if c.uuid == Self.presence {
            guard node.matchPresenceChar(value: v) != nil,
                  let psmChar = c.service?.characteristics?.first(where: { $0.uuid == Self.psm })
            else { return drop(p) } // a stranger's Ferry device
            p.readValue(for: psmChar)
        } else if c.uuid == Self.psm, v.count == 2 {
            let psm = CBL2CAPPSM(UInt16(v[0]) | UInt16(v[1]) << 8)
            p.openL2CAPChannel(psm)
        }
    }

    func peripheral(_ p: CBPeripheral, didOpen channel: CBL2CAPChannel?, error: (any Error)?) {
        guard let channel, error == nil else { return drop(p) }
        linked.insert(p.identifier)
        let label = "ble:\(p.identifier.uuidString.prefix(8))"
        let (chunks, input) = AsyncStream.makeStream(of: Data.self)
        let pump = StreamPump(input: channel.inputStream, output: channel.outputStream,
                              onRead: { input.yield($0) }, onClose: { input.finish() })
        pumps[p.identifier] = pump
        let sink = Sink(pump: pump, channel: channel)
        let node = node
        Task {
            let bridge = await node.openStreamBridge(label: label, sink: sink)
            for await chunk in chunks {
                do { try await bridge.push(data: chunk) } catch { break }
            }
            await bridge.finish()
            pump.close()
        }
    }

    private func drop(_ p: CBPeripheral) {
        central.cancelPeripheralConnection(p)
        peripherals[p.identifier] = nil
    }
}

private final class Sink: ByteSink, @unchecked Sendable {
    let pump: StreamPump
    let channel: CBL2CAPChannel // holding it keeps the channel open
    init(pump: StreamPump, channel: CBL2CAPChannel) {
        self.pump = pump
        self.channel = channel
    }
    func write(data: Data) -> Bool { pump.write(data) }
    func finish() { pump.close() }
}
