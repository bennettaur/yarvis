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

    /// True when the answer was saved.
    func answer(_ pr: ReviewPrModel, _ draft: ReviewDraft, _ answer: DraftAnswer) async -> Bool {
        begin()
        defer { busy = false }
        do {
            pr.draftAnswered(try await pr.client.answerReviewDraft(
                workspaceId: pr.workspaceId, prId: pr.prId, draftId: draft.id, answer))
            return true
        } catch {
            self.error = error.localizedDescription
            return false
        }
    }

    /// True when everything accepted went up.
    func post(_ pr: ReviewPrModel, summary: String) async -> Bool {
        begin()
        defer { busy = false }
        var done = false
        do {
            let result = try await pr.client.postReviewDrafts(
                workspaceId: pr.workspaceId, prId: pr.prId, summary: summary, seen: pr.seen)
            if let failure = result.error {
                error = "\(result.posted) posted, then: \(failure)"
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
    @State private var editing: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                Chip(text: "Draft", color: .purple)
                Text("\(draft.label) · \(draft.source)").foregroundStyle(.secondary)
                if draft.isAccepted { Text(acceptedDraftNote(draft)).foregroundStyle(.green) }
            }
            .font(.caption)
            if let text = editing {
                GrowingTextEditor(text: Binding(get: { editing ?? "" }, set: { editing = $0 }),
                                  font: .callout, minHeight: 90, label: "Draft comment")
                HStack(spacing: 8) {
                    Button("Save and accept") {
                        Task { if await actions.answer(pr, draft, .accept(body: text)) { editing = nil } }
                    }
                    .buttonStyle(.borderedProminent)
                    .disabled(actions.busy || text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    Button("Cancel") { editing = nil }
                }
            } else {
                MarkdownText(draft.text)
                HStack(spacing: 8) {
                    if draft.isAccepted {
                        Button("Undo") { answer(.reopen) }
                    } else {
                        Button("Accept") { answer(.accept()) }
                    }
                    Button("Edit") { editing = draft.text }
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
/// accepted ones as one review, and the stale ones, whose finding the latest
/// verification no longer reports.
struct ReviewDraftsBar: View {
    let context: ReviewTabContext
    let actions: ReviewDraftActions
    @State private var summary = ""

    var body: some View {
        let pr = context.pr
        let counts = ReviewDraftSummary(pr.drafts.value?.drafts ?? [], headSha: pr.pr.headSha)
        if pr.drafts.value != nil, !counts.isEmpty || actions.notice != nil || actions.error != nil {
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 8) {
                    Text("Draft comments").fontWeight(.medium).foregroundStyle(.purple)
                    Text("\(counts.open) to answer · \(counts.accepted) accepted")
                    if counts.accepted > 0 { postControls(counts.accepted) }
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
    private func postControls(_ accepted: Int) -> some View {
        let github = context.pr.ref.prProvider == .github
        if github {
            TextField("Review summary (optional)", text: $summary)
                .textFieldStyle(.roundedBorder)
                .accessibilityLabel("Review summary")
        }
        Button(postDraftsLabel(accepted, github: github)) {
            Task { if await actions.post(context.pr, summary: summary) { summary = "" } }
        }
        .buttonStyle(.borderedProminent)
        .disabled(actions.busy)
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
