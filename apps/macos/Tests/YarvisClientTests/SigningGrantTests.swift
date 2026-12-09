import Testing
@testable import YarvisClient

@Suite struct SigningGrantTests {
    func approval(max: Int?) -> Approval {
        Approval(id: "a1", kind: "git.sign", summary: "Sign", data: .object([:]),
                 createdAt: 1, expiresAt: 2, maxAllowForSecs: max)
    }

    @Test func offersOnlyTheDurationsTheApprovalAllows() {
        #expect(SigningGrant.offered(for: approval(max: 8 * 3600)).map(\.label) == ["1 hour", "4 hours", "8 hours"])
        #expect(SigningGrant.offered(for: approval(max: 4 * 3600)).map(\.label) == ["1 hour", "4 hours"])
        #expect(SigningGrant.offered(for: approval(max: nil)).isEmpty)
        #expect(SigningGrant.maxMinutes(for: approval(max: nil)) == 0)
    }

    @Test func acceptsWholeCustomMinutesUpToTheMax() {
        let a = approval(max: 8 * 3600)
        #expect(SigningGrant.customSecs("480", for: a) == 480 * 60)
        #expect(SigningGrant.customSecs(" 20 ", for: a) == 1200)
        for bad in ["", "0", "481", "-1", "2.5", "1e1", "abc"] {
            #expect(SigningGrant.customSecs(bad, for: a) == nil)
        }
    }
}
