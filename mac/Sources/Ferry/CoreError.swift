import FerryCore

/// `"\(error)"` in alerts and windows reads as plain words, not `Failed(reason: "…")`.
extension FerryError: CustomStringConvertible {
    public var description: String {
        switch self {
        case .Failed(let reason): reason
        case .Cancelled(let byPeer): byPeer ? "cancelled on the other device" : "cancelled"
        case .WrongCode: "wrong code: check the code on the other device and type it again"
        case .CodeBurnt: "that code no longer works after three wrong tries; show a new code on the other device"
        }
    }
}
