import Foundation

/// What the user has picked and typed for one question, before sending.
public struct QuestionDraft: Sendable, Equatable {
    public var selected: Set<String>
    public var text: String

    public init(selected: Set<String> = [], text: String = "") {
        self.selected = selected
        self.text = text
    }

    private var trimmedText: String { text.trimmingCharacters(in: .whitespacesAndNewlines) }

    /// The web's `isAnswered`: an option picked, or some text typed.
    public var isAnswered: Bool { !selected.isEmpty || !trimmedText.isEmpty }

    /// The reply to an `ask_user` question.
    public var answer: QuestionAnswer {
        QuestionAnswer(selected: selected.sorted(), text: trimmedText.isEmpty ? nil : trimmedText)
    }

    /// The reply to one of an AskUserQuestion prompt's questions, encoded as
    /// the web does: picks joined with ", ", then any typed text on its own line.
    public var combinedText: String {
        [selected.sorted().joined(separator: ", "), trimmedText].filter { !$0.isEmpty }.joined(separator: "\n")
    }

    /// True when every one of `count` questions has an answer, the web's
    /// `canSend` (`src/components/attention/QuestionDialog.tsx`). `drafts` is
    /// keyed by question index; a missing key is unanswered. An empty set is
    /// never sendable.
    public static func allAnswered(_ drafts: [Int: QuestionDraft], count: Int) -> Bool {
        count > 0 && (0..<count).allSatisfy { drafts[$0]?.isAnswered == true }
    }

    /// An AskUserQuestion prompt's answers, keyed by question text, as Claude
    /// Code expects. Two questions with the same text keep the first's answer.
    public static func answersByQuestion(_ questions: [QuestionItem], _ drafts: [Int: QuestionDraft]) -> [String: String] {
        var answers: [String: String] = [:]
        for (i, q) in questions.enumerated() where answers[q.question] == nil {
            answers[q.question] = (drafts[i] ?? QuestionDraft()).combinedText
        }
        return answers
    }
}
