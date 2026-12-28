import SwiftUI
import YarvisClient

private let feedbackPurpose = "Saved so the checks can be tuned from what you thought of them."

private let ratingLabels: [FeedbackRating: String] = [.none: "No risk", .low: "Low", .medium: "Medium", .high: "High"]

/// The actions under one report item: send it to the PR or workspace, ask a
/// follow-up about it, and say whether it was right. A rejection asks why, and
/// the answer is kept with the item, as is everything the reviewer did with it,
/// so the checks can be tuned from it.
struct ReviewItemActions: View {
    let ctx: ReviewReportContext
    let target: ItemTarget
    /// An answer from an older commit can only be judged: its lines may have moved.
    var current = true
    /// Asks only whether it was right, as beside a rating.
    var feedbackOnly = false
    /// It is out of view, so all there is to say is that it was right after all.
    var folded = false
    var rejectedBefore: RejectedBefore?

    private enum Form { case reject, rerate, ask }

    @State private var form: Form?
    @State private var reason = ""
    @State private var rating: FeedbackRating?
    @State private var question = ""
    @State private var answer: String?
    @State private var error: String?
    @State private var saving = false
    @State private var asking = false
    /// A key opened the form, so it takes the keyboard.
    @State private var openedByKey = false
    @FocusState private var typing: Bool

    private var model: ReviewVerificationModel { ctx.model }
    private var runId: String? { target.runId ?? ctx.runId(for: target.section) }
    private var path: String? { target.place?.path ?? target.item.path }
    private var line: Int? { target.place == nil ? target.item.line : target.place?.line }
    private var postKey: String { "\(target.section):\(path ?? ""):\(line ?? 0):\(target.item.title)" }

    var body: some View {
        let canAct = current && !feedbackOnly
        let post = canAct && target.canPost && !folded && path?.isEmpty == false && (line ?? 0) > 0
        let ask = canAct && path?.isEmpty == false
        let shown = feedback(model.feedback, runId: runId, section: target.section, kind: target.kind, item: target.item)
        if post || ask || runId != nil {
            VStack(alignment: .leading, spacing: 4) {
                WrapLayout(spacing: 8) {
                    if post { postButtons }
                    if ask { Button("Ask a follow-up") { toggle(.ask) } }
                    if runId != nil { judgement(shown) }
                }
                .buttonStyle(.link)
                .font(.caption)
                forms
                if let answer { answerBox(answer) }
                if case .postedToPr(onFile: true)? = model.posts[postKey] {
                    Text("Posted on the whole file instead: GitHub only takes line comments on lines inside the diff.")
                        .font(.caption).foregroundStyle(.orange)
                }
                ForEach([postKey, workspaceKey], id: \.self) { key in
                    if case .failed(let why)? = model.posts[key] { ReviewErrorText(why) }
                }
                if let error { ReviewErrorText(error) }
            }
            .preference(key: ReviewItemControls.self, value: controls(shown))
        }
    }

    /// Whether the buttons that say if it was right show, rather than what was said.
    private func canJudge(_ shown: ReportFeedback?) -> Bool {
        runId != nil && shown?.verdict == nil && rejectedBefore?.folds != true
    }

    /// The enabled buttons a shortcut may press. A rating beside a score isn't an item, so it has none.
    private func controls(_ shown: ReportFeedback?) -> [ReviewItemControl: () -> Void] {
        guard canJudge(shown), !feedbackOnly else { return [:] }
        var controls: [ReviewItemControl: () -> Void] = [:]
        if !saving { controls[.accept] = { submit(.verdict(.accepted)) } }
        if folded { return controls }
        controls[.drop] = { toggle(.reject, byKey: true) }
        if !target.ratings.isEmpty { controls[.edit] = { toggle(.rerate, byKey: true) } }
        return controls
    }

    // MARK: Posting

    private var workspaceKey: String { "workspace:\(postKey)" }

    private var commentBody: String {
        findingCommentBody(title: target.item.title, detail: target.item.detail, severity: target.severity,
                           section: target.sectionLabel)
    }

    @ViewBuilder private var postButtons: some View {
        switch model.posts[postKey] {
        case .posting?: Text("Posting…").foregroundStyle(.secondary)
        case .postedToPr?: Text("Posted to PR").foregroundStyle(.green)
        default:
            Button("Post to PR") {
                guard let path, let line else { return }
                model.postToPr(key: postKey, path: path, line: line, body: commentBody, ctx.context.pr,
                               record: input(.action(.postedPr)))
            }
        }
        if let linked = model.linked {
            switch model.posts[workspaceKey] {
            case .posting?: Text("Posting…").foregroundStyle(.secondary)
            case .added?: Text(verbatim: "Added to \(linked.name)").foregroundStyle(.green)
            default:
                Button {
                    guard let path, let line else { return }
                    model.addToWorkspace(key: workspaceKey, path: path, line: line, body: commentBody, ctx.context.pr,
                                         record: input(.action(.addedWorkspace)))
                } label: {
                    Text(verbatim: "Add to \(linked.name)")
                }
            }
        }
    }

    // MARK: Was this right?

    private func input(_ change: FeedbackChange) -> FeedbackInput? {
        runId.map { FeedbackInput(runId: $0, section: target.section, kind: target.kind, item: target.item, change: change) }
    }

    @ViewBuilder private func judgement(_ shown: ReportFeedback?) -> some View {
        let verdict = shown?.verdict.flatMap(FeedbackVerdict.init)
        if verdict != nil || rejectedBefore != nil {
            if let verdict {
                Text(verdictText(verdict, rating: shown?.rating)).foregroundStyle(verdictColor(verdict))
            } else if let rejectedBefore, rejectedBefore.folds != true {
                // The fold's own title says it.
                Text(rejectedBefore.note).foregroundStyle(.red)
            }
            if let said = verdict != nil ? shown?.reason : rejectedBefore?.reason, !said.isEmpty {
                Text(verbatim: "“\(said)”").foregroundStyle(.secondary).lineLimit(2).frame(maxWidth: 420, alignment: .leading)
            }
            if verdict != nil || rejectedBefore?.answers.isEmpty == false {
                Button("Undo") { undo(verdict != nil) }
                    .help("Take back what you said. Anything posted stays posted.")
                    .disabled(saving)
            }
        }
        if canJudge(shown) {
            if folded {
                Button("Bring back") { submit(.verdict(.accepted)) }
                    .help("The second opinion is wrong: this is right. \(feedbackPurpose)")
                    .disabled(saving)
            } else {
                HStack(spacing: 8) {
                    Text("Was this right?").foregroundStyle(.tertiary)
                    Button(target.risk ? "Accept risk" : "Agree") { submit(.verdict(.accepted)) }
                        .help("\(target.risk ? "A real risk, and one you accept." : "This is right.") \(feedbackPurpose)")
                        .disabled(saving)
                    Button("Reject…") { toggle(.reject) }.help("This is wrong or not useful. \(feedbackPurpose)")
                    if !target.ratings.isEmpty {
                        Button("Change rating…") { toggle(.rerate) }
                            .help("Right, but rated too high or too low. \(feedbackPurpose)")
                    }
                }
                .accessibilityElement(children: .contain)
                .accessibilityLabel("Was this right?")
            }
        }
    }

    private func verdictText(_ verdict: FeedbackVerdict, rating: String?) -> String {
        switch verdict {
        case .accepted: return target.risk ? "You accepted this risk" : "You agreed"
        case .rejected: return "You rejected this"
        case .rerated:
            let label = rating.flatMap(FeedbackRating.init).flatMap { ratingLabels[$0] }
            return label.map { "You rated it \($0.lowercased())" } ?? "You rerated this"
        }
    }

    private func verdictColor(_ verdict: FeedbackVerdict) -> Color {
        switch verdict {
        case .accepted: return .green
        case .rejected: return .red
        case .rerated: return .orange
        }
    }

    private func toggle(_ next: Form, byKey: Bool = false) {
        openedByKey = byKey
        show(form == next ? nil : next)
    }

    /// The reject and rating forms share what was typed, so neither starts with the other's.
    private func show(_ next: Form?) {
        form = next
        reason = ""
        rating = nil
    }

    /// Runs `work`, closing the form when it goes through and keeping what was typed when it doesn't.
    private func perform(_ work: @escaping @MainActor () async throws -> Void) {
        saving = true
        error = nil
        Task {
            do {
                try await work()
                show(nil)
            } catch {
                self.error = error.localizedDescription
            }
            saving = false
        }
    }

    private func submit(_ change: FeedbackChange) {
        guard let input = input(change) else { return }
        perform { try await model.saveFeedback([input], ctx.context.pr) }
    }

    /// Takes back this verdict and the earlier rejections, since any one left would match again.
    private func undo(_ hasVerdict: Bool) {
        var inputs = (rejectedBefore?.answers ?? []).compactMap(FeedbackInput.init(clearing:))
        if hasVerdict, let own = input(.clearVerdict),
           !inputs.contains(where: { $0.runId == own.runId && $0.itemKey == own.itemKey }) { inputs.append(own) }
        perform { try await model.saveFeedback(inputs, ctx.context.pr) }
    }

    // MARK: Forms

    @ViewBuilder private var forms: some View {
        let typed = reason.trimmingCharacters(in: .whitespacesAndNewlines)
        switch form {
        case .reject?:
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                TextField("Why is this wrong or not useful?", text: $reason, axis: .vertical)
                    .lineLimit(2...6)
                    .accessibilityLabel("Why this is wrong")
                    .focused($typing)
                    .onAppear { typing = openedByKey }
                Button(saving ? "Saving…" : "Save rejection") { submit(.verdict(.rejected, reason: typed)) }
                    .disabled(saving || typed.isEmpty)
                Button("Cancel") { show(nil) }
            }
            .textFieldStyle(.roundedBorder)
            .controlSize(.small)
        case .rerate?:
            HStack(spacing: 6) {
                Picker("New rating", selection: $rating) {
                    Text("Choose a rating").tag(FeedbackRating?.none)
                    ForEach(target.ratings.filter { $0.rawValue != target.item.rating }, id: \.self) {
                        Text(ratingLabels[$0] ?? $0.rawValue).tag(FeedbackRating?.some($0))
                    }
                }
                .labelsHidden()
                .fixedSize()
                TextField("Why? (optional)", text: $reason).accessibilityLabel("Why the rating is off")
                    .focused($typing)
                    .onAppear { typing = openedByKey }
                Button(saving ? "Saving…" : "Save rating") {
                    if let rating { submit(.verdict(.rerated, rating: rating, reason: typed)) }
                }
                .disabled(saving || rating == nil)
                Button("Cancel") { show(nil) }
            }
            .textFieldStyle(.roundedBorder)
            .controlSize(.small)
        case .ask?:
            HStack(spacing: 6) {
                TextField("Ask about this, e.g. is it real, and how would you fix it?", text: $question)
                    .accessibilityLabel("Follow-up question")
                    .onSubmit(sendQuestion)
                Button(asking ? "Asking…" : "Ask", action: sendQuestion)
                    .disabled(asking || question.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
            .textFieldStyle(.roundedBorder)
            .controlSize(.small)
        case nil: EmptyView()
        }
    }

    private func answerBox(_ text: String) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text("Answer · also saved as a note on these lines in the diff").font(.caption2).foregroundStyle(.secondary)
            Text(verbatim: text).font(.caption).textSelection(.enabled)
        }
        .padding(8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.secondary.opacity(0.08), in: RoundedRectangle(cornerRadius: 6))
    }

    private func sendQuestion() {
        let asked = question.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let path, !asked.isEmpty, !asking else { return }
        let start = target.lines?.start ?? line ?? 1
        let request = AskAboutLines(
            path: path, startLine: start, endLine: max(start, target.lines?.end ?? start), selection: "",
            question: asked, headSha: ctx.context.pr.pr.headSha,
            about: "\(target.sectionLabel): \(target.item.title)\n\(target.item.detail)")
        asking = true
        error = nil
        Task {
            do {
                answer = try await model.ask(request, ctx.context.pr, record: input(.action(.asked)))
                // A rejection being typed meanwhile stays open.
                if form == .ask { form = nil }
                question = ""
            } catch {
                self.error = error.localizedDescription
            }
            asking = false
        }
    }
}
