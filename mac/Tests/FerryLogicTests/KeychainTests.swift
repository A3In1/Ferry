import Foundation
import FerryLogic
import Security
import Testing

/// Round trip through the real Keychain under a throwaway service name. A CI machine whose
/// keychain is locked or not interactive skips rather than fails.
@Test func keychainRoundTrip() throws {
    let store = KeychainStore(service: "dev.ferry.tests.\(UUID().uuidString)")
    let key = Data((0..<32).map { UInt8($0 * 7 & 0xff) })
    do {
        #expect(try store.get("identity") == nil)
        try store.put("identity", key)
    } catch let e as KeychainStore.Failure
        where [errSecInteractionNotAllowed, errSecNotAvailable, errSecNoSuchKeychain, errSecAuthFailed].contains(e.status) {
        print("skipping: no usable keychain here (\(e))")
        return
    }
    defer { try? store.delete("identity") }
    #expect(try store.get("identity") == key)
    let other = Data(repeating: 9, count: 32)
    try store.put("identity", other) // replace in place
    #expect(try store.get("identity") == other)
    try store.delete("identity")
    try store.delete("identity") // missing is fine
    #expect(try store.get("identity") == nil)
}
