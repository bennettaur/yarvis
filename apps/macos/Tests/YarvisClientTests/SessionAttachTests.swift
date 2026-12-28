import Foundation
import Testing
@testable import YarvisClient

@Suite struct SessionAttachTests {
    private let gone = URLError(.notConnectedToInternet)

    private func decide(_ running: Result<Bool, any Error>, shown: (sessionId: String, ended: Bool)?) -> SessionAttach {
        SessionAttach(sessionId: "s1", running: running, shown: shown)
    }

    @Test func attachesOnlyToASessionThatExists() {
        #expect(decide(.success(true), shown: nil) == .attach)
        #expect(decide(.success(false), shown: nil) == .detach)
        #expect(decide(.success(false), shown: ("s1", false)) == .detach)
    }

    @Test func keepsALiveTerminalAndReplacesOneThatCantCarryOn() {
        #expect(decide(.success(true), shown: ("s1", false)) == .keep)
        #expect(decide(.success(true), shown: ("s1", true)) == .attach)
        #expect(decide(.success(true), shown: ("s0", false)) == .attach)
    }

    @Test func aFailedCheckChangesNothing() {
        #expect(decide(.failure(gone), shown: ("s1", false)) == .keep)
        #expect(decide(.failure(gone), shown: nil) == .keep)
    }

    @Test func aCallsFailureComesBackAsAValue() async throws {
        #expect(try await asyncResult { 7 }.get() == 7)
        let failed = await asyncResult { () async throws -> Int in throw URLError(.timedOut) }
        #expect(throws: URLError.self) { try failed.get() }
    }
}
