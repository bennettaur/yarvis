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

    @Test func askUserAnswersTrimTextAndSortPicks() {
        #expect(QuestionDraft(selected: ["b", "a"], text: "  note \n").answer
            == QuestionAnswer(selected: ["a", "b"], text: "note"))
        #expect(QuestionDraft(selected: ["a"], text: " ").answer == QuestionAnswer(selected: ["a"], text: nil))
    }

    @Test func askUserQuestionAnswersJoinPicksThenText() {
        #expect(QuestionDraft(selected: ["b", "a"], text: "  note \n").combinedText == "a, b\nnote")
        #expect(QuestionDraft(text: "only text").combinedText == "only text")
        #expect(QuestionDraft(selected: ["x"]).combinedText == "x")
    }

    @Test func askUserQuestionAnswersAreKeyedByQuestionText() {
        let questions = [QuestionItem(question: "Which?"), QuestionItem(question: "Why?"),
                         QuestionItem(question: "Which?")]
        let drafts = [0: QuestionDraft(selected: ["A"]), 1: QuestionDraft(text: "because"),
                      2: QuestionDraft(selected: ["B"])]
        // The repeated question keeps the first answer rather than the last.
        #expect(QuestionDraft.answersByQuestion(questions, drafts) == ["Which?": "A", "Why?": "because"])
        #expect(QuestionDraft.answersByQuestion([QuestionItem(question: "Q")], [:]) == ["Q": ""])
    }
}
