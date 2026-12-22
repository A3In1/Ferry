import Foundation

/// A `ferry://focus` link: the user's Shortcuts Focus automation opens one to set the phone's
/// Do Not Disturb. Any web page or app can open a `ferry://` link too, so the link carries a
/// random key made on this Mac (shown in Set Up Focus Sync), and a link without it does nothing.
public func isFocusURL(_ url: URL) -> Bool {
    url.scheme == "ferry" && url.host == "focus"
}

/// The Do Not Disturb state in `ferry://focus?on=1&k=<key>` (or `on=0`); nil for any other URL,
/// or when `k` isn't this Mac's `key`.
public func focusState(from url: URL, key: String) -> Bool? {
    guard isFocusURL(url), key.count >= 16,
          let items = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems,
          let k = items.first(where: { $0.name == "k" })?.value, sameKey(k, key),
          let on = items.first(where: { $0.name == "on" })?.value
    else { return nil }
    switch on.lowercased() {
    case "1", "true", "on": return true
    case "0", "false", "off": return false
    default: return nil
    }
}

/// The link for the Shortcuts automation.
public func focusURL(on: Bool, key: String) -> String {
    "ferry://focus?on=\(on ? 1 : 0)&k=\(key)"
}

/// A new random key: 128 bits, hex.
public func newFocusKey() -> String {
    var g = SystemRandomNumberGenerator()
    return (0..<16).map { _ in String(format: "%02x", UInt8.random(in: .min ... .max, using: &g)) }.joined()
}

/// Compares without stopping at the first difference.
private func sameKey(_ a: String, _ b: String) -> Bool {
    let (x, y) = (Array(a.utf8), Array(b.utf8))
    guard x.count == y.count else { return false }
    return zip(x, y).reduce(0) { $0 | ($1.0 ^ $1.1) } == 0
}
