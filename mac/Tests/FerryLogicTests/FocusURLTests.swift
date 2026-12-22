import FerryLogic
import Foundation
import Testing

@Test func focusURLs() {
    let key = newFocusKey()
    #expect(key.count == 32 && key != newFocusKey())
    let state = { focusState(from: URL(string: $0)!, key: key) }
    #expect(state(focusURL(on: true, key: key)) == true)
    #expect(state(focusURL(on: false, key: key)) == false)
    #expect(state("ferry://focus?k=\(key)&on=off") == false)
    #expect(state("ferry://focus?on=maybe&k=\(key)") == nil)
    #expect(state("ferry://focus?k=\(key)") == nil)
    #expect(state("ferry://pair?id=x&on=1&k=\(key)") == nil)
    #expect(state("https://focus?on=1&k=\(key)") == nil)
}

/// A web page or another app doesn't know the key, so its link changes nothing.
@Test func focusURLsNeedTheKey() {
    let key = newFocusKey()
    #expect(focusState(from: URL(string: "ferry://focus?on=1")!, key: key) == nil)
    #expect(focusState(from: URL(string: focusURL(on: true, key: newFocusKey()))!, key: key) == nil)
    #expect(focusState(from: URL(string: "ferry://focus?on=1&k=\(key.dropLast())")!, key: key) == nil)
    #expect(focusState(from: URL(string: "ferry://focus?on=1&k=")!, key: "") == nil)
    #expect(isFocusURL(URL(string: "ferry://focus?on=1")!))
}
