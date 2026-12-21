import Foundation
import FerryLogic
import Testing

@Test func splitsAnnexB() {
    let data = Data([0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 9, 9, 9])
    let u = AnnexB.units(data)
    #expect(u.map(AnnexB.type) == [7, 8, 5])
    #expect(u[0] == Data([0x67, 1, 2]))
    #expect(u[2] == Data([0x65, 9, 9, 9]))
    // parameter sets are left out of the AVCC sample
    #expect(AnnexB.avcc(data) == Data([0, 0, 0, 4, 0x65, 9, 9, 9]))
    #expect(AnnexB.units(Data([1, 2, 3])).isEmpty)
}

@Test func avccBackToAnnexB() {
    let avcc = Data([0, 0, 0, 2, 0x65, 1, 0, 0, 0, 3, 0x41, 2, 3])
    let annexB = AnnexB.fromAVCC(avcc)
    #expect(annexB == Data([0, 0, 0, 1, 0x65, 1, 0, 0, 0, 1, 0x41, 2, 3]))
    #expect(AnnexB.units(annexB).map(AnnexB.type) == [5, 1])
    // a length past the end stops there
    #expect(AnnexB.fromAVCC(Data([0, 0, 0, 9, 0x65])) == Data())
    #expect(AnnexB.withStartCodes([Data([0x67, 1]), Data([0x68])]) == Data([0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68]))
}
