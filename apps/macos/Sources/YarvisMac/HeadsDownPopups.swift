import SwiftUI
import YarvisClient

extension View {
    /// Heads-down mode's sheets over any page: a merge held for review
    /// feedback, a merge it made, and the question dialog opened from the bell.
    func headsDownPopups() -> some View {
        modifier(HeadsDownPopups())
    }
}

/// One sheet for all of them, since a window shows one sheet at a time;
/// `HeadsDownPopup.choose` picks which.
private struct HeadsDownPopups: ViewModifier {
    @Environment(AppModel.self) private var app

    func body(content: Content) -> some View {
        // A ringing alarm's takeover goes first; the sheet comes back once it's answered.
        content.sheet(item: Binding(get: { app.alarmTakeoverShowing ? nil : app.headsDown?.popup },
                                    set: { if $0 == nil, !app.alarmTakeoverShowing { closed() } })) { popup in
            if let model = app.headsDown {
                switch popup {
                case .review(let item, let review, let remaining):
                    // Keyed on the item, so the next held merge arms afresh.
                    HeadsDownMergeReviewSheet(model: model, item: item, review: review, remaining: remaining)
                        .id(item.id)
                case .merge(let item, let merge, let remaining):
                    HeadsDownMergeAlertSheet(model: model, item: item, merge: merge, remaining: remaining)
                        .id(item.id)
                case .questions:
                    HeadsDownQuestionDialog(model: model)
                }
            }
        }
    }

    /// The sheet went away without one of its buttons; only the question dialog closes that way.
    private func closed() {
        if case .questions? = app.headsDown?.popup { app.headsDown?.closeQuestions() }
    }
}

// MARK: - The question dialog

/// What a question's card says and where it sits, in the dialog or on the Agent Field.
struct QuestionPromptShown: Equatable, Sendable {
    var question: HeadsDownQuestion
    var error: String?
    var allowError: String?
    /// The card's own error, beside its Dismiss button.
    var cardError: String?
    var workspaceNames: [String: String]
}

/// Answers heads-down mode's questions and approvals without leaving the
/// current page.
private struct HeadsDownQuestionDialog: View {
    let model: HeadsDownModel

    var body: some View {
        let dialog = model.questionFlow
        let current = dialog?.current
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text("Heads down").font(.headline)
                Spacer()
                if let count = dialog?.questions?.count, count > 1 {
                    Text("\(count) waiting").font(.caption).foregroundStyle(.secondary)
                }
            }
            .padding()
            Divider()
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    if let error = dialog?.error { Text(error).font(.caption).foregroundStyle(.red) }
                    if let error = dialog?.allowError { Text(error.message).font(.caption).foregroundStyle(.red) }
                    if dialog?.questions == nil, dialog?.error == nil {
                        ProgressView().controlSize(.small)
                    } else if dialog?.questions != nil, current == nil {
                        Text("Heads-down mode isn't waiting on you any more.").font(.caption).foregroundStyle(.secondary)
                    }
                    if let current {
                        // Two waits. This one holds only the buttons when the same question's words
                        // or place change, so an answer being typed keeps its focus.
                        ArmedWhileUnchanged(shown: QuestionPromptShown(
                            question: current, error: dialog?.error, allowError: dialog?.allowError?.message,
                            cardError: model.cardDetails[current.id], workspaceNames: model.workspaceNames)) { armed in
                            HeadsDownQuestionCard(model: model, question: current, armed: armed) {
                                model.dialogAnswered(allowError: $0)
                            }
                        }
                        // A fresh card per question, so a typed answer never carries over.
                        .id(current.id)
                        // This one holds the whole card when a new question takes the last one's
                        // place, so neither a click nor typing meant for that one lands here.
                        .armedAfterAppearing(id: current.id)
                        .disabled(dialog?.reloading == true)
                    }
                }
                .padding()
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            Divider()
            HStack {
                Button("Open Heads down") { model.openPageFromDialog() }.buttonStyle(.link)
                Spacer()
                Button("Close") { model.closeQuestions() }.keyboardShortcut(.cancelAction)
            }
            .padding()
        }
        .environment(\.workspaceNames, model.workspaceNames)
        .environment(\.openURL, OpenURLAction { url in
            MainActor.assumeIsolated { model.openLink(url) }
            return .handled
        })
        .frame(width: 560)
        .frame(minHeight: 240, maxHeight: 640)
    }
}

// MARK: - Merges

/// How long a merge pop-up ignores clicks and Escape after it appears over
/// whatever the user is doing, and again whenever what it shows changes, so
/// input already on its way can't answer it.
private let mergePopupArmingDelay: Duration = .milliseconds(1200)

/// Pops up over any page when heads-down mode merges a PR, or sends a
/// workspace's session an instruction that mentions merging. Neither waits on
/// the user; this makes sure they notice it. Got it, or Escape,
/// dismisses the attention item behind it.
private struct HeadsDownMergeAlertSheet: View {
    let model: HeadsDownModel
    let item: AttentionItem
    let merge: MergeAnnouncement
    let remaining: Int

    private struct Shown: Equatable {
        var target: JSONValue?
        var merge: MergeAnnouncement
        var remaining: Int
    }

    var body: some View {
        ArmedWhileUnchanged(shown: Shown(target: item.navTarget, merge: merge, remaining: remaining),
                            delay: mergePopupArmingDelay, content: sheet)
    }

    private func sheet(armed: Bool) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            FittedScrollView(maxHeight: sheetBodyMaxHeight()) {
                VStack(alignment: .leading, spacing: 10) {
                    HStack(alignment: .top) {
                        VStack(alignment: .leading, spacing: 4) {
                            Text(merge.heading.uppercased()).font(.caption.weight(.semibold)).foregroundStyle(.orange)
                            Text(merge.label).font(.title3.weight(.semibold))
                            if let title = merge.title {
                                (Text("PR title: ").foregroundColor(.secondary) + Text(title)).font(.callout)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                        }
                        Spacer()
                        HeadsDownRiskBadge(risk: merge.risk)
                    }
                    Text(merge.why).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                    if remaining > 0 {
                        Text("\(remaining) more alert\(remaining > 1 ? "s" : "") to look at.").font(.caption).foregroundStyle(.secondary)
                    }
                }
                .padding(20)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            Divider()
            HStack {
                Spacer()
                // Clicks answer only once armed: the alert pops up over
                // whatever the user is clicking or typing in.
                Group {
                    Button(openLabel) { model.openMerge(item) }
                    // No default shortcut: typing that carries on mustn't dismiss it.
                    Button("Got it") { model.dismissMerge(item) }
                }
                .disabled(!armed)
            }
            .padding()
        }
        // Escape waits too, or a stray one would dismiss a merge never seen.
        .onExitCommand { if armed { model.dismissMerge(item) } }
        .frame(width: 520)
        .accessibilityLabel(merge.number == nil ? merge.heading : "Heads down is merging \(merge.label)")
    }

    private var openLabel: String {
        switch item.navTarget?["type"]?.stringValue {
        case "pr": return "Open PR"
        case "workspace": return "Open workspace"
        default: return "Open Heads down"
        }
    }
}

private struct HeadsDownRiskBadge: View {
    let risk: MergeRisk

    var body: some View {
        Text(risk.label).font(.caption.weight(.medium))
            .padding(.horizontal, 8).padding(.vertical, 2)
            .background(color.opacity(0.15), in: Capsule())
            .overlay(Capsule().strokeBorder(color.opacity(0.6)))
            .foregroundStyle(color)
    }

    private var color: Color {
        switch risk {
        case .high: return .red
        case .medium: return .orange
        case .low: return .green
        case .unknown: return .secondary
        }
    }
}

/// Asks the user about a merge heads-down mode held back because the PR has
/// open review feedback. Approve lets the merge run on the next pass. Review
/// denies it, passing on any directions the user typed, and opens the PR. A
/// held instruction to a workspace's session is shown with its text. When the
/// feedback couldn't be checked there is no PR to name, so it shows the question
/// and the exact call, and Approve waits for it. Later, or Escape, puts it
/// away for now; it still waits under Needs you. Once the question has been
/// settled some other way, all it offers is Close, which clears its item.
private struct HeadsDownMergeReviewSheet: View {
    let model: HeadsDownModel
    let item: AttentionItem
    let review: MergeReview
    let remaining: Int
    /// Set once and kept: typing under way as the sheet opens mustn't land in the
    /// directions, but directions being typed later mustn't lose the focus.
    @State private var acceptsTyping = false
    @State private var busy = false
    @State private var error: String?
    @State private var directions = ""
    /// Nil until it has loaded.
    @State private var heldCall: HeldCall?
    @State private var heldCallError: String?
    /// The server refused the answer because the question wasn't open.
    @State private var tooLate = false

    private var settled: Bool { tooLate || heldCall == .settled }

    private struct Shown: Equatable {
        var question: String?
        var review: MergeReview
        var remaining: Int
        var heldCall: HeldCall?
        var heldCallError: String?
        var error: String?
        var settled: Bool
    }

    var body: some View {
        ArmedWhileUnchanged(
            shown: Shown(question: item.body, review: review, remaining: remaining, heldCall: heldCall,
                         heldCallError: heldCallError, error: error, settled: settled),
            delay: mergePopupArmingDelay, content: sheet)
            // A later pass can raise the same merge again, unchecked this time.
            .task(id: review.unchecked != nil) { if review.unchecked != nil { await loadHeldCall() } }
    }

    private func sheet(armed: Bool) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    Text(review.heading.uppercased()).font(.caption.weight(.semibold)).foregroundStyle(.orange)
                    if review.unchecked != nil, let question = item.body { Text(question).textSelection(.enabled) }
                    if let instruction = review.instruction {
                        Text("It would send this to the workspace's session:").font(.caption).foregroundStyle(.secondary)
                        Text(instruction).font(.callout.monospaced()).textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(8)
                            .background(.black.opacity(0.25), in: RoundedRectangle(cornerRadius: 6))
                    }
                    if let unchecked = review.unchecked {
                        Text("It couldn't check the PR for open review feedback: \(unchecked)")
                    }
                    switch heldCall {
                    case .call(let tool, let args)?:
                        (Text("It would call ").foregroundColor(.secondary) + Text(tool).font(.caption.monospaced())
                            + Text(args == nil ? " with no arguments." : " with:").foregroundColor(.secondary))
                            .font(.caption).textSelection(.enabled)
                        if let args {
                            Text(args.prettyPrinted).font(.caption.monospaced()).textSelection(.enabled)
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .padding(8)
                                .background(.black.opacity(0.25), in: RoundedRectangle(cornerRadius: 6))
                        }
                    case .unavailable(let why)?:
                        Text(why).foregroundStyle(.red)
                    case .settled?, nil:
                        EmptyView()
                    }
                    if review.unchecked != nil, let heldCallError { Text(heldCallError).foregroundStyle(.red) }
                    ForEach(review.prs, id: \.number) { HeadsDownPrFeedbackView(pr: $0) }
                    if let decision = review.decisionReview { DecisionReviewNote(review: decision) }
                    TextField("If you don't approve, what should heads down do instead? (optional)",
                              text: $directions, axis: .vertical)
                        .lineLimit(2...4)
                        .textFieldStyle(.roundedBorder)
                        .disabled(busy || settled || !acceptsTyping)
                        .accessibilityLabel("Directions with a denial")
                    if let error { Text(error).foregroundStyle(.red) }
                    if remaining > 0 {
                        Text("\(remaining) more merge\(remaining > 1 ? "s" : "") waiting on you.").font(.caption).foregroundStyle(.secondary)
                    }
                }
                .padding(20)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            Divider()
            HStack {
                // Here rather than in the body, where long feedback can scroll it out of sight.
                if settled {
                    Text(tooLate ? HeldCall.answeredTooLate : HeldCall.notWaiting).foregroundStyle(.red)
                        .fixedSize(horizontal: false, vertical: true)
                    Spacer()
                }
                // Nothing waits behind a settled question, so its item would only pop up again.
                Button(settled ? "Close" : "Later") {
                    if settled { model.dismissMerge(item) } else { model.deferReview(item) }
                }
                .keyboardShortcut(.cancelAction)
                .disabled(!armed)
                .help(settled ? "" : "Put this away for now; it still waits under Needs you")
                // Neither gets focus or a default shortcut, so typing that carries on
                // can't answer it once armed.
                if !settled {
                    Spacer()
                    Group {
                        Button(review.denyLabel) { answer(approve: false) }
                        Button(review.approveLabel) { answer(approve: true) }
                            .buttonStyle(.borderedProminent)
                            .tint(.orange)
                            .disabled(review.unchecked != nil && heldCall?.canApprove != true)
                    }
                    .disabled(busy || !armed)
                }
            }
            .padding()
        }
        .frame(width: 600)
        .frame(minHeight: 260, maxHeight: 700)
        .accessibilityLabel(review.accessibilityLabel)
        .onChange(of: armed) { _, armed in if armed { acceptsTyping = true } }
    }

    private func loadHeldCall() async {
        while heldCall == nil, !Task.isCancelled {
            do {
                heldCall = HeldCall(questionId: review.questionId, in: try await model.client.headsDownQuestions())
                heldCallError = nil
            } catch {
                if Task.isCancelled { return }
                heldCallError = "Couldn't load the call it would make: \(error.localizedDescription)"
                try? await Task.sleep(for: .seconds(2))
            }
        }
    }

    private func answer(approve: Bool) {
        busy = true
        error = nil
        Task {
            do {
                // Stays busy on success: the item goes once the bell hears it was answered.
                try await model.answer(review, approve: approve, directions: directions)
            } catch {
                if HeldCall.isSettled(error) { tooLate = true } else { self.error = error.localizedDescription }
                busy = false
            }
        }
    }
}

private struct HeadsDownPrFeedbackView: View {
    let pr: PrFeedback

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            VStack(alignment: .leading, spacing: 2) {
                Text("\(pr.repo)#\(pr.number)").font(.title3.weight(.semibold))
                if let title = pr.title {
                    (Text("PR title: ").foregroundColor(.secondary) + Text(title)).font(.callout)
                }
                Text(pr.handoffNote).font(.caption).foregroundStyle(.secondary)
            }
            if !pr.changesRequestedBy.isEmpty {
                Text("Changes requested by \(pr.changesRequestedBy.joined(separator: ", "))").foregroundStyle(.red)
            }
            ForEach(Array(pr.threads.enumerated()), id: \.offset) { _, thread in
                VStack(alignment: .leading, spacing: 4) {
                    Text(thread.heading).font(.caption).foregroundStyle(.secondary)
                    Text(thread.body).textSelection(.enabled)
                }
                .padding(10)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: 6))
            }
            if let note = pr.moreThreadsNote { Text(note).font(.caption).foregroundStyle(.secondary) }
        }
    }
}
