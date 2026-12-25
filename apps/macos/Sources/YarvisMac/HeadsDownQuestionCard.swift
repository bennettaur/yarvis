import SwiftUI
import YarvisClient

/// One thing heads-down mode is waiting on the user for. A question offers the
/// options the pass gave plus a free-text answer; an approval shows the exact
/// call it would make, since approving lets that call, and only that one, run.
/// A denial can carry directions, which the next pass reads as the user's.
struct HeadsDownQuestionCard: View {
    let model: HeadsDownModel
    let question: HeadsDownQuestion
    /// False while a click may have been aimed at something else; the buttons wait for it.
    let armed: Bool
    /// Called as an answer is sent, before it is known to have arrived.
    var onSending: () -> Void = {}
    /// The answer arrived. Given why the tool still asks, when the call was
    /// approved but allowing the tool failed; the card may be gone by then, so
    /// the caller shows it.
    let onAnswered: (ToolAllowError?) -> Void
    @State private var answerText = ""
    @State private var directions = ""
    @State private var busy = false
    @State private var error: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(question.isApproval ? "APPROVAL" : "QUESTION")
                .font(.caption.weight(.medium)).foregroundStyle(.orange)
            HeadsDownMentionText(text: question.question).textSelection(.enabled)
            if let situation = question.situation {
                HeadsDownMentionText(text: situation).font(.caption).foregroundStyle(.secondary)
            }
            if question.isApproval, let args = question.toolArgs {
                ScrollView {
                    Text(args.prettyPrinted).font(.caption.monospaced()).textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                .frame(maxHeight: 180)
                .padding(8)
                .background(.black.opacity(0.25), in: RoundedRectangle(cornerRadius: 6))
            }
            if let review = question.decisionReview { DecisionReviewNote(review: review) }
            if question.isApproval {
                TextField("If you deny it, what should heads down do instead? (optional)",
                          text: $directions, axis: .vertical)
                    .lineLimit(2...4)
                    .textFieldStyle(.roundedBorder)
                    .disabled(busy)
                    .accessibilityLabel("Directions with a denial")
            }
            buttons
            if !question.isApproval {
                HStack {
                    TextField("Or answer in your own words", text: $answerText)
                        .textFieldStyle(.roundedBorder)
                        .onSubmit(answerInWords)
                        .accessibilityLabel("Answer")
                    Button("Answer", action: answerInWords)
                        .buttonStyle(.borderedProminent)
                        .disabled(busy || !armed || trimmed.isEmpty)
                }
            }
            HStack {
                Button("Dismiss") { run { try await $0.dismissHeadsDownQuestion(id: question.id) } }
                    .buttonStyle(.link)
                    .font(.caption)
                    .disabled(busy || !armed)
                Spacer()
                if let error { Text(error).font(.caption).foregroundStyle(.red) }
            }
        }
        .headsDownCard(tint: .orange)
        .onChange(of: error, initial: true) { _, error in model.noteCardDetail(question.id, error) }
    }

    @ViewBuilder private var buttons: some View {
        let id = question.id
        HStack {
            if question.isApproval {
                let denyWith = denialDirections(directions)
                Button(denyWith == nil ? "Deny" : "Deny with directions") {
                    run { try await $0.answerHeadsDownQuestion(id: id, choice: "deny", answer: denyWith) }
                }
                Spacer()
                if let tool = question.mcpTool, let hash = question.toolHash {
                    Button("Always allow \(question.mcpToolName ?? tool) in heads-down mode") {
                        runReporting { try await $0.approveAndAlwaysAllow(tool, hash: hash, questionId: id) }
                    }
                    .help("Lets heads-down mode call \(tool) without asking, and approves this call")
                }
                Button("Approve this call") { run { try await $0.answerHeadsDownQuestion(id: id, choice: "approve") } }
                    .buttonStyle(.borderedProminent)
            } else {
                ForEach(question.options, id: \.self) { option in
                    Button(option) { run { try await $0.answerHeadsDownQuestion(id: id, choice: option) } }
                }
            }
        }
        .disabled(busy || !armed)
    }

    private var trimmed: String { answerText.trimmingCharacters(in: .whitespacesAndNewlines) }

    private func answerInWords() {
        let text = trimmed
        guard !busy, armed, !text.isEmpty else { return }
        let id = question.id
        run { try await $0.answerHeadsDownQuestion(id: id, answer: text) }
    }

    private func run(_ action: @escaping @Sendable (YarvisClient) async throws -> Void) {
        runReporting {
            try await action($0)
            return nil
        }
    }

    /// Calls the client itself rather than `perform`, since what to read
    /// again is the caller's: the page reads its lists, the dialog its next question.
    private func runReporting(_ action: @escaping @Sendable (YarvisClient) async throws -> ToolAllowError?) {
        busy = true
        error = nil
        onSending()
        let client = model.client
        Task {
            defer { busy = false }
            do {
                onAnswered(try await action(client))
            } catch {
                self.error = error.localizedDescription
            }
        }
    }
}
