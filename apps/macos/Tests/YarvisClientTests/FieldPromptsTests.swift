import Foundation
import Testing
@testable import YarvisClient

@Suite struct FieldPromptLayoutTests {
    private func expectOnScreenAndApart(_ slots: [String: FieldPromptSlot], width: Double, height: Double) {
        let all = Array(slots.values)
        for (i, slot) in all.enumerated() {
            #expect(slot.x >= 0 && slot.y >= 0)
            #expect(slot.x + slot.width <= width && slot.y + slot.height <= height)
            for other in all[(i + 1)...] { #expect(!slot.overlaps(other)) }
        }
    }

    @Test func promptsStayOnScreenAndApartAtAnySize() {
        // Seeded, so a failure happens again.
        var state: UInt64 = 42
        let random = { () -> Double in
            state = state &* 6364136223846793005 &+ 1442695040888963407
            return Double(state >> 33) / Double(UInt64(1) << 31)
        }
        for _ in 0..<200 {
            let width = 300 + random() * 2300, height = 360 + random() * 1200
            let first = layoutFieldPrompts(keys: ["a", "b", "c"], previous: [:], width: width, height: height,
                                           random: random)
            #expect(!first.isEmpty)
            expectOnScreenAndApart(first, width: width, height: height)
            let newWidth = 300 + random() * 2300, newHeight = 360 + random() * 1200
            let resized = layoutFieldPrompts(keys: ["a", "b", "c", "d", "e"], previous: first,
                                             width: newWidth, height: newHeight, random: random)
            expectOnScreenAndApart(resized, width: newWidth, height: newHeight)
        }
    }

    @Test func aShownPromptStaysPutAsOthersComeAndGo() {
        let first = layoutFieldPrompts(keys: ["a", "b"], previous: [:], width: 1400, height: 900)
        let second = layoutFieldPrompts(keys: ["b", "c", "d"], previous: first, width: 1400, height: 900)
        #expect(second["b"] == first["b"])
        #expect(second["a"] == nil)
        #expect(second.count == 3)
    }

    @Test func laterPromptsWaitForRoom() {
        let first = layoutFieldPrompts(keys: ["a", "b"], previous: [:], width: 500, height: 500)
        #expect(Array(first.keys) == ["a"])
        #expect(Array(layoutFieldPrompts(keys: ["b"], previous: first, width: 500, height: 500).keys) == ["b"])
        #expect(layoutFieldPrompts(keys: ["a"], previous: [:], width: 0, height: 0).isEmpty)
        #expect(layoutFieldPrompts(keys: ["a"], previous: [:], width: 1400, height: 220).isEmpty)
    }
}

@Suite struct FieldPromptItemsTests {
    private func item(_ id: String, seq: Int64, source: String = "claude-hook", key: String? = "ws:1",
                      kind: String = "permission", payload: JSONValue? = nil, updatedAt: String = "t1") -> AttentionItem {
        AttentionItem(id: id, seq: seq, source: source, sessionKey: key, workspaceId: nil, kind: kind, title: id,
                      body: nil, status: "pending", navTarget: nil, payload: payload, createdAt: "t0", updatedAt: updatedAt)
    }

    private func ids(_ items: [AttentionItem], hidden: Set<String> = [], answering: String? = nil,
                     headsDownOpen: Bool = false) -> [String] {
        fieldPromptItems(items, hidden: hidden, answeringId: answering, headsDownOpen: headsDownOpen).map(\.id)
    }

    @Test func showsWhatCanBeAnsweredOldestFirst() {
        let items = [
            item("done", seq: 5, kind: "completed"),
            item("heads", seq: 4, source: "system", key: "heads-down:q1"),
            item("ask", seq: 3, source: "chat-agent", kind: "question"),
            item("prompt", seq: 2),
        ]
        #expect(ids(items) == ["prompt", "ask", "heads"])
        #expect(ids(items, answering: "ask") == ["prompt", "heads"])
        #expect(ids(items, headsDownOpen: true) == ["prompt", "ask"])
    }

    @Test func leavesAHeldMergeToItsOwnPopup() throws {
        let payload = try JSONDecoder().decode(JSONValue.self, from: Data(
            #"{"headsDownMergeReview":{"questionId":"q1","prs":[]}}"#.utf8))
        let held = item("held", seq: 1, source: "system", key: "heads-down:q1", payload: payload)
        #expect(mergeReview(of: held) != nil)
        #expect(ids([held]).isEmpty)
    }

    @Test func aHiddenPromptComesBackWhenRaisedAgain() {
        let first = item("ask", seq: 1, kind: "question")
        #expect(ids([first], hidden: [first.fieldPromptVersion]).isEmpty)
        let again = item("ask", seq: 1, kind: "question", updatedAt: "t2")
        #expect(ids([again], hidden: [first.fieldPromptVersion]) == ["ask"])
    }
}
