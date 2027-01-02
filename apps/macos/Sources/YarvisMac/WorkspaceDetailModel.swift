import AppKit
import Foundation
import Observation
import YarvisClient

/// A tab in the main area beside the side panel. The terminal surface is
/// always first; diffs, editors and setup logs open beside it.
enum WorkspaceTab: Hashable, Identifiable {
    case terminals
    /// `worktree` is nil for the workspace's own worktree, else another
    /// worktree's absolute path.
    case diff(repo: String, path: String, worktree: String?)
    case editor(repo: String, path: String, worktree: String?)
    case setupLog(repo: String)
    /// The repo's run script in its own terminal (`ws-run:<repoId>`).
    case run(repo: String)
    /// The agent team's terminals.
    case teammates

    var id: Self { self }
}

enum WorkspaceSideTab: String, CaseIterable, Identifiable {
    case files = "All files"
    case changed = "Changed"
    case comments = "Comments"
    case checks = "PR checks"
    case stack = "Stack"

    var id: String { rawValue }
}

/// One open workspace. Made fresh each time a workspace is selected, so a
/// closed agent tab or an auto-start already done applies only to that
/// visit, and reopening the workspace brings the agent back.
///
/// Once stopped it must not touch the workspace's terminal surface, which the
/// next visit's model shares: every task it starts is cancelled, and anything
/// that lands after a cancel checks `stopped` first.
@MainActor @Observable
final class WorkspaceDetailModel {
    let id: String
    // Weak: a load can finish after sign-out has dropped the page.
    private(set) weak var page: WorkspacesModel?
    unowned let app: AppModel
    let client: YarvisClient

    var detail: WorkspaceDetail?
    /// Set when the first load failed; later poll failures keep the last detail.
    var loadError: String?
    /// The last header action's failure: rename, link, archive and the like.
    var actionError: String?
    /// False while the header shows only what the list row knew.
    private(set) var detailLoaded = false
    /// The agent team, last read while its tab was showing.
    private(set) var teammates: Teammates?
    /// Why the last read failed, shown only until a list has been read.
    private(set) var teammatesError: String?
    var showArchive = false
    var showLinkWork = false
    /// Archive was picked from the list before the detail loaded: the sheet
    /// waits for it, so it offers the linked issues to close.
    private var archiveWhenLoaded = false

    // Agent: see WorkspaceDetailModel+Agent.swift.
    var agent = WorkspaceAgentState()
    var liveHarness: AgentHarness?
    var agentConfig = AgentConfig.fallback
    var agentConfigError: String?
    var pickedHarness: String?
    var agentError: String?
    var startingAgent = false

    // Provisioning
    /// The live provision log; nil when no provision stream is open.
    private(set) var provisionLog: String?
    var provisionError: String?
    var ignoreError: String?
    private var autoProvisioned = false
    private var setupLogOpened = false
    private var provisionTask: Task<Void, Never>?

    // PRs
    private(set) var sync: [String: SyncStatus] = [:]
    private(set) var detectNote: (text: String, isError: Bool)?
    private(set) var detecting = false
    var prErrors: [String: String] = [:]

    // Main tabs
    private(set) var tabs = SplitTabs(WorkspaceTab.terminals)
    private(set) var diffs: [WorkspaceTab: WorkspaceDiffModel] = [:]
    private(set) var editors: [WorkspaceTab: WorkspaceEditorModel] = [:]
    /// Run terminals by workspace repo id, once `pty_exists` has answered.
    private(set) var runs: [String: TerminalController] = [:]
    /// A pane to bring into view once the surface has it, such as the agent
    /// before its first liveness answer.
    var pendingFocus: String?
    private(set) var surface: TerminalSurfaceModel?

    // Side panel
    var sideTab: WorkspaceSideTab = .changed {
        didSet { spawn { await self.refreshSide() } }
    }
    private var pickedSide: SideSelection?
    private(set) var worktrees: [WorktreeListing] = []
    private(set) var worktreeListingFailed = false
    /// Keyed by `SideSelection.value`, with each list's tree built once.
    private(set) var changes: [String: [ChangedFile]] = [:]
    private(set) var changeTrees: [String: [FileTreeNode]] = [:]
    private(set) var files: [String: [String]] = [:]
    private(set) var fileTrees: [String: [FileTreeNode]] = [:]
    private(set) var sideError: String?
    private(set) var comments: [ReviewComment] = []
    var commentsError: String?
    /// One reader per repo PR whose review threads the Comments tab lists.
    private(set) var prThreadSources: [WorkspacePrThreadsSource] = []

    private(set) var stopped = false
    private var polls: [Task<Void, Never>] = []
    private var oneOffs: [UUID: Task<Void, Never>] = [:]
    /// Bumped per detail read, so an older answer that lands last is dropped.
    private var detailGeneration = 0

    init(page: WorkspacesModel, app: AppModel, client: YarvisClient, id: String) {
        self.page = page
        self.app = app
        self.client = client
        self.id = id
        // The list row paints the header while the detail loads.
        if let row = page.workspaces.first(where: { $0.id == id }) {
            detail = WorkspaceDetail(id: row.id, name: row.name, status: row.status, rootPath: row.rootPath,
                                     summary: row.summary, mergedPrUrl: row.mergedPrUrl, error: row.error,
                                     codeInContainer: row.codeInContainer ?? false)
        }
        start()
    }

    func stop() {
        stopped = true
        polls.forEach { $0.cancel() }
        polls = []
        oneOffs.values.forEach { $0.cancel() }
        oneOffs = [:]
        provisionTask?.cancel()
        runs.values.forEach { $0.stop() }
        runs = [:]
        surface?.onClosePinned = nil
    }

    /// Runs `body` as a task that `stop()` cancels.
    func spawn(_ body: @escaping @MainActor () async -> Void) {
        guard !stopped else { return }
        let key = UUID()
        oneOffs[key] = Task { [weak self] in
            await body()
            self?.oneOffs[key] = nil
        }
    }

    private func start() {
        spawn { await self.loadAgentConfig() }
        reload()
        polls = [
            poll(immediately: false, every: { [weak self] in
                self?.detail?.isTearingDown == true ? .seconds(2) : .seconds(20)
            }) { [weak self] in await self?.refreshDetail(background: true) },
            poll(every: .seconds(4)) { [weak self] in
                guard let self, self.detail?.isActive == true else { return }
                await self.refreshAgent()
            },
            poll(every: .seconds(5)) { [weak self] in await self?.refreshSide() },
            poll(every: .seconds(5)) { [weak self] in await self?.refreshComments() },
            poll(every: .seconds(30)) { [weak self] in await self?.refreshSync() },
            poll(every: .seconds(15)) { [weak self] in await self?.refreshWorktrees() },
        ]
    }

    private func poll(immediately: Bool = true, every interval: Duration,
                      _ body: @escaping @MainActor () async -> Void) -> Task<Void, Never> {
        poll(immediately: immediately, every: { interval }, body)
    }

    /// Runs `body` every `interval` (and at once, unless told not to) while
    /// the page is on screen. The interval is read before each wait, for a
    /// poll that speeds up during a teardown.
    private func poll(immediately: Bool = true, every interval: @escaping @MainActor () -> Duration,
                      _ body: @escaping @MainActor () async -> Void) -> Task<Void, Never> {
        Task { [weak self] in
            var first = immediately
            while !Task.isCancelled {
                if !first { try? await Task.sleep(for: interval()) }
                first = false
                guard let self, !Task.isCancelled, !self.stopped else { return }
                if self.page?.pageVisible == true { await body() }
            }
        }
    }

    /// The page came back on screen: read what may have changed while it wasn't.
    func appeared() {
        spawn {
            await self.refreshDetail(background: true)
            await self.refreshSide()
        }
    }

    func reload() {
        spawn { await self.refreshDetail(background: false) }
    }

    // MARK: Loading

    var summary: WorkspaceSummary? { detail?.summaryRow }

    var repoNames: (String) -> String? {
        let repos = detail?.repos ?? []
        return { workspaceRepoId in repos.count > 1 ? repos.first { $0.id == workspaceRepoId }?.repo.name : nil }
    }

    func repo(_ workspaceRepoId: String) -> WorkspaceRepoDetail? {
        detail?.repos.first { $0.id == workspaceRepoId }
    }

    func refreshDetail(background: Bool) async {
        detailGeneration += 1
        let generation = detailGeneration
        do {
            let fresh = try await client.workspace(id: id, viewing: page?.userIsLooking ?? false)
            guard !stopped, generation == detailGeneration else { return }
            let changedStatus = detail != nil && detail?.status != fresh.status
            if fresh != detail { detail = fresh }
            detailLoaded = true
            loadError = nil
            ensureSurface()
            afterDetailLoad()
            if archiveWhenLoaded {
                archiveWhenLoaded = false
                if !fresh.isArchived { showArchive = true }
            }
            if changedStatus { await page?.refresh(background: true) }
        } catch {
            guard !stopped, generation == detailGeneration else { return }
            if !background || !detailLoaded { loadError = error.localizedDescription }
            // An archive asked for from the list shouldn't pop up on a much later Retry.
            if !detailLoaded { archiveWhenLoaded = false }
        }
    }

    private func afterDetailLoad() {
        guard let detail else { return }
        if detail.status == "creating", provisionLog == nil, !autoProvisioned {
            autoProvisioned = true
            provision()
        }
        if let failed = setupLogToAutoOpen(detail, alreadyOpened: setupLogOpened) {
            setupLogOpened = true
            openTab(.setupLog(repo: failed.id))
        }
        updatePinned()
    }

    // MARK: Side panel

    /// What the side panel reads: the picked repo and worktree while that
    /// repo is ready, else the first ready repo's own worktree.
    var side: SideSelection? {
        let ready = detail?.readyRepos ?? []
        if let picked = pickedSide, ready.contains(where: { $0.id == picked.workspaceRepoId }) { return picked }
        return ready.first.map { SideSelection(workspaceRepoId: $0.id) }
    }

    var sideRepo: WorkspaceRepoDetail? { side.flatMap { repo($0.workspaceRepoId) } }
    var sideWorktree: String? { side?.worktree }

    /// The side panel's repo and worktree as one picker value.
    var sideSelection: String {
        get { side?.value ?? "" }
        set {
            guard let picked = SideSelection(value: newValue), picked != side else { return }
            pickedSide = picked
            spawn { await self.refreshSide() }
        }
    }

    /// The selectable worktrees, the workspace's own first in each repo.
    func worktreeOptions(_ repo: WorkspaceRepoDetail) -> [WorktreeListing.Worktree] {
        let listed = worktrees.first { $0.workspaceRepoId == repo.id }?.worktrees.filter { !$0.primary } ?? []
        return [WorktreeListing.Worktree(path: "", branch: repo.branch, primary: true)] + listed
    }

    private func refreshWorktrees() async {
        guard detail?.isActive == true else { return }
        do {
            let listed = try await client.workspaceWorktrees(id: id)
            guard !stopped else { return }
            if listed != worktrees { worktrees = listed }
            worktreeListingFailed = listed.contains { $0.error != nil }
            if let current = side, current.keepingListed(listed) != current {
                pickedSide = current.keepingListed(listed)
                await refreshSide()
            }
        } catch {
            if !stopped { worktreeListingFailed = true }
        }
    }

    /// The Retry beside a failed Changes or All files list.
    func retrySide() {
        sideError = nil
        spawn { await self.refreshSide() }
    }

    private func refreshSide() async {
        guard let selection = side else { return }
        let key = selection.value
        let tab = sideTab
        do {
            switch tab {
            case .changed:
                let fresh = try await client.workspaceChanges(id: id, repo: selection.workspaceRepoId,
                                                              worktree: selection.worktree)
                guard !stopped else { return }
                if fresh != changes[key] {
                    changes[key] = fresh
                    changeTrees[key] = buildFileTree(fresh.map(\.path))
                }
            case .files:
                let fresh = try await client.workspaceFiles(id: id, repo: selection.workspaceRepoId,
                                                            worktree: selection.worktree)
                guard !stopped else { return }
                if fresh != files[key] {
                    files[key] = fresh
                    fileTrees[key] = buildFileTree(fresh)
                }
            case .comments, .checks, .stack:
                return
            }
            if sideError != nil { sideError = nil }
        } catch {
            // A poll that fails keeps what is on screen; only an empty view says why.
            guard !stopped else { return }
            let empty = tab == .changed ? changes[key] == nil : files[key] == nil
            if empty { sideError = error.localizedDescription }
        }
    }

    func refreshComments() async {
        do {
            let fresh = try await client.reviewComments(workspaceId: id)
            guard !stopped else { return }
            if fresh != comments { comments = fresh }
            if commentsError != nil { commentsError = nil }
        } catch {
            if !stopped, comments.isEmpty { commentsError = error.localizedDescription }
        }
    }

    private func refreshSync() async {
        guard let detail, detail.isActive else { return }
        for repo in detail.readyRepos {
            guard let fresh = try? await client.workspaceSync(id: id, repo: repo.id), !stopped else { continue }
            if sync[repo.id] != fresh { sync[repo.id] = fresh }
        }
    }

    // MARK: Terminals and tabs

    private func ensureSurface() {
        guard !stopped, surface == nil, let detail, let page else { return }
        let surface = page.surface(workspaceId: id, rootPath: detail.rootPath)
        surface.onClosePinned = { [weak self] _ in self?.closeAgent() }
        self.surface = surface
        updatePinned()
    }

    /// Pins the agent's tab while it runs. Nothing changes before the first
    /// liveness answer, so revisiting a workspace doesn't drop the tab and
    /// put it back.
    func updatePinned() {
        guard !stopped, let surface, agent.probed else { return }
        let pinned = agent.showsTab
            ? [PinnedTerminalTab(key: "agent", title: liveHarness?.name ?? agentConfig.name, sessionId: agentSessionId)]
            : []
        if surface.pinned != pinned { surface.pinned = pinned }
        // An agent restarted between two checks keeps the same pin, so its
        // ended terminal is replaced here rather than only on the next click.
        if let active = surface.activePinned { surface.attach(active) }
        guard let key = pendingFocus else { return }
        if surface.focus(sessionKey: key) { tabs.select(.terminals) }
        // Tried once the agent's state is known: a key the surface still
        // doesn't have is gone, not late.
        pendingFocus = nil
    }

    /// Brings a terminal pane or the agent into view. Before the first
    /// liveness answer the agent's tab isn't pinned, so the key waits for it.
    func focus(sessionKey: String) {
        tabs.select(.terminals)
        guard surface?.focus(sessionKey: sessionKey) != true else { return }
        pendingFocus = sessionKey
        updatePinned()
    }

    /// The user picked a tab, which overrides a focus still waiting.
    func select(_ tab: WorkspaceTab) {
        pendingFocus = nil
        tabs.select(tab)
    }

    /// Follows a click into a side, without cancelling a focus still waiting.
    func focusSide(_ side: TabSide) {
        if side != tabs.focusedSide { tabs.select(tabs.shown(on: side)) }
    }

    func moveTab(_ tab: WorkspaceTab, to side: TabSide, _ direction: SplitDirection) {
        tabs.move(tab, to: side, along: direction)
    }

    func moveSelectedTabToOtherSide() { tabs.moveSelectedToOtherSide() }

    func setTabRatio(_ ratio: Double) { tabs.setRatio(ratio) }

    func openTab(_ tab: WorkspaceTab) {
        if !tabs.tabs.contains(tab) {
            tabs.open(tab)
            switch tab {
            case .diff(let repo, let path, let worktree):
                diffs[tab] = WorkspaceDiffModel(detail: self, client: client, workspaceId: id, workspaceRepoId: repo,
                                                path: path, worktree: worktree)
            case .editor(let repo, let path, let worktree):
                editors[tab] = WorkspaceEditorModel(app: app, client: client, workspaceId: id, workspaceRepoId: repo,
                                                    path: path, worktree: worktree)
            case .run(let repo):
                startRun(repo)
            case .terminals, .setupLog, .teammates:
                break
            }
        }
        select(tab)
    }

    /// Opens a pasted path in the editor, a markdown file on its preview.
    /// False when the path isn't in any of the workspace's worktrees.
    func openPastedPath(_ pasted: String) -> Bool {
        guard let side, let sideRepo else { return false }
        // `worktreeOptions` gives a repo's own worktree an empty path, so its real one is filled in here.
        let all = (detail?.readyRepos ?? []).flatMap { repo in
            worktreeOptions(repo).map {
                RepoWorktree(workspaceRepoId: repo.id, path: $0.primary ? repo.worktreePath : $0.path,
                             primary: $0.primary)
            }
        }
        let viewed = RepoWorktree(workspaceRepoId: sideRepo.id, path: side.worktree ?? sideRepo.worktreePath,
                                  primary: side.worktree == nil)
        guard let file = locatePastedPath(pasted, worktrees: all, viewed: viewed, files: files[side.value] ?? [])
        else { return false }
        let tab = WorkspaceTab.editor(repo: file.worktree.workspaceRepoId, path: file.path,
                                      worktree: file.worktree.primary ? nil : file.worktree.path)
        openTab(tab)
        // The editor ignores this for a file that isn't markdown.
        editors[tab]?.preview = true
        return true
    }

    func closeTab(_ tab: WorkspaceTab) {
        guard tab != .terminals else { return }
        if let editor = editors[tab], editor.dirty {
            let alert = NSAlert()
            alert.messageText = "Close \((editor.path as NSString).lastPathComponent) without saving?"
            alert.informativeText = "Your edits to this file will be lost."
            alert.addButton(withTitle: "Close")
            alert.addButton(withTitle: "Cancel")
            guard alert.runModal() == .alertFirstButtonReturn else { return }
        }
        tabs.close(tab)
        diffs[tab]?.stop()
        diffs[tab] = nil
        editors[tab]?.stop()
        editors[tab] = nil
        // Closing only detaches: the script keeps running, as the web's Close does.
        if case .run(let repo) = tab { runs.removeValue(forKey: repo)?.stop() }
    }

    func tabTitle(_ tab: WorkspaceTab) -> String {
        switch tab {
        case .terminals: return "Terminals"
        case .diff(let repo, let path, let worktree):
            return "Δ " + (path as NSString).lastPathComponent + branchSuffix(repo, worktree)
        case .editor(let repo, let path, let worktree):
            let dirty = editors[tab]?.dirty == true ? " ●" : ""
            return (path as NSString).lastPathComponent + branchSuffix(repo, worktree) + dirty
        case .setupLog(let repo): return "setup · \(self.repo(repo)?.repo.name ?? "repo")"
        case .teammates: return "Teammates"
        case .run(let repo): return "run · \(self.repo(repo)?.repo.name ?? "repo")"
        }
    }

    /// Attaches the repo's run terminal. The script is typed only when this
    /// attach spawns the shell, so reopening the tab doesn't start it twice.
    private func startRun(_ workspaceRepoId: String) {
        guard let repo = repo(workspaceRepoId), let script = runScript(repo) else { return }
        let sessionId = runSessionId(workspaceRepoId)
        spawn {
            let exists = try? await self.client.ptyExists(sessionId)
            guard !self.stopped, self.tabs.tabs.contains(.run(repo: workspaceRepoId)),
                  self.runs[workspaceRepoId] == nil else { return }
            self.runs[workspaceRepoId] = TerminalController(
                app: self.app, client: self.client, sessionId: sessionId, cwd: repo.worktreePath,
                initialCommand: runInitialCommand(script: script, sessionExists: exists))
        }
    }

    /// ` · <branch>` for a tab on another worktree, so two copies of a file read apart.
    private func branchSuffix(_ repo: String, _ worktree: String?) -> String {
        guard let worktree else { return "" }
        let branch = worktrees.first { $0.workspaceRepoId == repo }?.worktrees.first { $0.path == worktree }?.branch
        return " · \(branch ?? "detached HEAD")"
    }

    // MARK: Teammates

    /// Keeps the agent team current until the calling task is cancelled.
    func watchTeammates() async {
        while !Task.isCancelled, !stopped {
            if teammates == nil || page?.pageVisible == true {
                do {
                    let team = try await client.workspaceTeammates(id)
                    if team != teammates { teammates = team }
                    teammatesError = nil
                } catch {
                    if !Task.isCancelled { teammatesError = error.localizedDescription }
                }
            }
            try? await Task.sleep(for: .seconds(3))
        }
    }

    // MARK: Actions

    /// Runs a write, asking for a code if the server wants one, and reports
    /// the failure (or nil) through `onError`. False on failure, or when the
    /// model stopped while it ran.
    func perform(_ onError: @escaping @MainActor (String?) -> Void = { _ in },
                 _ action: @escaping @Sendable () async throws -> Void) async -> Bool {
        do {
            try await app.withFreshCode(action)
            if !stopped { onError(nil) }
            return !stopped
        } catch {
            if !stopped { onError(error.localizedDescription) }
            return false
        }
    }

    /// Reads the workspace, and the list unless told not to, after a change made here.
    private func reloadAfterChange(list: Bool = true) async {
        await refreshDetail(background: true)
        if list, !stopped { await page?.refresh(background: true) }
    }

    /// Renames the workspace. Returns the failure, or nil.
    func rename(to name: String) async -> String? {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, trimmed != detail?.name else { return nil }
        var failure: String?
        if await perform({ failure = $0 }, { [client = self.client, id = self.id] in try await client.renameWorkspace(id: id, name: trimmed) }) {
            await reloadAfterChange()
        }
        return failure
    }

    func provision() {
        provisionLog = ""
        provisionError = nil
        ignoreError = nil
        provisionTask?.cancel()
        provisionTask = Task {
            do {
                for try await event in try client.provisionStream(id: id) {
                    if let text = provisionLogText(event) { provisionLog = (provisionLog ?? "") + text }
                    if case .error(let message) = event { provisionError = message }
                }
            } catch {
                if !Task.isCancelled { provisionError = error.localizedDescription }
            }
            // A cancel ends the loop without throwing, so it is told apart
            // from the run finishing here.
            guard !Task.isCancelled, !stopped else { return }
            provisionLog = nil
            setupLogOpened = false
            await reloadAfterChange()
        }
    }

    func ignoreFailure() {
        spawn {
            if await self.perform({ self.ignoreError = $0 }, { [client = self.client, id = self.id] in
                try await client.ignoreWorkspaceError(id: id)
            }) {
                await self.reloadAfterChange()
            }
        }
    }

    /// Opens the archive sheet, once the detail has loaded.
    func requestArchive() {
        if detailLoaded {
            if let detail, !detail.isArchived { showArchive = true }
        } else {
            archiveWhenLoaded = true
        }
    }

    /// Starts the archive. Returns the failure, or nil.
    func archive(_ request: ArchiveRequest) async -> String? {
        var failure: String?
        if await perform({ failure = $0 }, { [client = self.client, id = self.id] in try await client.archiveWorkspace(id: id, request) }) {
            await reloadAfterChange()
        }
        return failure
    }

    func detectPrs() {
        detecting = true
        spawn {
            defer { self.detecting = false }
            do {
                let result = try await self.app.withFreshCode { [client = self.client, id = self.id] in
                    try await client.detectWorkspacePrs(id: id)
                }
                guard !self.stopped else { return }
                self.detectNote = detectPrsNote(result)
                await self.refreshDetail(background: true)
            } catch {
                if !self.stopped { self.detectNote = (error.localizedDescription, true) }
            }
        }
    }

    /// Runs a pull, base merge or push and takes the counts it answers with.
    /// Returns what to show beside the buttons: the result, or why it failed.
    func runRepoAction(repo workspaceRepoId: String, _ action: WorkspaceRepoAction) async -> SyncActionNote {
        do {
            let result = try await app.withFreshCode { [client = self.client, id = self.id] in
                try await client.runWorkspaceRepoAction(id: id, repo: workspaceRepoId, action)
            }
            if !stopped { sync[workspaceRepoId] = result.sync }
            return SyncActionNote(text: result.message, tone: result.conflictCount > 0 ? .warning : .ok)
        } catch {
            return SyncActionNote(text: error.localizedDescription, tone: .error)
        }
    }

    enum EnvAction { case fill, remove }

    /// Fills or removes the repo's env file. Returns the failure, or nil.
    func changeEnv(repo workspaceRepoId: String, _ action: EnvAction) async -> String? {
        var failure: String?
        if await perform({ failure = $0 }, { [client = self.client, id = self.id] in
            switch action {
            case .fill: _ = try await client.fillWorkspaceEnv(id: id, repo: workspaceRepoId)
            case .remove: try await client.removeWorkspaceEnv(id: id, repo: workspaceRepoId)
            }
        }) {
            await reloadAfterChange(list: false)
        }
        return failure
    }

    /// Links a PR by number. Returns the failure, or nil.
    func linkPr(repo workspaceRepoId: String, input: String) async -> String? {
        guard let number = parsePrNumberInput(input) else { return "Enter a PR number, such as 123." }
        var failure: String?
        if await perform({ failure = $0 }, { [client = self.client, id = self.id] in
            try await client.linkWorkspacePr(id: id, repo: workspaceRepoId, number: number)
        }) {
            await reloadAfterChange(list: false)
        }
        return failure
    }

    func unlinkPr(repo workspaceRepoId: String, number: Int) {
        spawn {
            if await self.perform({ self.prErrors[workspaceRepoId] = $0 }, { [client = self.client, id = self.id] in
                try await client.unlinkWorkspacePr(id: id, repo: workspaceRepoId, number: number)
            }) {
                await self.reloadAfterChange(list: false)
            }
        }
    }

    /// Links a task. Returns the failure, or nil.
    func linkTask(_ taskId: String) async -> String? {
        var failure: String?
        if await perform({ failure = $0 }, { [client = self.client, id = self.id] in
            try await client.linkWorkspaceTask(id: id, taskId: taskId)
        }) {
            await reloadAfterChange(list: false)
        }
        return failure
    }

    /// Links an issue. Returns the failure, or nil.
    func linkIssue(_ input: LinkIssueInput) async -> String? {
        var failure: String?
        if await perform({ failure = $0 }, { [client = self.client, id = self.id] in
            try await client.linkWorkspaceIssue(id: id, input)
        }) {
            await reloadAfterChange(list: false)
        }
        return failure
    }

    /// Shows a ticket the server filed and linked.
    func ticketLinked() async {
        await reloadAfterChange(list: false)
    }

    func trackCurrentBranch(repo workspaceRepoId: String) {
        spawn {
            if await self.perform({ self.prErrors[workspaceRepoId] = $0 }, { [client = self.client, id = self.id] in
                try await client.trackCurrentBranch(id: id, repo: workspaceRepoId)
            }) {
                self.prErrors[workspaceRepoId] = nil
                await self.reloadAfterChange(list: false)
                await self.refreshSync()
            }
        }
    }

    func unlinkTask(_ task: WorkspaceTask) {
        spawn {
            if await self.perform({ self.actionError = $0 }, { [client = self.client, id = self.id] in
                try await client.unlinkWorkspaceTask(id: id, taskId: task.id)
            }) {
                await self.reloadAfterChange(list: false)
            }
        }
    }

    func unlinkIssue(_ issue: IssueLink) {
        spawn {
            if await self.perform({ self.actionError = $0 }, { [client = self.client, id = self.id] in
                try await client.unlinkWorkspaceIssue(id: id, issue)
            }) {
                await self.reloadAfterChange(list: false)
            }
        }
    }

    // MARK: Review comments

    var openCommentCount: Int { comments.filter { !$0.isResolved }.count }

    func comments(repo workspaceRepoId: String, path: String) -> [ReviewComment] {
        comments.filter { $0.workspaceRepoId == workspaceRepoId && $0.path == path }
    }

    /// Saves a comment. Returns the failure, or nil.
    func addComment(repo workspaceRepoId: String, path: String, startLine: Int, endLine: Int,
                    body: String) async -> String? {
        do {
            let saved = try await app.withFreshCode { [client = self.client, id = self.id] in
                try await client.createReviewComment(workspaceId: id, repo: workspaceRepoId, path: path,
                                                     startLine: startLine, endLine: endLine, body: body)
            }
            if !stopped { comments.append(saved) }
            return nil
        } catch {
            return error.localizedDescription
        }
    }

    func setResolved(_ comment: ReviewComment, _ resolved: Bool) {
        spawn {
            do {
                let updated = try await self.app.withFreshCode { [client = self.client, id = self.id] in
                    try await client.setReviewCommentResolved(workspaceId: id, commentId: comment.id, resolved: resolved)
                }
                guard !self.stopped else { return }
                if let i = self.comments.firstIndex(where: { $0.id == comment.id }) { self.comments[i] = updated }
            } catch {
                if !self.stopped { self.commentsError = error.localizedDescription }
            }
        }
    }

    func deleteComment(_ comment: ReviewComment) {
        spawn {
            if await self.perform({ self.commentsError = $0 }, { [client = self.client, id = self.id] in
                try await client.deleteReviewComment(workspaceId: id, commentId: comment.id)
            }) {
                self.comments.removeAll { $0.id == comment.id }
            }
        }
    }

    /// Puts the open comments on the clipboard for pasting into the agent,
    /// with the PRs' open review threads after them when `includePrThreads` is set.
    func copyCommentsForClaude(includePrThreads: Bool) -> Bool {
        let groups = includePrThreads ? prThreadGroups : []
        let text = formatReviewComments(comments, repoName: repoNames, prThreads: groups)
        guard !text.isEmpty else { return false }
        return copyToPasteboard(text)
    }

    /// Each repo's PR threads as last read, for the copied text.
    var prThreadGroups: [PrThreadGroup] {
        prThreadSources.map { PrThreadGroup(label: $0.label, threads: $0.detail.value?.reviewThreads ?? []) }
    }

    /// Matches the Comments tab's PR readers to the PR each repo's workspace
    /// branch has now, keeping readers already loaded, and reads each one.
    /// A reader already holding threads is read again behind them, so opening
    /// the tab never copies threads from an old read.
    func syncPrThreadSources() {
        let wanted = (detail?.repos ?? []).compactMap { repo -> (ref: PrRef, label: String)? in
            guard let pr = repo.pr, let number = pr.prNumber else { return nil }
            let ref = linkedPrRef(url: pr.prUrl, owner: repo.repo.owner, repo: repo.repo.repo, number: number)
            return (ref, "\(repo.repo.name) #\(number)")
        }
        let next = wanted.map { want in
            prThreadSources.first { $0.ref == want.ref }
                ?? WorkspacePrThreadsSource(client: client, ref: want.ref, label: want.label)
        }
        if next.map(\.ref) != prThreadSources.map(\.ref) { prThreadSources = next }
        for source in next { source.loadDetail(force: source.detail.value != nil) }
    }
}
