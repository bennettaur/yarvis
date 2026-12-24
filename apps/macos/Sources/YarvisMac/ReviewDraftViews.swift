import Observation
import SwiftUI
import YarvisClient

/// Answers and posting for one PR's drafts from one diff tab, with how the
/// last one went.
@MainActor @Observable
final class ReviewDraftActions {
    private(set) var busy = false
    private(set) var error: String?
    private(set) var notice: String?

    /// True when the answer was saved. An accept that landed on a draft
    /// other than the one shown is undone, since it would post text or a line
    /// the reviewer never saw.
    func answer(_ pr: ReviewPrModel, _ draft: ReviewDraft, _ answer: DraftAnswer) async -> Bool {
        begin()
        defer { busy = false }
        do {
            let saved = try await send(pr, draft, answer)
            pr.draftAnswered(saved)
            if answeredAsShown(draft, saved, answer) { return true }
            do {
                pr.draftAnswered(try await send(pr, draft, .reopen))
                error = "This draft changed since it was shown, so it wasn't accepted. Read it again."
            } catch {
                self.error = "This draft changed since it was shown, and undoing the accept failed: "
                    + error.localizedDescription
            }
            return false
        } catch {
            self.error = error.localizedDescription
            return false
        }
    }

    private func send(_ pr: ReviewPrModel, _ draft: ReviewDraft, _ answer: DraftAnswer) async throws -> ReviewDraft {
        try await pr.client.answerReviewDraft(workspaceId: pr.workspaceId, prId: pr.prId, draftId: draft.id, answer)
    }

    /// Posts the accepted drafts if they are still the ones `shown`. True
    /// when everything went up.
    func post(_ pr: ReviewPrModel, shown: [ReviewDraft], summary: String) async -> Bool {
        begin()
        defer { busy = false }
        guard let latest = await pr.refreshDrafts() else {
            error = "The drafts couldn't be read again, so nothing was posted."
            return false
        }
        guard postsAsShown(shown, ReviewDraftSummary(latest.drafts, headSha: latest.headSha).accepted) else {
            error = "The accepted drafts changed since they were shown, so nothing was posted. Check them, then post again."
            return false
        }
        // An editor can open in another tab while the drafts are read.
        guard acceptedDraftBeingEdited(shown, edits: ReviewAnnotationStore.of(pr).draftEdits) == nil else { return false }
        var done = false
        do {
            let result = try await pr.client.postReviewDrafts(
                workspaceId: pr.workspaceId, prId: pr.prId, summary: summary, seen: pr.seen)
            if let failure = result.error {
                error = partlyPostedMessage(result.posted, error: failure)
            } else {
                notice = postedDraftsNotice(result.posted)
                done = true
            }
        } catch {
            self.error = error.localizedDescription
        }
        // Whatever went up shows on the PR, even when the rest didn't.
        pr.loadDetail(force: true)
        pr.invalidateLastReview()
        await pr.refreshDrafts()
        return done
    }

    private func begin() {
        busy = true
        error = nil
        notice = nil
    }
}

/// A line's drafts as one row that opens to the full cards. Closed, it is a
/// fixed height, so only the reviewer's own click moves the code.
struct ReviewDraftLine: View {
    let pr: ReviewPrModel
    let path: String
    let line: Int
    let actions: ReviewDraftActions
    @State private var open = false

    var body: some View {
        let drafts = inlineDrafts(pr.drafts.value?.drafts ?? [], path: path, headSha: pr.pr.headSha)
            .filter { $0.line == line }
        let accepted = drafts.filter(\.isAccepted).count
        VStack(alignment: .leading, spacing: 6) {
            Button { open.toggle() } label: {
                HStack(spacing: 8) {
                    Image(systemName: open ? "chevron.down" : "chevron.right")
                        .font(.caption2).foregroundStyle(.purple).frame(width: 10)
                    Chip(text: draftCountLabel(drafts.count), color: .purple).fixedSize()
                    Text(drafts.map(\.title).joined(separator: " · ")).lineLimit(1).truncationMode(.tail)
                        .layoutPriority(1)
                    Text(draftSourceLabels(drafts)).foregroundStyle(.secondary).lineLimit(1)
                    if accepted > 0 { Text("\(accepted) accepted").foregroundStyle(.green).fixedSize() }
                    Spacer(minLength: 0)
                }
                .font(.caption)
                .padding(.horizontal, 8)
                .frame(maxWidth: .infinity)
                .frame(height: CodeMetrics.draftRowHeight)
                .background(Color.purple.opacity(0.07))
                .overlay(alignment: .leading) { Rectangle().fill(Color.purple.opacity(0.6)).frame(width: 2) }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityValue(open ? "Expanded" : "Collapsed")
            if open {
                ForEach(drafts) { ReviewDraftCard(pr: pr, draft: $0, actions: actions) }
            }
        }
    }
}

/// One draft: dashed, so it can't be taken for a posted thread, and labelled
/// with what proposed it.
private struct ReviewDraftCard: View {
    let pr: ReviewPrModel
    let draft: ReviewDraft
    let actions: ReviewDraftActions

    private var store: ReviewAnnotationStore { ReviewAnnotationStore.of(pr) }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                Chip(text: "Draft", color: .purple)
                Text("\(draft.label) · \(draft.source)").foregroundStyle(.secondary)
                if draft.isAccepted { Text(acceptedDraftNote(draft)).foregroundStyle(.green) }
            }
            .font(.caption)
            if let text = store.draftEdits[draft.id] {
                GrowingTextEditor(text: Binding(get: { store.draftEdits[draft.id] ?? "" },
                                                set: { store.draftEdits[draft.id] = $0 }),
                                  font: .callout, minHeight: 90, label: "Draft comment")
                HStack(spacing: 8) {
                    Button("Save and accept") {
                        Task { if await actions.answer(pr, draft, .accept(body: text)) { store.draftEdits[draft.id] = nil } }
                    }
                    .buttonStyle(.borderedProminent)
                    .disabled(actions.busy || text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    Button("Cancel") { store.draftEdits[draft.id] = nil }.disabled(actions.busy)
                }
            } else {
                MarkdownText(draft.text)
                HStack(spacing: 8) {
                    if draft.isAccepted {
                        Button("Undo") { answer(.reopen) }
                    } else {
                        Button("Accept") { answer(.accept()) }
                    }
                    Button("Edit") { store.draftEdits[draft.id] = draft.text }
                    Button("Drop") { answer(.drop) }
                }
                .disabled(actions.busy)
            }
        }
        .controlSize(.small)
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.purple.opacity(0.07), in: RoundedRectangle(cornerRadius: 8))
        .overlay(RoundedRectangle(cornerRadius: 8)
            .strokeBorder(Color.purple.opacity(0.6), style: StrokeStyle(lineWidth: 1, dash: [4, 3])))
    }

    private func answer(_ answer: DraftAnswer) {
        Task { _ = await actions.answer(pr, draft, answer) }
    }
}

/// The PR's drafts at a glance: how many are left to answer, posting the
/// accepted ones (one review on GitHub, one thread each on Azure), and the
/// stale ones, whose finding is no longer reported.
struct ReviewDraftsBar: View {
    let context: ReviewTabContext
    let actions: ReviewDraftActions
    @State private var summary = ""

    var body: some View {
        let pr = context.pr
        let counts = ReviewDraftSummary(pr.drafts.value?.drafts ?? [], headSha: pr.pr.headSha)
        if !counts.isEmpty || pr.drafts.error != nil || actions.notice != nil || actions.error != nil {
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 8) {
                    Text("Draft comments").fontWeight(.medium).foregroundStyle(.purple)
                    if pr.drafts.value != nil {
                        Text("\(counts.open) to answer · \(counts.accepted.count) accepted")
                    }
                    if !counts.accepted.isEmpty { postControls(counts.accepted) }
                }
                if let error = pr.drafts.error {
                    HStack(spacing: 8) {
                        ReviewErrorText("Couldn't read the draft comments: \(error)")
                        Button("Retry") { pr.loadDrafts(force: true) }
                    }
                }
                ForEach(counts.stale) { ReviewStaleDraft(context: context, draft: $0, actions: actions) }
                if let error = actions.error { ReviewErrorText(error) }
                if let notice = actions.notice { Text(notice).foregroundStyle(.green) }
            }
            .font(.caption)
            .controlSize(.small)
            .padding(.horizontal, 10)
            .padding(.vertical, 5)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Color.purple.opacity(0.07))
            Divider()
        }
    }

    @ViewBuilder
    private func postControls(_ accepted: [ReviewDraft]) -> some View {
        let edited = acceptedDraftBeingEdited(accepted, edits: ReviewAnnotationStore.of(context.pr).draftEdits)
        let github = context.pr.ref.prProvider == .github
        if github {
            TextField("Review summary (optional)", text: $summary)
                .textFieldStyle(.roundedBorder)
                .accessibilityLabel("Review summary")
        }
        Button(postDraftsLabel(accepted.count, github: github)) {
            Task { if await actions.post(context.pr, shown: accepted, summary: summary) { summary = "" } }
        }
        .buttonStyle(.borderedProminent)
        .disabled(actions.busy || edited != nil)
        if let edited {
            Text("Save or cancel the edit on \(edited.path):\(edited.line) first.").foregroundStyle(.secondary)
        }
    }
}

/// A draft whose finding has moved on. It has no line to hang a card under,
/// so the bar is the one place its whole text can be read.
private struct ReviewStaleDraft: View {
    let context: ReviewTabContext
    let draft: ReviewDraft
    let actions: ReviewDraftActions
    @State private var open = false

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 8) {
                Text("Stale").foregroundStyle(.orange)
                Button("\(draft.path):\(draft.line)") {
                    context.openTab(.diff(prId: context.pr.prId, path: draft.path, revealLine: draft.line))
                }
                .buttonStyle(.link)
                .font(.caption.monospaced())
                Button { open.toggle() } label: {
                    HStack(spacing: 4) {
                        Image(systemName: open ? "chevron.down" : "chevron.right").font(.caption2)
                        Text(draft.title + (draft.editedBody != nil ? " (edited)" : "")).lineLimit(open ? nil : 1)
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityValue(open ? "Expanded" : "Collapsed")
                Button("Drop") { Task { _ = await actions.answer(context.pr, draft, .drop) } }
                    .disabled(actions.busy)
            }
            .foregroundStyle(.secondary)
            if open {
                // Capped so a long finding doesn't push the diff off screen.
                ScrollView {
                    MarkdownText(draft.text).frame(maxWidth: .infinity, alignment: .leading)
                }
                .frame(maxHeight: 320)
                .fixedSize(horizontal: false, vertical: true)
            }
        }
    }
}
