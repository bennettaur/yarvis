import SwiftUI
import YarvisClient

/// The scroll id of a file's diff, which the file list jumps to.
func prFileAnchor(_ path: String) -> String { "file:\(path)" }

/// The changed files as a folder tree, with viewed boxes and comment counts.
/// Clicking a file opens its diff and scrolls there.
struct PrsFileList: View {
    let detail: PrsDetailModel
    let collapse: () -> Void
    @State private var toggledFolders: Set<String> = []

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 6) {
                Button("‹", action: collapse).buttonStyle(.plain).help("Collapse file list")
                if let files = detail.files.value?.files {
                    let viewed = detail.viewed ?? []
                    Text("\(files.filter { viewed.contains($0.filename) }.count)/\(files.count) viewed")
                }
                Spacer()
            }
            .font(.caption)
            .foregroundStyle(.secondary)
            .padding(8)
            Divider()
            content
        }
    }

    @ViewBuilder
    private var content: some View {
        if let error = detail.files.error {
            Text(error).foregroundStyle(.red).padding(8)
            Spacer()
        } else if let files = detail.files.value?.files {
            if files.isEmpty {
                Text("No file changes.").foregroundStyle(.secondary).padding(8)
                Spacer()
            } else {
                let counts = prFileCommentCounts(detail.detail.value?.reviewThreads ?? [])
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: 1) {
                        ForEach(visibleTreeRows(detail.fileTree, startsOpen: true, toggled: toggledFolders)) { row in
                            if row.node.children != nil {
                                folderRow(row)
                            } else if let file = detail.filesByPath[row.node.path] {
                                PrsFileRow(detail: detail, file: file, name: row.node.name, depth: row.depth,
                                           commentCount: counts[file.filename] ?? 0)
                            }
                        }
                    }
                    .padding(6)
                }
            }
        } else {
            ProgressView("Loading files…").controlSize(.small).padding(8)
            Spacer()
        }
    }

    private func folderRow(_ row: FileTreeRow) -> some View {
        let open = !toggledFolders.contains(row.node.path)
        return Button {
            if toggledFolders.remove(row.node.path) == nil { toggledFolders.insert(row.node.path) }
        } label: {
            HStack(spacing: 4) {
                Image(systemName: open ? "chevron.down" : "chevron.right").font(.caption2)
                Text(row.node.name).font(.caption.monospaced())
                Spacer(minLength: 0)
            }
            .foregroundStyle(.secondary)
            .padding(.leading, CGFloat(row.depth) * 12)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .padding(.vertical, 2)
    }
}

private struct PrsFileRow: View {
    let detail: PrsDetailModel
    let file: PrFile
    let name: String
    let depth: Int
    let commentCount: Int
    @State private var hovering = false

    var body: some View {
        let isViewed = detail.viewed?.contains(file.filename) ?? false
        HStack(spacing: 6) {
            Toggle("", isOn: Binding(get: { isViewed }, set: { _ in detail.toggleViewed(file.filename) }))
                .toggleStyle(.checkbox)
                .labelsHidden()
                .disabled(detail.viewed == nil)
                .help(isViewed ? "Mark unviewed" : "Mark viewed")
            Button {
                detail.jump(to: file.filename)
            } label: {
                HStack(spacing: 6) {
                    Text(prFileStatusLetter(file.status))
                        .foregroundStyle(PrsFileRow.statusColor(file.status))
                    Text(name).strikethrough(isViewed).foregroundStyle(isViewed ? .secondary : .primary)
                        .lineLimit(1).truncationMode(.middle)
                    Spacer(minLength: 0)
                    if commentCount > 0 {
                        Label("\(commentCount)", systemImage: "text.bubble").labelStyle(.titleAndIcon)
                            .foregroundStyle(.blue)
                    }
                    if file.additions + file.deletions > 0 {
                        Text("+\(file.additions)").foregroundStyle(.green)
                        Text("−\(file.deletions)").foregroundStyle(.red)
                    }
                }
                .font(.caption.monospaced())
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .help(file.filename)
            if hovering { CopyButton(text: file.filename, help: "Copy path \(file.filename)") }
        }
        .padding(.leading, CGFloat(depth) * 12 + 4)
        .padding(.trailing, 4)
        .padding(.vertical, 2)
        .background(detail.selectedFile == file.filename ? Color.secondary.opacity(0.15) : .clear,
                    in: RoundedRectangle(cornerRadius: 4))
        .opacity(isViewed ? 0.6 : 1)
        .onHover { hovering = $0 }
    }

    static func statusColor(_ status: String) -> Color {
        switch status {
        case "added": return .green
        case "removed": return .red
        case "modified": return .orange
        case "renamed": return .blue
        default: return .secondary
        }
    }
}

/// Every changed file's diff, in the list's order. Viewed files start folded.
struct PrsFileDiffs: View {
    @Bindable var detail: PrsDetailModel

    var body: some View {
        if let error = detail.files.error {
            Text(error).foregroundStyle(.red).textSelection(.enabled)
        } else if detail.files.value == nil {
            ProgressView("Loading diff…").controlSize(.small)
        } else {
            if let error = detail.viewedError {
                Text(error).font(.caption).foregroundStyle(.red)
            }
            HStack {
                Spacer()
                Picker("Diff layout", selection: $detail.splitDiff) {
                    Text("Unified").tag(false)
                    Text("Split").tag(true)
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .fixedSize()
                .controlSize(.small)
            }
            .background {
                // Invisible: it only holds the Cmd-F shortcut.
                Button("Find") { detail.openFind() }
                    .keyboardShortcut("f", modifiers: .command)
                    .opacity(0)
                    .frame(width: 0, height: 0)
                    .accessibilityHidden(true)
            }
            LazyVStack(alignment: .leading, spacing: 10) {
                ForEach(detail.fileOrder, id: \.self) { path in
                    if let file = detail.filesByPath[path] {
                        PrsFileDiff(detail: detail, file: file).id(prFileAnchor(path))
                    }
                }
            }
        }
    }
}

/// Lands a jump from the file list on the file's diff. Files open and
/// measure their code as they come into view, which moves the target, so
/// the scroll is asked for again until the page has settled. A jump lands
/// once, so coming back to the page doesn't scroll to it again.
@MainActor
func landPrFileJump(_ detail: PrsDetailModel, proxy: ScrollViewProxy) async {
    guard let request = detail.jumpRequest, detail.landedJump != request.nonce else { return }
    detail.landedJump = request.nonce
    // About a second in all: long enough for nearby files to measure, short
    // enough not to fight the reader scrolling on.
    let pausesMs: [UInt64] = [0, 50, 150, 300, 500]
    for pause in pausesMs {
        if pause > 0 { try? await Task.sleep(nanoseconds: pause * 1_000_000) }
        guard !Task.isCancelled else { return }
        withAnimation(nil) { proxy.scrollTo(prFileAnchor(request.path), anchor: .top) }
    }
}

private struct PrsFileDiff: View {
    @Bindable var detail: PrsDetailModel
    let file: PrFile
    @State private var preview = false
    @State private var previewText: String?
    @State private var previewError: String?

    private var headSha: String { detail.files.value?.headSha ?? detail.detail.value?.headSha ?? "" }
    /// A removed file has no new version to render, and without a head commit
    /// there is nothing to read the file at.
    private var canPreview: Bool { isMarkdownPath(file.filename) && file.status != "removed" && !headSha.isEmpty }
    private var showPreview: Bool { canPreview && preview }

    var body: some View {
        let path = file.filename
        let isViewed = detail.viewed?.contains(path) ?? false
        let open = detail.isOpen(path)
        VStack(alignment: .leading, spacing: 0) {
            header(open: open, isViewed: isViewed)
            if open {
                Divider()
                if showPreview {
                    previewBody
                } else {
                    if detail.find.shown && detail.findPath == path { ReviewFindBar(state: $detail.find) }
                    diffBody
                }
            }
        }
        .task(id: showPreview ? headSha : nil) { await loadPreview() }
        .background(.quaternary.opacity(0.2), in: RoundedRectangle(cornerRadius: 8))
        .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(Color.secondary.opacity(0.25)))
        // The code view draws a square background; this keeps the card's corners round.
        .clipShape(RoundedRectangle(cornerRadius: 8))
        .opacity(isViewed ? 0.75 : 1)
    }

    private func header(open: Bool, isViewed: Bool) -> some View {
        let path = file.filename
        let whole = detail.wholeFiles.contains(path)
        return HStack(spacing: 8) {
            Button {
                detail.setOpen(path, !open)
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: open ? "chevron.down" : "chevron.right").font(.caption2)
                    Text(path).font(.callout.monospaced()).strikethrough(isViewed)
                        .foregroundStyle(isViewed ? .secondary : .primary)
                        .lineLimit(1).truncationMode(.head)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            CopyButton(text: path, help: "Copy path \(path)")
            if let link = fileLink {
                CopyButton(text: link, help: "Copy the \(detail.ref.providerName) link to \(path)")
            }
            if file.additions + file.deletions > 0 {
                Text("+\(file.additions)").font(.caption).foregroundStyle(.green)
                Text("−\(file.deletions)").font(.caption).foregroundStyle(.red)
            }
            if file.status != "modified" {
                Text(file.status).font(.caption).foregroundStyle(.secondary)
            }
            Spacer()
            if open && canPreview { DiffPreviewPicker(preview: $preview) }
            if open && !showPreview {
                Button {
                    detail.openFind(path)
                } label: {
                    Image(systemName: "magnifyingglass")
                }
                .buttonStyle(.borderless)
                .help("Find in file (⌘F)")
                if file.canShowWholeFile {
                    Toggle("Whole file", isOn: Binding(
                        get: { whole },
                        set: { if $0 { detail.wholeFiles.insert(path) } else { detail.wholeFiles.remove(path) } }))
                        .toggleStyle(.button)
                        .help(whole ? "Show only the changed parts" : "Show the whole file")
                }
            }
            Button {
                detail.toggleViewed(path)
            } label: {
                Label("Viewed", systemImage: isViewed ? "checkmark.square.fill" : "square")
            }
            .tint(isViewed ? .green : nil)
            .disabled(detail.viewed == nil)
            .help(isViewed ? "Mark unviewed" : "Mark viewed")
        }
        .controlSize(.small)
        .padding(.horizontal, 10)
        .padding(.vertical, 7)
    }

    private var fileLink: String? {
        prFileURL(prUrl: detail.summary.url, provider: detail.ref.prProvider, headSha: headSha, path: file.filename)
    }

    @ViewBuilder
    private var previewBody: some View {
        if let previewError {
            Text("Could not load this file: \(previewError)").font(.caption).foregroundStyle(.red).padding(10)
        } else if let previewText {
            MarkdownPreview(content: previewText, scrolls: false)
        } else {
            ProgressView("Loading file…").controlSize(.small).padding(10)
        }
    }

    private func loadPreview() async {
        guard showPreview else { return }
        // A new head's text replaces the old one's, so the old render doesn't stand in meanwhile.
        previewText = nil
        previewError = nil
        do {
            let text = try await detail.client.prFileContent(detail.ref, path: file.filename, sha: headSha)
            guard !Task.isCancelled else { return }
            previewText = text
        } catch {
            if !Task.isCancelled { previewError = error.localizedDescription }
        }
    }

    @ViewBuilder
    private var diffBody: some View {
        let (loaded, loading, error) = detail.diff(file.filename)
        if let error {
            Text(error).font(.caption).foregroundStyle(.red).padding(10)
        } else if let patch = loaded?.patch, !patch.isEmpty {
            PrsFileCode(detail: detail, file: file, patch: patch, headSha: headSha)
        } else if loading {
            ProgressView("Loading diff…").controlSize(.small).padding(10)
        } else {
            HStack(spacing: 8) {
                Text("No textual diff (binary or too large).").foregroundStyle(.secondary)
                if let link = fileLink, let url = URL(string: link) {
                    Link("Open on \(detail.ref.providerName)", destination: url)
                }
            }
            .font(.caption)
            .padding(10)
        }
    }
}

/// One file's patch in the review code view, sized to its rows so the
/// page scrolls through every file. The file's text at the head is read
/// too, for syntax colours and the unchanged code between hunks.
private struct PrsFileCode: View {
    let detail: PrsDetailModel
    let file: PrFile
    let patch: String
    let headSha: String

    @State private var document: ReviewCodeDocument?
    @State private var hasWholeFile = false
    @State private var height: CGFloat?

    private var path: String { file.filename }
    private var store: ReviewAnnotationStore { ReviewAnnotationStore.of(detail) }

    var body: some View {
        let whole = detail.wholeFiles.contains(path)
        let finding = detail.find.shown && detail.findPath == path
        VStack(alignment: .leading, spacing: 0) {
            if let notice = store.notices[path] {
                Text(notice).font(.caption).foregroundStyle(.secondary).padding(.horizontal, 10).padding(.vertical, 4)
            }
            if whole, document != nil, !hasWholeFile {
                Text("The whole file couldn't be read, so only the changes show.")
                    .font(.caption).foregroundStyle(.secondary).padding(.horizontal, 10).padding(.vertical, 4)
            }
            if let document {
                ReviewCodeView(
                    document: document,
                    folded: !whole,
                    slots: slots,
                    annotation: { slot in
                        AnyView(ReviewLineCommentBlock(pr: detail, path: path,
                                                       anchor: ZoneAnchor(side: slot.side, line: slot.line),
                                                       newLineText: { document.new.line($0) }))
                    },
                    onLineAction: { perform($0) },
                    canAsk: false,
                    find: finding ? detail.find.codeFind : nil,
                    onFindCount: { count in if detail.findPath == path { detail.find.count = count } },
                    commentsOnNumberClick: true,
                    composing: store.composers[path],
                    fitsContent: true,
                    onContentHeight: { height = $0 })
                    .frame(height: height ?? estimatedHeight(document))
            } else {
                ProgressView("Loading diff…").controlSize(.small).padding(10)
            }
        }
        .task(id: "\(headSha):\(detail.splitDiff):\(patch.hashValue)") { await load() }
    }

    /// A first guess at the rows' height, so the page doesn't jump far when they're measured.
    private func estimatedHeight(_ document: ReviewCodeDocument) -> CGFloat {
        CGFloat(min(document.pairs.count, file.additions + file.deletions + 12)) * CodeMetrics.lineHeight
    }

    private var slots: [CodeAnnotationSlot] {
        let inline = splitThreads(detail.detail.value?.reviewThreads ?? [], path: path).inline
        let pending = store.pendingComments(path: path, threads: inline).map(\.target.anchor)
            + (store.movedToFile[path].map { [$0.anchor] } ?? [])
        return commentAnchors(threads: inline, pending: pending, composer: store.composers[path]?.anchor)
            .map { CodeAnnotationSlot(kind: .comment, side: $0.side, line: $0.line) }
    }

    private func perform(_ action: CodeLineAction) {
        guard action.kind == .comment else { return }
        store.setNotice(nil, path: path)
        store.openComposer(path: path, side: action.side, line: action.startLine, extend: action.extend)
        if action.endLine > action.startLine {
            store.openComposer(path: path, side: action.side, line: action.endLine, extend: true)
        }
    }

    /// Shows the patch straight away, then the whole-file version once the head's text is in.
    private func load() async {
        let split = detail.splitDiff
        // The patch is in the key: on Azure the head can be read from the
        // detail while the patch was read at another commit.
        let key = "pr:\(detail.ref.key):\(headSha):\(patch.hashValue):\(path)"
        // Plain values, for the cache's closures that run off the main actor.
        let (patch, path, client, ref, sha) = (patch, path, detail.client, detail.ref, headSha)
        let patchOnly = await prDocument(key: key, patch: patch, head: nil, path: path, split: split)
        if Task.isCancelled { return }
        document = patchOnly.document
        hasWholeFile = false
        guard file.hasHeadVersion, !headSha.isEmpty else { return }
        guard let head: String = try? await ReviewCodeCache.shared.value("prfile:\(key)", {
            try await client.prFileContent(ref, path: path, sha: sha)
        }) else { return }
        let whole = await prDocument(key: key, patch: patch, head: head, path: path, split: split)
        guard !Task.isCancelled, whole.complete else { return }
        document = whole.document
        hasWholeFile = true
    }
}

extension PrFile {
    /// False for a deleted file, which has no text at the PR's head.
    var hasHeadVersion: Bool { status != "removed" }
    /// Whether "Whole file" can show more than the patch already does.
    var canShowWholeFile: Bool { status != "added" && status != "removed" }
}

/// A PR file's code view document, built off the main thread and cached.
/// `complete` is false when `head` was nil or didn't match the patch.
@MainActor
private func prDocument(key: String, patch: String, head: String?, path: String,
                        split: Bool) async -> (document: ReviewCodeDocument, complete: Bool) {
    let wholeId = "\(key):whole:\(split)"
    let id = head == nil ? "\(key):patch:\(split)" : wholeId
    let document = await ReviewCodeCache.shared.document(id) {
        let diff = patchDiff(patch, head: head, layout: split ? .split : .unified)
        let language = languageForPath(path)
        let tag = diff.complete ? "whole" : "patch"
        // Named for what was built, which is the patch alone when the head didn't match.
        return ReviewCodeDocument(
            id: "\(key):\(tag):\(split)", mode: split ? .split : .unified,
            old: CodeLines(key: "\(key):old:\(tag)", lines: diff.old, language: language),
            new: CodeLines(key: "\(key):new:\(tag)", lines: diff.new, language: language),
            pairs: diff.pairs)
    }
    return (document, document.id == wholeId)
}
