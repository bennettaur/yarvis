import Foundation
import Observation
import YarvisClient

/// A diff tab: the file's patch and its version on disk, read on open and on
/// Refresh, with the review comments drawn under their lines.
@MainActor @Observable
final class WorkspaceDiffModel {
    let workspaceRepoId: String
    let path: String
    /// Another worktree's path. Its diff is read-only: comments are filed by
    /// repo and path, so one left here would show on the workspace's own copy.
    let worktree: String?
    private let workspaceId: String
    private let client: YarvisClient
    private unowned let detail: WorkspaceDetailModel

    /// The patch as rows, shown when there's no `document`.
    private(set) var lines: [DiffLine] = []
    /// The diff in the review's code view. Nil when the file on disk can't
    /// be read as text or the patch doesn't rebuild its old version.
    private(set) var document: ReviewCodeDocument?
    private(set) var loaded = false
    private(set) var error: String?
    var split = UserDefaults.standard.bool(forKey: "workspace.diffSplit") {
        didSet {
            UserDefaults.standard.set(split, forKey: "workspace.diffSplit")
            if split != oldValue { rebuild() }
        }
    }
    /// The selected range of new-file lines, while composing a comment.
    var selection: ClosedRange<Int>?
    var draft = ""
    var composeError: String?
    private(set) var saving = false
    /// Showing a markdown file rendered rather than as its diff.
    var preview = false {
        didSet { if preview && !oldValue { loadPreview() } }
    }
    /// The worktree's current copy, read only while the preview shows.
    private(set) var previewFile: WorkspaceFile?
    private(set) var previewError: String?
    private var previewTask: Task<Void, Never>?
    private var tasks: [Task<Void, Never>] = []
    /// What the document was last built from, so a layout change rebuilds it
    /// without reading again.
    private var source: (new: String, patch: String)?
    private var refreshTask: Task<Void, Never>?
    /// Bumped per build, so one overtaken by a newer refresh or layout
    /// change doesn't land after it.
    private var generation = 0
    /// Why the last line action did nothing.
    private(set) var notice: String?

    init(detail: WorkspaceDetailModel, client: YarvisClient, workspaceId: String, workspaceRepoId: String,
         path: String, worktree: String?) {
        self.detail = detail
        self.client = client
        self.workspaceId = workspaceId
        self.workspaceRepoId = workspaceRepoId
        self.path = path
        self.worktree = worktree
        refresh()
    }

    func stop() {
        tasks.forEach { $0.cancel() }
        tasks = []
        previewTask?.cancel()
    }

    var commentable: Bool { worktree == nil }

    var canPreview: Bool { isMarkdownPath(path) }

    var comments: [ReviewComment] { commentable ? detail.comments(repo: workspaceRepoId, path: path) : [] }

    func refresh() {
        // A newer read replaces an older one, which could otherwise answer last.
        refreshTask?.cancel()
        let (client, workspaceId, workspaceRepoId, path, worktree) = (client, workspaceId, workspaceRepoId, path, worktree)
        let task = Task {
            do {
                async let fileRead = try? client.readWorkspaceFile(id: workspaceId, repo: workspaceRepoId, path: path,
                                                                    worktree: worktree)
                let diff = try await client.workspaceDiff(id: workspaceId, repo: workspaceRepoId, path: path,
                                                          worktree: worktree)
                let file = await fileRead
                guard !Task.isCancelled else { return }
                lines = parseUnifiedDiff(diff.patch)
                error = nil
                source = Self.newVersion(file: file, patch: diff.patch).map { ($0, diff.patch) }
                await build()
            } catch {
                if !Task.isCancelled { self.error = error.localizedDescription }
            }
            loaded = true
        }
        refreshTask = task
        tasks.append(task)
        if preview { loadPreview() }
    }

    /// Replaces any read still running, so a slow older one can't land last.
    private func loadPreview() {
        previewTask?.cancel()
        previewTask = Task {
            do {
                let file = try await client.readWorkspaceFile(id: workspaceId, repo: workspaceRepoId, path: path,
                                                              worktree: worktree)
                guard !Task.isCancelled else { return }
                previewFile = file
                previewError = nil
            } catch {
                if !Task.isCancelled { previewError = error.localizedDescription }
            }
        }
    }

    /// The file's text on disk, "" for a deleted file, or nil when the code
    /// view can't show it (binary, too large, not UTF-8, or unreadable).
    private static func newVersion(file: WorkspaceFile?, patch: String) -> String? {
        if patchDeletesFile(patch) { return "" }
        guard let file, file.unreadable == nil else { return nil }
        return file.content
    }

    private func rebuild() {
        tasks.append(Task { await build() })
    }

    private func build() async {
        generation += 1
        let started = generation
        var built: ReviewCodeDocument?
        if let source {
            let (split, path) = (split, path)
            built = await Task.detached(priority: .userInitiated) {
                ReviewCodeDocument.workspaceDiff(new: source.new, patch: source.patch, path: path, split: split)
            }.value
        }
        guard !Task.isCancelled, started == generation else { return }
        document = built
        let lineCount = built?.new.lines.count ?? (lines.compactMap(\.newLine).max() ?? 0)
        selection = clampLineSelection(selection, lineCount: lineCount)
    }

    /// A click on a line's number starts a range there; a shift-click
    /// stretches the range to it.
    func select(line: Int, extend: Bool) {
        select(lines: line...line, extend: extend)
    }

    /// The code view's comment action: a line or a selected range on the
    /// new side. Comments anchor to new-file lines, so the old side has none.
    func perform(_ action: CodeLineAction) {
        guard action.kind == .comment else { return }
        guard action.side == .right else {
            notice = "Comments go on lines of the new version of the file."
            return
        }
        notice = nil
        select(lines: action.startLine...action.endLine, extend: action.extend)
    }

    func dismissNotice() {
        notice = nil
    }

    private func select(lines range: ClosedRange<Int>, extend: Bool) {
        guard commentable else { return }
        if extend, let current = selection {
            selection = min(current.lowerBound, range.lowerBound)...max(current.upperBound, range.upperBound)
        } else {
            selection = range
        }
        composeError = nil
    }

    func cancelComment() {
        selection = nil
        draft = ""
        composeError = nil
    }

    func saveComment() {
        guard let range = selection, !draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
        saving = true
        tasks.append(Task {
            defer { saving = false }
            if let failure = await detail.addComment(repo: workspaceRepoId, path: path, startLine: range.lowerBound,
                                                     endLine: range.upperBound, body: draft) {
                composeError = failure
            } else {
                cancelComment()
            }
        })
    }
}
