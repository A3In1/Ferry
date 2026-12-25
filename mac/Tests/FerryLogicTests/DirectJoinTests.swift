import FerryLogic
import Foundation
import Testing

@Test func directJoinPrompt() {
    let p = DirectJoin.prompt(current: "Home", peer: "Pixel", bytes: 2_100_000_000, purpose: "files")
    #expect(p.title.hasPrefix("Your Mac will leave “Home” to transfer "))
    #expect(p.title.hasSuffix(" with Pixel"))
    #expect(p.info.contains("goes back to “Home”"))
    let s = DirectJoin.prompt(current: nil, peer: "Pixel", bytes: 0, purpose: "screen")
    #expect(s.title == "Your Mac will leave its Wi-Fi for a faster screen link with Pixel")
    let c = DirectJoin.prompt(current: "Office", peer: "Pixel", bytes: 0, purpose: "camera")
    #expect(c.title == "Your Mac will leave “Office” to use Pixel as a camera")
}

@Test func directJoinMarker() {
    let m = DirectJoin.Marker(previous: "Home", joined: "DIRECT-Fy-a1b2c3")
    #expect(DirectJoin.decode(DirectJoin.encode(m)) == m)
    #expect(DirectJoin.decode(Data("junk".utf8)) == nil)
    // crashed while joined: restore
    #expect(DirectJoin.needsRestore(m, current: "DIRECT-Fy-a1b2c3"))
    #expect(DirectJoin.needsRestore(m, current: nil))
    // the Mac already went back (or elsewhere) on its own: leave it
    #expect(!DirectJoin.needsRestore(m, current: "Home"))
    #expect(!DirectJoin.needsRestore(m, current: "Cafe"))
    #expect(!DirectJoin.needsRestore(nil, current: "DIRECT-Fy-a1b2c3"))
}
