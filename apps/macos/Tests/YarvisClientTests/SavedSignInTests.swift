import Foundation
import Testing
@testable import YarvisClient

@Suite struct SavedSignInTests {
    @Test func restoresTheSavedServerAndToken() throws {
        var askedFor: URL?
        let restored = try #require(savedSignInToRestore(connected: false, savedServer: "http://localhost:8787") {
            askedFor = $0
            return "tok"
        })
        #expect(restored.server == URL(string: "http://localhost:8787"))
        #expect(askedFor == restored.server)
        #expect(restored.token == "tok")
    }

    @Test func aServerTheAppWouldRefuseIsNotRestored() {
        // Plain http off this machine would send the token in the clear.
        for saved in ["http://example.com", "not a url"] {
            #expect(savedSignInToRestore(connected: false, savedServer: saved) { _ in
                Issue.record("read a token for \(saved)")
                return "tok"
            } == nil)
        }
    }

    @Test func aSecondRestoreLeavesTheConnectionAlone() {
        var tokenReads = 0
        let restored = savedSignInToRestore(connected: true, savedServer: "http://localhost:8787") { _ in
            tokenReads += 1
            return "tok"
        }
        #expect(restored == nil)
        #expect(tokenReads == 0)
    }

    @Test func nothingToRestoreWithoutAServerOrToken() {
        #expect(savedSignInToRestore(connected: false, savedServer: nil) { _ in "tok" } == nil)
        #expect(savedSignInToRestore(connected: false, savedServer: "http://localhost:8787") { _ in nil } == nil)
    }
}
