import Foundation
import Security

/// The core's key store on the Mac (S3, T20): one generic-password item per entry in the
/// Keychain, `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly` and never synced to iCloud.
/// Prefers the data-protection keychain; a build without the keychain entitlement (a local
/// `swift run`) falls back to the login keychain, which still never writes key bytes to a
/// file of Ferry's.
public final class KeychainStore: @unchecked Sendable {
    public struct Failure: Error, CustomStringConvertible {
        public let status: OSStatus
        public let op: String
        public var description: String {
            let msg = SecCopyErrorMessageString(status, nil) as String? ?? "error"
            return "Keychain \(op): \(msg) (\(status))"
        }
    }

    private let service: String
    private let lock = NSLock()
    /// nil until the first call decides it.
    private var dataProtection: Bool?

    /// `service` groups Ferry's items; tests use their own.
    public init(service: String = "dev.ferry.keys") {
        self.service = service
    }

    public func get(_ name: String) throws -> Data? {
        var q = base(name)
        q[kSecReturnData as String] = true
        q[kSecMatchLimit as String] = kSecMatchLimitOne
        var out: CFTypeRef?
        let s = SecItemCopyMatching(q as CFDictionary, &out)
        switch s {
        case errSecSuccess: return out as? Data
        case errSecItemNotFound: return nil
        default: throw Failure(status: s, op: "read \(name)")
        }
    }

    public func put(_ name: String, _ value: Data) throws {
        let q = base(name)
        let update: [String: Any] = [kSecValueData as String: value]
        var s = SecItemUpdate(q as CFDictionary, update as CFDictionary)
        if s == errSecItemNotFound {
            var add = q
            add[kSecValueData as String] = value
            add[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
            add[kSecAttrLabel as String] = "Ferry key (\(name))"
            s = SecItemAdd(add as CFDictionary, nil)
        }
        guard s == errSecSuccess else { throw Failure(status: s, op: "save \(name)") }
    }

    public func delete(_ name: String) throws {
        let s = SecItemDelete(base(name) as CFDictionary)
        guard s == errSecSuccess || s == errSecItemNotFound else { throw Failure(status: s, op: "delete \(name)") }
    }

    private func base(_ name: String) -> [String: Any] {
        var q: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: name,
            kSecAttrSynchronizable as String: false,
        ]
        if usesDataProtection() { q[kSecUseDataProtectionKeychain as String] = true }
        return q
    }

    /// The data-protection keychain needs a signed app with a keychain entitlement.
    private func usesDataProtection() -> Bool {
        lock.lock()
        defer { lock.unlock() }
        if let d = dataProtection { return d }
        // Reads can succeed without the entitlement (and find nothing), so probe with a write.
        let probe: [String: Any] = [
            kSecClass as String: kSecClassGenericPassword,
            kSecAttrService as String: service,
            kSecAttrAccount as String: "probe",
            kSecAttrSynchronizable as String: false,
            kSecUseDataProtectionKeychain as String: true,
        ]
        var add = probe
        add[kSecValueData as String] = Data([0])
        add[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
        let s = SecItemAdd(add as CFDictionary, nil)
        if s == errSecSuccess { SecItemDelete(probe as CFDictionary) }
        let ok = s != errSecMissingEntitlement
        dataProtection = ok
        return ok
    }
}
