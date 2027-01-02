import SwiftUI
import YarvisClient

/// Approve, or request changes with comments drafted from the report. It stays
/// at the bottom of the page, so it is in reach wherever the reviewer is.
/// Nothing goes to the PR until they submit.
struct ReviewDecisionPanel: View {
    let context: ReviewTabContext
    let model: ReviewVerificationModel
    /// What the page above shows, for what approving would pass over.
    let page: ReviewPage
    let report: VerificationReport?
    let evidence: [EvidenceItem]?
    let maxHeight: CGFloat

    private enum Mode: String, CaseIterable {
        case approve = "Approve"
        case requestChanges = "Request changes"
    }

    @State private var mode: Mode?
    @State private var approval: ApprovalForm?
    @State private var formHeight: CGFloat = 0

    private var pr: ReviewPrModel { context.pr }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            if mode != nil {
                ScrollView {
                    form.padding(1).background(GeometryReader { Color.clear.preference(key: FormHeight.self, value: $0.size.height) })
                }
                .frame(height: min(formHeight, max(80, maxHeight - 60)))
                .onPreferenceChange(FormHeight.self) { formHeight = $0 }
            }
            HStack(spacing: 8) {
                ForEach(Mode.allCases, id: \.self) { m in
                    Toggle(m.rawValue, isOn: Binding(get: { mode == m }, set: { on in
                        model.clearDecisionMessages()
                        mode = on ? m : nil
                        approval = on && m == .approve ? ApprovalForm(ref: pr.ref, opened: pr.seen) : nil
                    }))
                    .toggleStyle(.button)
                }
            }
            if let error = model.decisionError { ReviewErrorText(error) }
            if let done = model.decisionDone { Text(done).font(.callout).foregroundStyle(.green) }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 10)
        .frame(maxWidth: 900, alignment: .leading)
        .frame(maxWidth: .infinity)
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Decision")
        .reviewItem(.decision(pr.prId), in: context.workspace.items,
                    tab: ReviewTabSpec(kind: .verification, prId: pr.prId).id)
    }

    @ViewBuilder private var form: some View {
        let busy = model.deciding
        switch mode {
        case .approve?:
            if let approval {
                ReviewApproveForm(page: page, busy: busy,
                                  notice: approval.notice(shown: pr.seen.headSha, newCommits: pr.hasNewerCommits)) {
                    model.approve($0, form: approval, pr: pr) { mode = nil }
                }
            }
        case .requestChanges?:
            // GitHub takes a comment only on a file the PR changes; until they are read, any line will do.
            let changed = pr.changedFiles.value.map { Set($0.files.map(\.path)) }
            let drafts = draftComments(report: report, evidence: evidence, currentSections: page.currentSections, changedPaths: changed)
            ReviewRequestChangesForm(
                drafts: drafts, posted: model.postedIds(head: pr.reportSeen.headSha ?? ""),
                inDrafts: postedAsDraft(drafts, drafts: pr.drafts.value?.drafts ?? []),
                draftsUnread: pr.drafts.value == nil, draftsError: pr.drafts.error, busy: busy) {
                    model.requestChanges($0, summary: $1, pr: pr) { mode = nil }
                }
                // Drafts can also be posted from another client.
                .onAppear { pr.loadDrafts(force: true) }
        case nil: EmptyView()
        }
    }
}

private struct FormHeight: PreferenceKey {
    static let defaultValue: CGFloat = 0
    static func reduce(value: inout CGFloat, nextValue: () -> CGFloat) { value = max(value, nextValue()) }
}

private struct ReviewApproveForm: View {
    let page: ReviewPage
    let busy: Bool
    /// Set once the PR has moved on from the commit this form was opened at.
    let notice: String?
    let submit: (String) -> Void
    @State private var text = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let notice { Text(notice).font(.caption).foregroundStyle(.orange) }
            if let warning = approvalWarning(page) { Text(warning).font(.caption).foregroundStyle(.orange) }
            TextField("Optional comment for the author", text: $text, axis: .vertical)
                .lineLimit(2...6)
                .accessibilityLabel("Approval comment")
            Button(busy ? "Approving…" : "Submit approval") { submit(text) }.disabled(busy)
        }
    }
}

/// A TextEditor takes the height it is offered and scrolls inside it, which hides
/// most of a drafted comment, so a hidden copy of the text sets the height.
struct GrowingTextEditor: View {
    @Binding var text: String
    let font: Font
    let minHeight: CGFloat
    let label: String

    var body: some View {
        // The space gives a trailing newline its line. The padding is the editor's
        // own inset plus a scroller, so the copy never wraps later than the editor.
        Text(text + " ")
            .font(font)
            .padding(.leading, 5)
            .padding(.trailing, 20)
            .padding(.bottom, 4)
            .frame(maxWidth: .infinity, minHeight: minHeight, alignment: .topLeading)
            .hidden()
            .overlay(TextEditor(text: $text).font(font).accessibilityLabel(label))
    }
}

private struct ReviewRequestChangesForm: View {
    let drafts: [DraftComment]
    /// Posted by an earlier try, so a retry doesn't repeat them.
    let posted: Set<String>
    /// Posted from the diff as draft comments, so they aren't part of this review.
    let inDrafts: Set<String>
    /// Until the drafts are read, what they already posted isn't known.
    let draftsUnread: Bool
    let draftsError: String?
    let busy: Bool
    let submit: ([DraftComment], String) -> Void
    @State private var ticks: [String: Bool] = [:]
    @State private var edits: [String: String] = [:]
    @State private var typedSummary: String?

    var body: some View {
        let picks = DraftPicks(ticks: ticks, edits: edits, inDrafts: inDrafts)
        let (shown, chosen) = (picks.shown(drafts), picks.chosen(drafts))
        let summary = typedSummary ?? reviewSummary(chosen)
        VStack(alignment: .leading, spacing: 8) {
            if shown.isEmpty {
                Text("The report has nothing to raise. Say what needs changing in the summary below.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            if let draftsError {
                ReviewErrorText("Couldn't read the draft comments, so one you already posted may be ticked here: \(draftsError)")
            }
            ForEach(shown) { d in
                let isPosted = posted.contains(d.id) || inDrafts.contains(d.id)
                VStack(alignment: .leading, spacing: 4) {
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        Toggle("", isOn: Binding(get: { picks.isPicked(d) }, set: { ticks[d.id] = $0 }))
                            .labelsHidden()
                            .disabled(isPosted)
                            .accessibilityLabel(Text(verbatim: "Include \(d.title)"))
                        Text(d.severity.uppercased()).font(.caption2).foregroundStyle(.secondary)
                        Text(d.title).font(.callout)
                        Text(d.source).font(.caption).foregroundStyle(.secondary)
                        if let path = d.path, let line = d.line {
                            Text(verbatim: "\(path):\(line)").font(.caption.monospaced()).foregroundStyle(.secondary).lineLimit(1)
                        } else {
                            Text("in the summary").font(.caption).foregroundStyle(.secondary)
                        }
                        if d.folded {
                            Text(d.rejectedBefore?.folds == true ? "you rejected this" : "disproved by the second opinion")
                                .font(.caption).foregroundStyle(.orange)
                        }
                        if isPosted { Text("posted").font(.caption).foregroundStyle(.green) }
                    }
                    if picks.isPicked(d) && !isPosted {
                        GrowingTextEditor(
                            text: Binding(get: { edits[d.id] ?? d.body }, set: { edits[d.id] = $0 }),
                            font: .caption.monospaced(), minHeight: 60, label: "Comment on \(d.title)")
                    }
                }
            }
            HStack {
                Text("Review summary").font(.caption).foregroundStyle(.secondary)
                Spacer()
                if typedSummary != nil {
                    Button("Draft the summary again from what's ticked") { typedSummary = nil }.buttonStyle(.link).font(.caption)
                }
            }
            GrowingTextEditor(
                text: Binding(get: { summary }, set: { typedSummary = $0 }),
                font: .callout, minHeight: 80, label: "Review summary")
            Button(busy ? "Requesting changes…" : "Request changes\(chosen.isEmpty ? "" : " (\(chosen.count))")") {
                submit(chosen, summary)
            }
            .disabled(busy || (draftsUnread && draftsError == nil)
                || summary.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        }
    }
}
