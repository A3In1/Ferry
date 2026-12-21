import FerryLogic
import Foundation
import Testing

@Test func phoneQueue() throws {
    var q = PhoneQueue()
    let t0 = Date(timeIntervalSince1970: 1_000_000)
    let a = QueuedSend(peerId: "mac", peerName: "Mac", files: ["a.jpg"], created: t0)
    let b = QueuedSend(peerId: "mac", peerName: "Mac", files: ["b.jpg"], created: t0.addingTimeInterval(-60))
    let c = QueuedSend(peerId: "pc", peerName: "PC", link: "https://ferry.dev", created: t0)
    q.add(a); q.add(b); q.add(c)
    #expect(q.pending(for: "mac").map(\.files) == [["b.jpg"], ["a.jpg"]])
    q.remove(b.id)
    #expect(q.pending(for: "mac") == [a])
    #expect(q.pending(for: "pc").first?.link == "https://ferry.dev")

    let url = FileManager.default.temporaryDirectory.appending(path: "queue-\(UUID()).json")
    try q.save(url)
    #expect(PhoneQueue.load(url) == q)
    try Data("junk".utf8).write(to: url)
    #expect(PhoneQueue.load(url).items.isEmpty)

    let expired = q.expire(now: t0.addingTimeInterval(PhoneQueue.maxAge + 1))
    #expect(Set(expired.map(\.id)) == [a.id, c.id])
    #expect(q.items.isEmpty)
}

@Test func pastePrompt() {
    // shouldOffer is mutating, so call it outside #expect (the macro passes an immutable copy)
    var p = PastePrompt()
    let answers = [
        p.shouldOffer(changeCount: 1, hasContent: false),
        p.shouldOffer(changeCount: 2, hasContent: true),
        p.shouldOffer(changeCount: 2, hasContent: true),
        p.shouldOffer(changeCount: 3, hasContent: true),
    ]
    #expect(answers == [false, true, false, true])
}
