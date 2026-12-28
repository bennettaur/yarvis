import Observation
import SwiftUI
import YarvisClient

/// Edits in progress, by draft id. Every diff tab can post every draft of the
/// PR, so each has to know what another has open, and an edit outlives its
/// review workspace being closed for another.
@MainActor @Observable
final class ReviewDraftEdits {
    static let shared = ReviewDraftEdits()

    var byId: [String: DraftEdit] = [:]
}

/// Answers and posting for one PR's drafts, with how the last one went and
/// the summary being written.
@MainActor @Observable
final class ReviewDraftActions {
    private(set) var busy = false
    private(set) var error: String?
    private(set) var notice: String?
    /// The review summary being written, for GitHub.
    var summary = ""

    var edits: [String: DraftEdit] {
        get { ReviewDraftEdits.shared.byId }
        set { ReviewDraftEdits.shared.byId = newValue }
    }

    /// Accepts the text in a draft's editor, and closes it unless more was typed since.
    func saveEdit(_ pr: ReviewPrModel, _ edit: DraftEdit) async {
        let id = edit.shown.id
        guard let saved = await answer(pr, edit.shown, .accept(body: edit.text)) else { return }
        if edits[id]?.text == edit.text { edits[id] = nil } else { edits[id]?.shown = saved }
    }

    /// The saved draft, or nil when it was refused or failed.
    @discardableResult
    func answer(_ pr: ReviewPrModel, _ draft: ReviewDraft, _ answer: DraftAnswer) async -> ReviewDraft? {
        guard !busy else { return nil }
        begin()
        defer { busy = false }
        do {
            let saved = try await pr.client.answerReviewDraft(workspaceId: pr.workspaceId, prId: pr.prId,
                                                              draft: draft, answer)
            pr.draftAnswered(saved)
            return saved
        } catch {
            self.error = error.localizedDescription
            // It may have been refused because the draft on screen is out of date.
            await readAgain(pr)
            return nil
        }
    }

    /// Posts the accepted drafts if they are still the ones `shown`.
    func post(_ pr: ReviewPrModel, shown: [ReviewDraft]) async {
        guard !busy else { return }
        begin()
        defer { busy = false }
        do {
            let result = try await pr.client.postReviewDrafts(workspaceId: pr.workspaceId, prId: pr.prId, shown: shown,
                                                              summary: summary, seen: pr.seen)
            if let failure = result.error {
                error = partlyPostedMessage(result.posted, error: failure)
            } else {
                notice = postedDraftsNotice(result.posted)
                summary = ""
            }
        } catch {
            self.error = draftPostFailure(error)
        }
        // Whatever went up shows on the PR, even when the rest didn't.
        pr.loadDetail(force: true)
        pr.invalidateLastReview()
        // Waited for, so the posted drafts are gone before Post is offered again.
        await readAgain(pr)
    }

    private func readAgain(_ pr: ReviewPrModel) async {
        if let latest = try? await pr.client.reviewDrafts(workspaceId: pr.workspaceId, prId: pr.prId) {
            pr.setDrafts(latest)
        } else {
            pr.loadDrafts(force: true)
        }
    }

    func dismissMessages() {
        error = nil
        notice = nil
    }

    private func begin() {
        busy = true
        dismissMessages()
    }
}

/// A draft's text exactly as it would post. Rendered markdown would hide a
/// link's address, an HTML comment or the language of a code fence.
private struct ReviewDraftText: View {
    let draft: ReviewDraft

    var body: some View {
        Text(verbatim: draft.text)
            .font(.callout)
            .textSelection(.enabled)
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// A line's drafts as one row that opens to the full cards. Closed, it is a
/// fixed height, so only the reviewer's own click moves the code.
struct ReviewDraftLine: View {
    let context: ReviewTabContext
    let path: String
    let line: Int
    let actions: ReviewDraftActions
    @State private var open = false

    var body: some View {
        let pr = context.pr
        let drafts = inlineDrafts(pr.drafts.value?.drafts ?? [], path: path, headSha: pr.pr.headSha)
            .filter { $0.line == line }
        let accepted = drafts.filter(\.isAccepted).count
        let editing = drafts.map(\.id).filter { actions.edits[$0] != nil }
        let stepped = drafts.contains { .draft($0.id) == context.workspace.items.focused }
        VStack(alignment: .leading, spacing: 6) {
            Button { open.toggle() } label: {
                HStack(spacing: 8) {
                    Image(systemName: open ? "chevron.down" : "chevron.right")
                        .font(.caption2).foregroundStyle(.purple).frame(width: 10)
                    Chip(text: draftCountLabel(drafts.count), color: .purple).fixedSize()
                    Text(drafts.map(\.title).joined(separator: " · ")).lineLimit(1).truncationMode(.tail)
                        .layoutPriority(1)
                    Text(draftLabels(drafts)).foregroundStyle(.secondary).lineLimit(1)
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
                ForEach(drafts) { ReviewDraftCard(context: context, draft: $0, actions: actions) }
            }
        }
        // A draft that changes line moves to another row, which would hide its editor.
        .onChange(of: editing, initial: true) { if !editing.isEmpty { open = true } }
        .onChange(of: stepped, initial: true) { if stepped { open = true } }
    }
}

/// One draft: dashed, so it can't be taken for a posted thread, and labelled
/// with what proposed it.
private struct ReviewDraftCard: View {
    let context: ReviewTabContext
    let draft: ReviewDraft
    let actions: ReviewDraftActions
    @FocusState private var typing: Bool

    private var pr: ReviewPrModel { context.pr }

    var body: some View {
        let items = context.workspace.items
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                Chip(text: "Draft", color: .purple)
                Text("\(draft.label) · \(draft.source)").foregroundStyle(.secondary)
                if draft.isAccepted { Text(acceptedDraftNote(draft)).foregroundStyle(.green) }
            }
            .font(.caption)
            if let edit = actions.edits[draft.id] {
                let changed = !draft.isAsShown(edit.shown)
                if changed { changedNote }
                GrowingTextEditor(text: Binding(get: { actions.edits[draft.id]?.text ?? "" },
                                                set: { actions.edits[draft.id]?.text = $0 }),
                                  font: .callout, minHeight: 90, label: "Draft comment")
                    .focused($typing)
                    .onAppear {
                        guard items.typeInto == .draft(draft.id) else { return }
                        items.typeInto = nil
                        typing = true
                    }
                HStack(spacing: 8) {
                    Button("Save and accept") { Task { await actions.saveEdit(pr, edit) } }
                        .buttonStyle(.borderedProminent)
                        .disabled(actions.busy || changed
                            || edit.text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                    Button("Cancel") { actions.edits[draft.id] = nil }.disabled(actions.busy)
                }
            } else {
                ReviewDraftText(draft: draft)
                HStack(spacing: 8) {
                    if draft.isAccepted {
                        Button("Undo") { answer(.reopen) }
                    } else {
                        Button("Accept") { answer(.accept()) }
                    }
                    Button("Edit", action: startEdit)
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
        .reviewItem(.draft(draft.id), in: items, tab: ReviewTabSpec.diff(prId: pr.prId, path: draft.path).id,
                    controls: controls)
    }

    /// The buttons above that a shortcut may press, while they can be clicked.
    private var controls: [ReviewItemControl: () -> Void] {
        guard !actions.busy, actions.edits[draft.id] == nil else { return [:] }
        var controls: [ReviewItemControl: () -> Void] = [.drop: { answer(.drop) }, .edit: startEdit]
        if !draft.isAccepted { controls[.accept] = { answer(.accept()) } }
        return controls
    }

    private var changedNote: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("This draft or the code changed since you started editing. It is now on \(draft.place) and reads:")
                .font(.caption).foregroundStyle(.orange)
            ReviewDraftText(draft: draft)
            Button("Keep my edit") { actions.edits[draft.id]?.shown = draft }.disabled(actions.busy)
        }
        .padding(8)
        .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(Color.orange.opacity(0.6)))
    }

    private func startEdit() {
        actions.edits[draft.id] = DraftEdit(refKey: pr.pr.refKey, draft: draft)
    }

    private func answer(_ answer: DraftAnswer) {
        Task { await actions.answer(pr, draft, answer) }
    }
}

/// The PR's drafts at a glance: how many are left to answer, posting the
/// accepted ones (one review on GitHub, one thread each on Azure), and the
/// stale ones, whose finding is no longer reported.
struct ReviewDraftsBar: View {
    let context: ReviewTabContext
    @Bindable var actions: ReviewDraftActions

    var body: some View {
        let pr = context.pr
        let counts = ReviewDraftSummary(pr.drafts.value?.drafts ?? [], headSha: pr.pr.headSha)
        let homeless = pr.drafts.value.map {
            homelessEdits(actions.edits, drafts: $0.drafts, refKey: pr.pr.refKey, headSha: pr.pr.headSha)
        } ?? []
        if !counts.isEmpty || !homeless.isEmpty || pr.drafts.error != nil || actions.notice != nil || actions.error != nil {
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
                ForEach(homeless, id: \.shown.id) { edit in
                    ReviewHomelessEdit(edit: edit) { actions.edits[edit.shown.id] = nil }
                }
                ForEach(counts.stale) { ReviewStaleDraft(context: context, draft: $0, actions: actions) }
                if actions.error != nil || actions.notice != nil {
                    HStack(spacing: 6) {
                        if let error = actions.error { ReviewErrorText(error) }
                        if let notice = actions.notice { Text(notice).foregroundStyle(.green) }
                        Button { actions.dismissMessages() } label: { Image(systemName: "xmark") }
                            .buttonStyle(.borderless)
                            .help("Dismiss")
                    }
                }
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
        let block = draftPostBlock(accepted, edits: actions.edits)
        let github = context.pr.ref.prProvider == .github
        if github {
            TextField("Review summary (optional)", text: $actions.summary)
                .textFieldStyle(.roundedBorder)
                .accessibilityLabel("Review summary")
                .disabled(actions.busy)
        }
        Button(postDraftsLabel(accepted.count, github: github)) {
            Task { await actions.post(context.pr, shown: accepted) }
        }
        .buttonStyle(.borderedProminent)
        .disabled(actions.busy || block != nil)
        if let block { Text(block).foregroundStyle(.secondary) }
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
                Button(draft.place) {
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
                Button("Drop") { Task { await actions.answer(context.pr, draft, .drop) } }
                    .disabled(actions.busy)
            }
            .foregroundStyle(.secondary)
            if open {
                // Capped so a long finding doesn't push the diff off screen.
                ScrollView {
                    ReviewDraftText(draft: draft)
                }
                .frame(maxHeight: 320)
                .fixedSize(horizontal: false, vertical: true)
            }
        }
    }
}

/// An edit whose draft has no card to edit it in. The typed text is kept here to copy.
private struct ReviewHomelessEdit: View {
    let edit: DraftEdit
    let discard: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 8) {
                Text("The draft you were editing on \(edit.shown.place) is gone or changed. Your text is kept here to copy.")
                    .foregroundStyle(.orange)
                Button("Discard edit", action: discard)
            }
            // Capped so a long edit doesn't push the diff off screen.
            ScrollView {
                Text(verbatim: edit.text).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
            }
            .frame(maxHeight: 320)
            .fixedSize(horizontal: false, vertical: true)
        }
        .padding(8)
        .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(Color.orange.opacity(0.6)))
    }
}
