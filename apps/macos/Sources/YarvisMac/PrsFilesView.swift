import AppKit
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
    let detail: PrsDetailModel

    var body: some View {
        if let error = detail.files.error {
            Text(error).foregroundStyle(.red).textSelection(.enabled)
        } else if detail.files.value == nil {
            ProgressView("Loading diff…").controlSize(.small)
        } else {
            if let error = detail.viewedError {
                Text(error).font(.caption).foregroundStyle(.red)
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

private struct PrsFileDiff: View {
    let detail: PrsDetailModel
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
                if showPreview { previewBody } else { diffBody }
            }
        }
        .task(id: showPreview ? headSha : nil) { await loadPreview() }
        .background(.quaternary.opacity(0.2), in: RoundedRectangle(cornerRadius: 8))
        .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(Color.secondary.opacity(0.25)))
        .opacity(isViewed ? 0.75 : 1)
    }

    private func header(open: Bool, isViewed: Bool) -> some View {
        let path = file.filename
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
            if let link = prFileURL(prUrl: detail.summary.url, provider: detail.ref.prProvider, headSha: headSha, path: path) {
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
            Button {
                detail.toggleViewed(path)
            } label: {
                Label("Viewed", systemImage: isViewed ? "checkmark.square.fill" : "square")
            }
            .controlSize(.small)
            .tint(isViewed ? .green : nil)
            .disabled(detail.viewed == nil)
            .help(isViewed ? "Mark unviewed" : "Mark viewed")
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 7)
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
            PrsDiffLines(detail: detail, path: file.filename, lines: parseUnifiedDiff(patch))
        } else if loading {
            ProgressView("Loading diff…").controlSize(.small).padding(10)
        } else {
            Text("No textual diff (binary or too large).").font(.caption).foregroundStyle(.secondary).padding(10)
        }
    }
}

/// A patch's lines, with each line's review threads and the comment composer
/// below it. Clicking a line number comments there; shift-clicking another
/// on the same side stretches the comment to a range.
private struct PrsDiffLines: View {
    let detail: PrsDetailModel
    let path: String
    let lines: [DiffLine]

    private var store: ReviewAnnotationStore { ReviewAnnotationStore.of(detail) }

    var body: some View {
        let inline = splitThreads(detail.detail.value?.reviewThreads ?? [], path: path).inline
        let pending = store.pendingComments(path: path, threads: inline).map(\.target.anchor)
            + (store.movedToFile[path].map { [$0.anchor] } ?? [])
        let anchors = Set(commentAnchors(threads: inline, pending: pending, composer: store.composers[path]?.anchor))
        let composer = store.composers[path]
        VStack(alignment: .leading, spacing: 0) {
            ForEach(lines) { line in
                PrsDiffRow(line: line, selection: composer, extendable: composer != nil) { side, number, extend in
                    store.openComposer(path: path, side: side, line: number, extend: extend)
                }
                ForEach(blocks(for: line, anchors: anchors), id: \.self) { anchor in
                    ReviewLineCommentBlock(pr: detail, path: path, anchor: anchor)
                        .padding(.leading, 96)
                        .padding(.trailing, 12)
                        .padding(.vertical, 4)
                        .frame(maxWidth: 820, alignment: .leading)
                }
            }
        }
        .padding(.vertical, 4)
    }

    /// The anchors under a line: its old side, then its new side.
    private func blocks(for line: DiffLine, anchors: Set<ZoneAnchor>) -> [ZoneAnchor] {
        var out: [ZoneAnchor] = []
        if let old = line.oldLine, anchors.contains(ZoneAnchor(side: .left, line: old)) {
            out.append(ZoneAnchor(side: .left, line: old))
        }
        if let new = line.newLine, anchors.contains(ZoneAnchor(side: .right, line: new)) {
            out.append(ZoneAnchor(side: .right, line: new))
        }
        return out
    }
}

private struct PrsDiffRow: View {
    let line: DiffLine
    /// The open comment's lines, highlighted.
    let selection: CommentTarget?
    let extendable: Bool
    let comment: (DiffSide, Int, Bool) -> Void

    var body: some View {
        HStack(alignment: .top, spacing: 0) {
            gutter(line.kind == .removed ? line.oldLine : nil, side: .left, shown: line.oldLine)
            gutter(line.newLine, side: .right, shown: line.newLine)
            Text(marker).frame(width: 16).foregroundStyle(color)
            Text(line.text.isEmpty ? " " : line.text)
                .foregroundStyle(line.kind == .hunk || line.kind == .meta ? .secondary : .primary)
                .textSelection(.enabled)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .font(.system(.caption, design: .monospaced))
        .padding(.vertical, 0.5)
        .background(selected ? Color.accentColor.opacity(0.25) : background)
    }

    /// A line number to click to comment. Only a removed line comments on the
    /// old file; every other line on the new one.
    private func gutter(_ commentable: Int?, side: DiffSide, shown: Int?) -> some View {
        Text(shown.map(String.init) ?? "")
            .frame(width: 40, alignment: .trailing)
            .padding(.trailing, 4)
            .foregroundStyle(.secondary)
            .contentShape(Rectangle())
            .onTapGesture {
                guard let commentable else { return }
                comment(side, commentable, NSEvent.modifierFlags.contains(.shift))
            }
            .help(commentable == nil ? "" : extendable
                ? "Comment on this line — shift-click to extend the open comment to it" : "Comment on this line")
    }

    private var selected: Bool {
        guard let selection else { return false }
        let number = selection.side == .left ? line.oldLine : line.newLine
        guard let number, line.kind != (selection.side == .left ? .added : .removed) else { return false }
        return (selection.startLine ?? selection.line)...selection.line ~= number
    }

    private var marker: String {
        switch line.kind {
        case .added: return "+"
        case .removed: return "-"
        default: return ""
        }
    }

    private var color: Color {
        switch line.kind {
        case .added: return .green
        case .removed: return .red
        default: return .secondary
        }
    }

    private var background: Color {
        switch line.kind {
        case .added: return .green.opacity(0.12)
        case .removed: return .red.opacity(0.12)
        case .hunk: return .secondary.opacity(0.1)
        default: return .clear
        }
    }
}
