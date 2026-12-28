import CoreGraphics
import Foundation
import Testing
@testable import YarvisClient

@Suite struct TeammatesTests {
    private func decode(_ text: String) throws -> Teammates {
        try JSONDecoder().decode(Teammates.self, from: Data(text.utf8))
    }

    @Test func readsTheWorkspacesTeam() async throws {
        let (session, id) = StubProtocol.session { _, _ in
            (200, Data(#"{"teammates":[{"id":"ws-teammate:w 1/42/3","name":"tester","scrolledInTmux":true,"work":"testing","lastAction":"Ran tests","model":"opus"}],"tmuxMissing":false}"#.utf8))
        }
        let client = YarvisClient(baseURL: base, token: "tok", session: session)
        let team = try await client.workspaceTeammates("w 1")
        #expect(StubProtocol.recorded(id).first?.0.url?.absoluteString.hasSuffix("/api/sidecar/api/workspaces/w%201/teammates") == true)
        #expect(team.teammates.first?.displayName == "tester")
        #expect(team.teammates.first?.scrolledInTmux == true)
        #expect(team.teammates.first?.status == "🧪 testing · Ran tests · opus")
    }

    @Test func aTeammateNothingIsKnownAboutStillReads() throws {
        let team = try decode(#"{"teammates":[{"id":"ws-teammate:w/1/2","name":null,"scrolledInTmux":false,"work":"juggling","lastAction":null,"model":null}],"tmuxMissing":false}"#)
        #expect(team.teammates.first?.displayName == "Teammate")
        #expect(team.teammates.first?.status == "No activity reported yet")
    }

    @Test func saysWhyThereIsNoOneToShow() throws {
        #expect(try decode(#"{"teammates":[],"tmuxMissing":true}"#).emptyMessage.contains("can't find tmux"))
        #expect(try decode(#"{"teammates":[],"tmuxMissing":false}"#).emptyMessage.hasPrefix("No agent team found"))
    }

    @Test func onlyATeammatesTerminalIsServerSized() {
        #expect(isTeammateSession("ws-teammate:w1/42/3"))
        #expect(!isTeammateSession("ws-claude:w1"))
    }

    @Test func pressingACardsButtonTwiceGoesBack() {
        #expect(TeammateCardState.toggled(nil, to: .folded) == .folded)
        #expect(TeammateCardState.toggled(.folded, to: .folded) == nil)
        #expect(TeammateCardState.toggled(.folded, to: .wide) == .wide)
    }

    @Test func theGridFillsItsWidthAndAWideCardTakesALine() {
        let grid = TeammateCardLayout(count: 5, width: 1012, cardWidth: 400, row: false, isWide: { $0 == 1 },
                                      height: { i, _ in CGFloat(100 + i) })
        #expect(grid.frames == [
            CGRect(x: 0, y: 0, width: 500, height: 100),
            CGRect(x: 0, y: 112, width: 1012, height: 101),
            CGRect(x: 0, y: 225, width: 500, height: 102),
            CGRect(x: 512, y: 225, width: 500, height: 103),
            CGRect(x: 0, y: 340, width: 500, height: 104),
        ])
        #expect(grid.size == CGSize(width: 1012, height: 444))
    }

    @Test func aGridCardIsNeverWiderThanTheTab() {
        let grid = TeammateCardLayout(count: 2, width: 300, cardWidth: 520, row: false, isWide: { _ in false },
                                      height: { _, w in w })
        #expect(grid.frames.map(\.width) == [300, 300])
        #expect(grid.frames.map(\.minX) == [0, 0])
    }

    @Test func aRowKeepsEachCardsWidthAndScrollsPastTheTab() {
        let row = TeammateCardLayout(count: 3, width: 600, cardWidth: 400, row: true, isWide: { $0 == 2 },
                                     height: { _, _ in 50 })
        #expect(row.frames.map(\.minX) == [0, 412, 824])
        #expect(row.frames.map(\.width) == [400, 400, 600])
        #expect(row.size == CGSize(width: 1424, height: 50))
    }

    @Test func textScalesToFitItsColumns() {
        func fit(_ width: Double, _ cols: Int, snap: Bool = false) -> Double {
            terminalFontSizeToFit(width: width, cols: cols, largest: 16) {
                snap ? ($0 * 0.6 * 2).rounded() / 2 : $0 * 0.6
            }
        }
        #expect(fit(2000, 100) == 16)
        #expect(fit(605, 100) == 10)
        #expect(fit(100, 100) == 6)
        // 10.4 draws a cell as 6 points, and 10.5 as 6.5.
        #expect(fit(605, 100, snap: true) == 10.4)
    }
}
