import SwiftUI
import YarvisClient

/// What hangs in one file's code view: its review threads, comments posted
/// this session, the comment composer, the reviewer's questions and answers,
/// and drafted comments. Drafted comments show only in a diff tab. The rest is
/// the same in a file tab, so a thread reads and behaves the same wherever the
/// file is open.
@MainActor
struct ReviewFileAnnotations {
    let context: ReviewTabContext
    let path: String
    /// The head's text, sent with a question so the agent sees what the reader sees.
    let headContent: String
    /// The commits the lines on screen were read at. After a refresh the old
    /// file stays up until the new one loads, so these can trail the PR's.
    let seen: SeenCommits
    /// Providers take line comments only on files the PR changes.
    let canComment: Bool
    /// Nil where drafts don't show, which is everywhere but a changed file's diff.
    var draftActions: ReviewDraftActions?

    var store: ReviewAnnotationStore { ReviewAnnotationStore.of(context.pr) }
    private var threads: [PrThread] { context.pr.detail.value?.reviewThreads ?? [] }
    var split: (inline: [PrThread], outdated: [PrThread]) { splitThreads(threads, path: path) }

    /// Every line with something below it, for the code view to place.
    var slots: [CodeAnnotationSlot] {
        let inline = split.inline
        var pending = store.pendingComments(path: path, threads: inline).map(\.target.anchor)
        if let moved = store.movedToFile[path] { pending.append(moved.anchor) }
        let comments = commentAnchors(threads: inline, pending: pending, composer: store.composers[path]?.anchor)
            .map { CodeAnnotationSlot(kind: .comment, side: $0.side, line: $0.line) }
        let asking = store.asking?.path == path ? store.asking?.endLine : nil
        let insights = insightLines(insightsByPath(context.pr.insights.value ?? [])[path] ?? [], asking: asking)
            .map { CodeAnnotationSlot(kind: .insight, side: .right, line: $0) }
        return comments + insights + draftSlots
    }

    private var draftSlots: [CodeAnnotationSlot] {
        guard draftActions != nil else { return [] }
        let drafts = inlineDrafts(context.pr.drafts.value?.drafts ?? [], path: path, headSha: context.pr.pr.headSha)
        return draftLines(drafts).map { CodeAnnotationSlot(kind: .draft, side: .right, line: $0) }
    }

    func view(for slot: CodeAnnotationSlot) -> AnyView {
        switch slot.kind {
        case .comment:
            let headLines = splitFileLines(headContent)
            return AnyView(ReviewLineCommentBlock(
                pr: context.pr, path: path, anchor: ZoneAnchor(side: slot.side, line: slot.line),
                shown: seen, newLineText: { headLines.indices.contains($0 - 1) ? headLines[$0 - 1] : nil }))
        case .insight:
            return AnyView(ReviewInsightBlock(context: context, path: path, line: slot.line))
        case .draft:
            guard let draftActions else { return AnyView(EmptyView()) }
            return AnyView(ReviewDraftLine(context: context, path: path, line: slot.line, actions: draftActions))
        }
    }

    func perform(_ action: CodeLineAction) {
        store.setNotice(nil, path: path)
        switch action.kind {
        case .comment:
            guard canComment else {
                store.setNotice("Comments go on files the pull request changes.", path: path)
                return
            }
            store.openComposer(path: path, for: action, seen: seen)
        case .ask:
            // An answer is stored against the head's line numbers, so a
            // question about the old file would come back on the wrong lines.
            guard action.side == .right else {
                store.setNotice("Questions are asked about the new version of the file.", path: path)
                return
            }
            store.openAsk(ReviewAsk(path: path, startLine: action.startLine, endLine: action.endLine,
                                    selection: linesText(headContent, start: action.startLine, end: action.endLine),
                                    headSha: seen.headSha))
        }
    }
}

/// Between a file tab's toolbar and its code: why a line action did nothing,
/// a write that failed, and the threads with no line left to hang under,
/// folded behind a count since they are rarely the first thing to read.
struct ReviewAnnotationBar: View {
    let annotations: ReviewFileAnnotations
    var error: String?
    @State private var showOutdated = false

    var body: some View {
        let outdated = annotations.split.outdated
        let notice = annotations.store.notices[annotations.path]
        // While a question is open its composer shows the error instead.
        let error = error ?? (annotations.store.asking == nil ? annotations.store.insightError : nil)
        if notice != nil || error != nil || !outdated.isEmpty {
            VStack(alignment: .leading, spacing: 4) {
                if let notice {
                    HStack(spacing: 6) {
                        Text(notice).foregroundStyle(.secondary)
                        Button {
                            annotations.store.setNotice(nil, path: annotations.path)
                        } label: {
                            Image(systemName: "xmark")
                        }
                        .buttonStyle(.borderless)
                        .help("Dismiss")
                    }
                }
                if let error {
                    Text(error).foregroundStyle(.red)
                }
                if !outdated.isEmpty {
                    DisclosureGroup(isExpanded: $showOutdated) {
                        ScrollView {
                            VStack(alignment: .leading, spacing: 8) {
                                ForEach(keyedThreads(outdated), id: \.key) { _, thread in
                                    PrThreadView(context: annotations.context, thread: thread)
                                }
                            }
                            .padding(.vertical, 4)
                        }
                        .frame(maxHeight: 320)
                    } label: {
                        HStack(spacing: 4) {
                            Text(outdatedThreadsLabel(outdated))
                            let open = outdated.filter { !$0.isResolved }.count
                            if open > 0 {
                                Text("(\(open) open)").foregroundStyle(.orange)
                            }
                        }
                        .foregroundStyle(.secondary)
                    }
                }
            }
            .font(.caption)
            .padding(.horizontal, 10)
            .padding(.vertical, 5)
            .frame(maxWidth: .infinity, alignment: .leading)
            Divider()
        }
    }
}

/// Everything below one line on one side: its threads, this session's
/// comments the provider hasn't echoed, a note when GitHub moved the last
/// comment onto the whole file, and the composer when open.
struct ReviewLineCommentBlock: View {
    let pr: any PrProviderSource
    let path: String
    let anchor: ZoneAnchor
    /// The commits of the code on screen.
    let shown: SeenCommits
    /// Reads a line of the new file, which a suggested change starts from.
    /// Without it there is no Suggest change.
    var newLineText: ((Int) -> String?)?

    private var store: ReviewAnnotationStore { ReviewAnnotationStore.of(pr) }

    var body: some View {
        let inline = splitThreads(pr.detail.value?.reviewThreads ?? [], path: path).inline
        let threads = threadsByAnchor(inline)[anchor] ?? []
        let pending = store.pendingComments(path: path, threads: inline).filter { $0.target.anchor == anchor }
        let moved = store.movedToFile[path].flatMap { $0.anchor == anchor ? $0 : nil }
        let composer = store.composers[path].flatMap { $0.anchor == anchor ? $0 : nil }
        VStack(alignment: .leading, spacing: 8) {
            ForEach(keyedThreads(threads), id: \.key) { _, thread in
                PrThreadView(pr: pr, thread: thread)
            }
            ForEach(pending, id: \.id) { comment in
                VStack(alignment: .leading, spacing: 2) {
                    Text("you · just now").font(.caption.weight(.medium)).foregroundStyle(.tertiary)
                    Text(comment.body).textSelection(.enabled)
                }
                .padding(10)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Color.secondary.opacity(0.06), in: RoundedRectangle(cornerRadius: 8))
            }
            if let moved {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Text("Posted on the whole file instead. GitHub only takes line comments on lines inside the diff, so the comment names \(describeLines(line: moved.line, side: moved.side, startLine: moved.startLine)) at the top.")
                    Button("Dismiss") { store.dismissMoved(path: path) }.buttonStyle(.link)
                }
                .font(.caption)
                .foregroundStyle(.orange)
            }
            if let composer {
                ReviewCommentComposer(
                    label: composerLabel(composer, shown: shown.headSha),
                    // The lines are read from the code on screen, which can be newer than the comment's.
                    suggestion: composer.seen?.headSha != shown.headSha ? nil
                        : newLineText.flatMap { suggestionText(ref: pr.ref, target: composer, lineText: $0) }
                ) { body in
                    try await store.submitComment(pr, path: path, target: composer, body: body)
                } cancel: {
                    store.closeComposer(path: path)
                }
            }
        }
        .onChange(of: inline, initial: true) { _, next in store.settleComments(path: path, threads: next) }
    }
}

/// Threads keyed by id, so a thread keeps its open reply box when others
/// come and go. A provider can leave an id off (Azure does on some
/// threads), and then the thread's position stands in for it.
func keyedThreads(_ threads: [PrThread]) -> [(key: String, thread: PrThread)] {
    var seen = Set<String>()
    return threads.enumerated().map { i, thread in
        let key = thread.id.isEmpty || seen.contains(thread.id) ? "at-\(i)" : thread.id
        seen.insert(key)
        return (key, thread)
    }
}
