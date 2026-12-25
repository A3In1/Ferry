import FerryLogic
import Testing

@Test func computersAndPhones() {
    #expect(isComputer("windows") && isComputer("linux") && isComputer("macos"))
    #expect(!isComputer("android") && !isComputer("ios"))
}

@Test func modifiersBothWays() {
    let ctrlShift: UInt64 = 0x40000 | 0x20000
    #expect(hidModifiers(ctrlShift) == 0x03)
    #expect(hidModifiers(0x100000 | 0x80000) == 0x0C)
    #expect(cgFlags(0x03) == ctrlShift)
    #expect(cgFlags(0x80) == 0x100000, "right GUI is command")
}

@Test func buttons() {
    #expect(wireButton(0) == 1 && wireButton(1) == 2 && wireButton(2) == 3)
    #expect(wireButton(9) == nil)
    #expect(cgButton(1) == 0 && cgButton(5) == 4 && cgButton(0) == nil)
}

@Test func keys() {
    #expect(modifierFlag(forKey: 0x38) == 0x20000)
    #expect(modifierFlag(forKey: 0x00) == nil)
    #expect(isTakeBackKey(0x35, flags: 0x40000 | 0x80000))
    #expect(!isTakeBackKey(0x35, flags: 0x40000))
}

@Test func slowScrollsAddUp() {
    var s = ScrollPixels()
    let sum = (0..<40).reduce(0) { n, _ in n + Int(s.take(dx: 0, dy: -0.05).y) } // each half a pixel
    #expect((-20 ... -19).contains(sum))
    #expect(s.take(dx: 1, dy: 0).x == 10)
    #expect(s.take(dx: .infinity, dy: .nan) == (0, 0))
    #expect(s.take(dx: 0, dy: 1e30).y == 10_000)
}
