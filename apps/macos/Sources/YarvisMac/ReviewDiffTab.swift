import SwiftUI
import YarvisClient

/// One changed file as a diff: only the changes, with unchanged stretches
/// folded, and the PR's threads, the reviewer's questions, drafted comments
/// and a comment composer inline. A path the PR doesn't change opens as a
/// plain file, so a link into an untouched file still lands somewhere.
struct ReviewDiffTab: View {
    let context: ReviewTabContext
    let spec: ReviewTabSpec

    var body: some View {
        let pr = context.pr
        let path = spec.path ?? ""
        Group {
            if let changed = pr.changedFiles.value {
                if let file = changed.files.first(where: { $0.path == path }) {
                    ReviewChangedFileDiff(context: context, spec: spec, file: file).id(path)
                } else {
                    ReviewFileTab(context: context, spec: spec)
                }
            } else if let error = pr.changedFiles.error {
                ReviewCodeNote(text: error, error: true)
            } else if pr.pr.headSha == nil {
                ReviewCodeNote(text: "The pull request is still being fetched.")
            } else {
                ReviewCodeNote(text: "Loading changes…", loading: true)
            }
        }
        .onAppear { pr.loadChangedFiles() }
        .onChange(of: pr.pr.headSha) { pr.loadChangedFiles() }
    }
}

private struct ReviewChangedFileDiff: View {
    let context: ReviewTabContext
    let spec: ReviewTabSpec
    let file: ReviewChangedFile

    @State private var wholeFile = false
    @State private var preview = false
    @State private var find = ReviewFindState()
    @State private var reveal = ReviewRevealState()
    @State private var document: ReviewCodeDocument?
    @State private var head: ReviewFileContent?
    /// The commits `head` was read at.
    @State private var seen: SeenCommits?
    @State private var base: ReviewFileContent?
    @State private var loadError: String?
    @State private var attempt = 0
    /// Why the bytes differ when no line does (line endings, final newline).
    @State private var invisibleNote: String?

    private var draftActions: ReviewDraftActions { ReviewAnnotationStore.of(context.pr).draftActions }
    private var path: String { file.path }
    private var hasBase: Bool { file.status != "added" }
    private var hasHead: Bool { file.status != "deleted" }
    private var canPreview: Bool { hasHead && !file.binary && isMarkdownPath(path) }
    private var showPreview: Bool { canPreview && preview }
    private var report: VerificationReport? { context.pr.checklist.value?.report }
    private var mustRead: VerificationMustRead? { report?.mustRead?.first { $0.path == path } }

    var body: some View {
        let pr = context.pr
        // A hidden tab skips the per-render work; the code view keeps what it showed.
        let notes = context.isActive ? fileNotes(report, path: path) : []
        let annotations = ReviewFileAnnotations(context: context, path: path, headContent: head?.content ?? "",
                                                seen: seen ?? pr.pr.seen,
                                                canComment: true, draftActions: draftActions)
        VStack(spacing: 0) {
            toolbar
            Divider()
            if find.shown { ReviewFindBar(state: $find) }
            ReviewDraftsBar(context: context, actions: draftActions)
            ReviewAnnotationBar(annotations: annotations, error: pr.viewedError)
            content(annotations, notes: notes)
        }
        .reviewFindShortcut($find, enabled: context.isActive && document != nil)
        .onAppear {
            pr.loadDetail()
            pr.loadInsights()
            pr.loadTree()
            if pr.viewed == nil { pr.loadViewed() }
        }
        .onChange(of: context.isActive, initial: true) {
            guard context.isActive else { return }
            pr.loadChecklist(force: true)
            pr.loadDrafts(force: true)
        }
        .onChange(of: draftsKey(headSha: pr.pr.headSha, checklist: pr.checklist.value)) { pr.loadDrafts() }
        .onChange(of: spec.revealRequest, initial: true) {
            // The preview has no lines to show.
            if spec.revealLine != nil { preview = false }
            reveal.follow(line: spec.revealLine)
        }
        .task(id: "\(ReviewCodeReads.loadKey(pr.pr)):\(context.diffMode.rawValue):\(attempt)") { await load() }
    }

    @ViewBuilder
    private var toolbar: some View {
        let pr = context.pr
        let viewed = pr.viewed ?? []
        let isViewed = viewed.contains(path)
        let next = nextUnviewed(order: pr.fileOrder, after: path, viewed: viewed)
        let status = reviewFileStatus(file.status)
        HStack(spacing: 10) {
            Group {
                if let old = file.oldPath {
                    Text(old + " → ").foregroundStyle(.secondary) + Text(path)
                } else {
                    Text(path)
                }
            }
            .font(.callout.monospaced())
            .lineLimit(1)
            .truncationMode(.head)
            .help(path)
            Text(status.text).font(.caption).foregroundStyle(status.color)
            if !file.binary { ReviewLineCounts(additions: file.additions, deletions: file.deletions) }
            if let mustRead {
                Button {
                    if let lines = mustRead.lines { reveal.jump(lines.start) }
                } label: {
                    Text("Must read" + (mustRead.lines.map { " · lines \($0.start)–\($0.end)" } ?? ""))
                        .font(.caption2.weight(.medium))
                        .padding(.horizontal, 6)
                        .padding(.vertical, 2)
                        .overlay(RoundedRectangle(cornerRadius: 4).strokeBorder(Color.orange))
                        .foregroundStyle(.orange)
                }
                .buttonStyle(.plain)
                .disabled(mustRead.lines == nil)
                .help(mustRead.reason)
            }
            Spacer(minLength: 8)
            if canPreview { DiffPreviewPicker(preview: $preview) }
            if !showPreview { Toggle("Whole file", isOn: $wholeFile).toggleStyle(.checkbox) }
            if hasHead {
                Button("Open file") { context.openTab(.file(prId: pr.prId, path: path)) }
                    .buttonStyle(.link)
            }
            Toggle("Viewed", isOn: Binding(get: { isViewed }, set: { pr.setViewed(path, $0) }))
                .toggleStyle(.checkbox)
                .disabled(pr.viewed == nil)
            if let next {
                Button(isViewed ? "Next unviewed →" : "Viewed, next →") {
                    context.workspace.viewedAndNext(prId: pr.prId, path: path)
                }
                .help("Mark viewed and open \(next) (⌥V)")
            }
        }
        .controlSize(.small)
        .padding(.horizontal, 10)
        .padding(.vertical, 6)
    }

    @ViewBuilder
    private func content(_ annotations: ReviewFileAnnotations, notes: [FileNote]) -> some View {
        if file.binary || base?.binary == true || head?.binary == true {
            ReviewCodeNote(text: "Binary file — no text diff to show.")
        } else if base?.tooLarge == true || head?.tooLarge == true {
            ReviewCodeNote(text: "This file is too large to show here (\(file.additions) additions, \(file.deletions) deletions).")
        } else if showPreview, let head {
            MarkdownPreview(content: head.content)
        } else if let document, document.new.lines.isEmpty && (document.old?.lines.isEmpty ?? true) {
            ReviewCodeNote(text: "This file is empty.")
        } else if let document {
            if let note = invisibleNote {
                Text(note)
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 4)
                    .frame(maxWidth: .infinity, alignment: .leading)
                Divider()
            }
            ReviewCodeView(
                document: document,
                folded: !wholeFile,
                slots: context.isActive ? annotations.slots : [],
                marks: context.isActive ? reviewLineMarks(mustRead: mustRead, notes: notes) : [:],
                reveal: reveal.reveal,
                annotation: { annotations.view(for: $0) },
                onLineAction: { annotations.perform($0) },
                symbols: reviewCodeSymbols(context, path: path),
                find: find.codeFind,
                onFindCount: { find.count = $0 },
                active: context.isActive,
                composing: annotations.store.composers[path])
        } else if let loadError {
            ReviewCodeNote(text: loadError, error: true) { attempt += 1 }
        } else {
            ReviewCodeNote(text: "Loading file…", loading: true)
        }
    }

    private func load() async {
        guard !file.binary else { return }
        let basePath = file.oldPath ?? path
        do {
            async let baseRead = hasBase ? ReviewCodeReads.file(context, path: basePath, side: .base) : nil
            async let headRead = hasHead ? ReviewCodeReads.file(context, path: path, side: .head) : nil
            let (b, h) = try await (baseRead, headRead)
            // Set together with the document, so the text and commit always match the lines on screen.
            func show() {
                base = b
                head = h
                seen = context.pr.pr.seen.at(head: h?.sha)
                loadError = nil
            }
            // A newer load has replaced this one, so leave what it shows alone.
            if Task.isCancelled { return }
            guard b?.binary != true, h?.binary != true, b?.tooLarge != true, h?.tooLarge != true else { return show() }
            let oldKey = ReviewCodeReads.fileKey(context, path: basePath, side: .base, file: b)
            let newKey = ReviewCodeReads.fileKey(context, path: path, side: .head, file: h)
            let split = context.diffMode == .split
            let (old, new, path) = (b?.content ?? "", h?.content ?? "", path)
            let built = await ReviewCodeCache.shared.document("\(oldKey)|\(newKey)|\(split)") {
                .diff(oldKey: oldKey, old: old, newKey: newKey, new: new, path: path, split: split)
            }
            if Task.isCancelled { return }
            show()
            invisibleNote = built.pairs.contains(where: \.changed) ? nil : invisibleChangeNote(old: old, new: new)
            document = built
        } catch {
            if Task.isCancelled { return }
            loadError = error.localizedDescription
        }
    }
}

/// A whole file at the PR's head, with the same threads, comments and
/// questions as its diff. Comments only go on files the PR changes.
struct ReviewFileTab: View {
    let context: ReviewTabContext
    let spec: ReviewTabSpec

    @State private var reveal = ReviewRevealState()
    @State private var find = ReviewFindState()
    @State private var document: ReviewCodeDocument?
    @State private var head: ReviewFileContent?
    /// The commits `head` was read at.
    @State private var seen: SeenCommits?
    @State private var loadError: String?
    @State private var attempt = 0

    private var path: String { spec.path ?? "" }

    var body: some View {
        let pr = context.pr
        let changedFile = pr.changedFiles.value?.files.first { $0.path == path }
        let annotations = ReviewFileAnnotations(context: context, path: path, headContent: head?.content ?? "",
                                                seen: seen ?? pr.pr.seen,
                                                canComment: changedFile.map { $0.status != "deleted" } ?? false)
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                Text(path).font(.callout.monospaced()).lineLimit(1).truncationMode(.head).help(path)
                if changedFile != nil {
                    Button("Changed in this PR — open diff") { context.openTab(.diff(prId: pr.prId, path: path)) }
                        .buttonStyle(.link)
                }
                Spacer()
            }
            .controlSize(.small)
            .padding(.horizontal, 10)
            .padding(.vertical, 6)
            Divider()
            if find.shown { ReviewFindBar(state: $find) }
            ReviewAnnotationBar(annotations: annotations)
            if pr.pr.headSha == nil {
                ReviewCodeNote(text: "The pull request is still being fetched.")
            } else if let head, head.binary {
                ReviewCodeNote(text: "Binary file — nothing to show.")
            } else if let head, head.tooLarge {
                ReviewCodeNote(text: "This file is too large to show here (\(Int((Double(head.size) / 1024).rounded())) KB).")
            } else if let document, document.new.lines.isEmpty {
                ReviewCodeNote(text: "This file is empty.")
            } else if let document {
                ReviewCodeView(
                    document: document,
                    slots: context.isActive ? annotations.slots : [],
                    reveal: reveal.reveal,
                    annotation: { annotations.view(for: $0) },
                    onLineAction: { annotations.perform($0) },
                    symbols: reviewCodeSymbols(context, path: path),
                    find: find.codeFind,
                    onFindCount: { find.count = $0 },
                    active: context.isActive,
                    composing: annotations.store.composers[path])
            } else if let loadError {
                ReviewCodeNote(text: loadError, error: true) { attempt += 1 }
            } else {
                ReviewCodeNote(text: "Loading file…", loading: true)
            }
        }
        .reviewFindShortcut($find, enabled: context.isActive && document != nil)
        .onAppear {
            pr.loadChangedFiles()
            pr.loadDetail()
            pr.loadInsights()
            pr.loadTree()
        }
        .onChange(of: spec.revealRequest, initial: true) { reveal.follow(line: spec.revealLine) }
        .task(id: "\(ReviewCodeReads.loadKey(pr.pr)):\(path):\(attempt)") { await load() }
    }

    private func load() async {
        guard context.pr.pr.headSha != nil else { return }
        do {
            let file = try await ReviewCodeReads.file(context, path: path, side: .head)
            // Set together with the document, so the text and commit always match the lines on screen.
            func show() {
                head = file
                seen = context.pr.pr.seen.at(head: file.sha)
                loadError = nil
            }
            // A newer load has replaced this one, so leave what it shows alone.
            if Task.isCancelled { return }
            guard !file.binary, !file.tooLarge else { return show() }
            let key = ReviewCodeReads.fileKey(context, path: path, side: .head, file: file)
            let (content, path) = (file.content, path)
            let built = await ReviewCodeCache.shared.document("file:\(key)") {
                .file(key: key, content: content, path: path)
            }
            if Task.isCancelled { return }
            show()
            document = built
        } catch {
            if Task.isCancelled { return }
            loadError = error.localizedDescription
        }
    }
}
