import Testing
@testable import YarvisClient

@Suite struct QuestionDraftTests {
    @Test func aPickOrTypedTextAnswersAQuestion() {
        #expect(!QuestionDraft().isAnswered)
        #expect(!QuestionDraft(text: "  \n ").isAnswered)
        #expect(QuestionDraft(selected: ["Yes"]).isAnswered)
        #expect(QuestionDraft(text: "maybe").isAnswered)
    }

    @Test func sendNeedsEveryQuestionAnswered() {
        let answered = QuestionDraft(selected: ["A"])
        #expect(QuestionDraft.allAnswered([0: answered, 1: QuestionDraft(text: "b")], count: 2))
        // The second question was never touched, so it has no draft at all.
        #expect(!QuestionDraft.allAnswered([0: answered], count: 2))
        #expect(!QuestionDraft.allAnswered([0: answered, 1: QuestionDraft(text: " ")], count: 2))
        #expect(!QuestionDraft.allAnswered([:], count: 0))
    }

    @Test func answersTrimTextAndSortPicks() {
        let draft = QuestionDraft(selected: ["b", "a"], text: "  note \n")
        #expect(draft.answer == QuestionAnswer(selected: ["a", "b"], text: "note"))
        #expect(QuestionDraft(selected: ["a"], text: " ").answer == QuestionAnswer(selected: ["a"], text: nil))
        #expect(draft.combinedText == "a, b\nnote")
        #expect(QuestionDraft(text: "only text").combinedText == "only text")
        #expect(QuestionDraft(selected: ["x"]).combinedText == "x")
    }
}
