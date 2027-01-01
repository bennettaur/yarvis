import SwiftUI
import YarvisClient

struct WorkspaceSidePanel: View {
    @Bindable var model: WorkspaceDetailModel

    var body: some View {
        let ready = model.detail?.readyRepos ?? []
        VStack(alignment: .leading, spacing: 6) {
            WorktreePicker(model: model, ready: ready)
            Picker("View", selection: $model.sideTab) {
                ForEach(WorkspaceSideTab.allCases) { tab in
                    if tab == .comments, model.openCommentCount > 0 {
                        Text("Comments (\(model.openCommentCount))").tag(tab)
                    } else {
                        Text(tab.rawValue).tag(tab)
                    }
                }
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            Group {
                switch model.sideTab {
                case .comments:
                    CommentsView(model: model)
                case .checks:
                    if model.sideWorktree != nil {
                        Text("PR checks show for the workspace's own worktree.")
                            .font(.caption).foregroundStyle(.secondary)
                    } else if let repo = model.sideRepo {
                        PrChecksView(model: model, repo: repo)
                    } else {
                        noRepo
                    }
                case .stack:
                    if let repo = model.sideRepo {
                        WorkspaceStackView(model: model, repo: repo, worktree: model.sideWorktree)
                            .id(model.side?.value)
                    } else {
                        noRepo
                    }
                case .changed:
                    if let repo = model.sideRepo { ChangesView(model: model, repo: repo) } else { noRepo }
                case .files:
                    if let repo = model.sideRepo { FilesView(model: model, repo: repo) } else { noRepo }
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        }
        .padding(8)
    }

    private var noRepo: some View {
        Text("No worktree is ready yet.").font(.caption).foregroundStyle(.secondary)
    }
}

/// Picks the repo and worktree the panel reads, when there is more than one.
private struct WorktreePicker: View {
    @Bindable var model: WorkspaceDetailModel
    let ready: [WorkspaceRepoDetail]

    var body: some View {
        let options = ready.map { ($0, model.worktreeOptions($0)) }
        let total = options.reduce(0) { $0 + $1.1.count }
        VStack(alignment: .leading, spacing: 3) {
            if total > 1 {
                Picker("Worktree", selection: $model.sideSelection) {
                    ForEach(options, id: \.0.id) { repo, worktrees in
                        SwiftUI.Section(repo.repo.name) {
                            ForEach(worktrees, id: \.path) { wt in
                                Text((wt.branch ?? "detached HEAD") + (wt.primary ? " (workspace branch)" : ""))
                                    .tag("\(repo.id)|\(wt.path)")
                            }
                        }
                    }
                }
                .labelsHidden()
            }
            if let path = model.sideWorktree, let repo = model.sideRepo {
                let branch = model.worktreeOptions(repo).first { $0.path == path }?.branch ?? "detached HEAD"
                HStack(spacing: 4) {
                    Text("Viewing \(ready.count > 1 ? "\(repo.repo.name) · " : "")\(branch)")
                        .font(.caption).foregroundStyle(.secondary)
                    CopyButton(text: path, help: "Copy the worktree's path")
                }
            }
            if model.worktreeListingFailed {
                Text("Couldn't look for other worktrees of this repo.").font(.caption).foregroundStyle(.tertiary)
            }
        }
    }
}

// MARK: - Files and changes

/// A folder tree of relative paths, with `row` drawing each file.
private struct FileTree<Row: View>: View {
    let nodes: [FileTreeNode]
    let expandedByDefault: Bool
    @ViewBuilder let row: (FileTreeNode) -> Row

    var body: some View {
        ForEach(nodes) { node in
            if let children = node.children {
                FolderRow(node: node, children: children, expandedByDefault: expandedByDefault, row: row)
            } else {
                row(node)
            }
        }
    }
}

private struct FolderRow<Row: View>: View {
    let node: FileTreeNode
    let children: [FileTreeNode]
    let expandedByDefault: Bool
    let row: (FileTreeNode) -> Row
    @State private var expanded: Bool?

    var body: some View {
        DisclosureGroup(isExpanded: Binding(get: { expanded ?? expandedByDefault }, set: { expanded = $0 })) {
            AnyView(FileTree(nodes: children, expandedByDefault: expandedByDefault, row: row))
        } label: {
            Label(node.name, systemImage: "folder").font(.callout)
        }
    }
}

/// A changed file's status as one letter and its colour, here and in the Review nav.
func changeLetter(_ status: String) -> (String, Color) {
    switch status {
    case "added": return ("A", .green)
    case "modified": return ("M", .orange)
    case "deleted": return ("D", .red)
    case "renamed": return ("R", .indigo)
    case "untracked": return ("U", .secondary)
    default: return ("?", .secondary)
    }
}

private struct ChangesView: View {
    let model: WorkspaceDetailModel
    let repo: WorkspaceRepoDetail

    var body: some View {
        let key = model.side?.value
        let changes = key.flatMap { model.changes[$0] }
        let byPath = Dictionary((changes ?? []).map { ($0.path, $0) }, uniquingKeysWith: { a, _ in a })
        VStack(alignment: .leading, spacing: 4) {
            if let changes {
                HStack {
                    Text("\(changes.count) changed file\(changes.count == 1 ? "" : "s")").font(.caption)
                    CopyButton(text: changes.map(\.path).joined(separator: "\n"), help: "Copy the changed paths")
                }
                if changes.isEmpty {
                    Text("No changes on this branch.").font(.caption).foregroundStyle(.secondary)
                }
                List {
                    FileTree(nodes: key.flatMap { model.changeTrees[$0] } ?? [], expandedByDefault: true) { node in
                        if let change = byPath[node.path] {
                            ChangeRow(model: model, repo: repo, change: change, name: node.name)
                        }
                    }
                }
                .listStyle(.plain)
            } else if let error = model.sideError {
                SideLoadError(model: model, error: error)
            } else {
                ProgressView().controlSize(.small)
            }
        }
    }
}

private struct ChangeRow: View {
    let model: WorkspaceDetailModel
    let repo: WorkspaceRepoDetail
    let change: ChangedFile
    let name: String
    @State private var hovering = false

    var body: some View {
        let (letter, color) = changeLetter(change.status)
        HStack(spacing: 6) {
            Text(letter).font(.caption.monospaced().weight(.bold)).foregroundStyle(color)
            Text(name).lineLimit(1).truncationMode(.middle)
            Spacer(minLength: 4)
            if hovering {
                if change.status != "deleted" {
                    Button("✎") { model.openTab(.editor(repo: repo.id, path: change.path, worktree: model.sideWorktree)) }
                        .buttonStyle(.borderless).help("Edit this file")
                }
                CopyButton(text: change.path, help: "Copy the path")
            }
            if change.additions > 0 { Text("+\(change.additions)").font(.caption2).foregroundStyle(.green) }
            if change.deletions > 0 { Text("−\(change.deletions)").font(.caption2).foregroundStyle(.red) }
        }
        .contentShape(Rectangle())
        .onTapGesture { model.openTab(.diff(repo: repo.id, path: change.path, worktree: model.sideWorktree)) }
        .onHover { hovering = $0 }
        .help(change.path)
    }
}

/// Opens a file by its path, such as one the agent just printed.
private struct OpenPathField: View {
    let model: WorkspaceDetailModel
    @State private var pasted = ""
    @State private var notFound = false

    var body: some View {
        TextField("Paste a file path and press Enter", text: $pasted)
            .textFieldStyle(.roundedBorder)
            .font(.callout.monospaced())
            .accessibilityLabel("Open a file by path")
            .onChange(of: pasted) { notFound = false }
            .onSubmit {
                guard !pasted.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return }
                if model.openPastedPath(pasted) { pasted = "" } else { notFound = true }
            }
        if notFound {
            Text("That isn't in this workspace's worktrees. Paste a full path (not one starting with ~), or one relative to the repo.")
                .font(.caption).foregroundStyle(.red)
        }
    }
}

private struct FilesView: View {
    let model: WorkspaceDetailModel
    let repo: WorkspaceRepoDetail

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            OpenPathField(model: model)
            let key = model.side?.value
            if let files = key.flatMap({ model.files[$0] }) {
                HStack {
                    Text("\(files.count) file\(files.count == 1 ? "" : "s")").font(.caption)
                    CopyButton(text: files.joined(separator: "\n"), help: "Copy every path")
                }
                if files.isEmpty { Text("No files.").font(.caption).foregroundStyle(.secondary) }
                List {
                    FileTree(nodes: key.flatMap { model.fileTrees[$0] } ?? [], expandedByDefault: false) { node in
                        FileRow(model: model, repo: repo, node: node)
                    }
                }
                .listStyle(.plain)
            } else if let error = model.sideError {
                SideLoadError(model: model, error: error)
            } else {
                ProgressView().controlSize(.small)
            }
        }
    }
}

private struct FileRow: View {
    let model: WorkspaceDetailModel
    let repo: WorkspaceRepoDetail
    let node: FileTreeNode
    @State private var hovering = false

    var body: some View {
        HStack {
            Label(node.name, systemImage: "doc").lineLimit(1)
            Spacer()
            if hovering { CopyButton(text: node.path, help: "Copy the path") }
        }
        .contentShape(Rectangle())
        .onTapGesture { model.openTab(.editor(repo: repo.id, path: node.path, worktree: model.sideWorktree)) }
        .onHover { hovering = $0 }
        .help(node.path)
    }
}

// MARK: - Comments

private struct CommentsView: View {
    let model: WorkspaceDetailModel
    @State private var feedback: String?
    @State private var includePrThreads = true

    /// Changes when a repo's PR does, so the readers are matched again.
    private var prKey: String {
        (model.detail?.repos ?? []).map { "\($0.id):\($0.pr?.prNumber ?? 0):\($0.pr?.prUrl ?? "")" }
            .joined(separator: ",")
    }

    var body: some View {
        let comments = model.comments
        let open = comments.filter { !$0.isResolved }.count
        let resolved = comments.count - open
        let prOpenCount = model.prThreadGroups.reduce(0) { $0 + openPrThreads($1.threads).count }
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text("\(open) open\(resolved > 0 ? " · \(resolved) resolved" : "")").font(.caption)
                Spacer()
                if prOpenCount > 0 {
                    Toggle("Include PR threads", isOn: $includePrThreads)
                        .toggleStyle(.checkbox).controlSize(.small)
                }
                Button(feedback ?? "Copy for Claude") {
                    feedback = model.copyCommentsForClaude(includePrThreads: includePrThreads) ? "Copied" : "Copying failed"
                    Task {
                        try? await Task.sleep(for: .seconds(1.5))
                        feedback = nil
                    }
                }
                .controlSize(.small)
                .disabled(open == 0 && (!includePrThreads || prOpenCount == 0))
            }
            if let error = model.commentsError {
                Text(error).font(.caption).foregroundStyle(.red)
            }
            if comments.isEmpty {
                Text("No comments yet. Open a changed file's diff and click the line numbers to leave one.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 6) {
                    ForEach(comments) { comment in
                        ReviewCommentCard(model: model, comment: comment, showsLocation: true)
                    }
                    ForEach(model.prThreadSources, id: \.ref) { source in
                        Divider()
                        WorkspacePrThreadsSection(source: source)
                    }
                }
            }
        }
        .task(id: prKey) { model.syncPrThreadSources() }
    }
}

/// One pull request's review threads and conversation, read from its
/// provider, under the workspace's own comments.
private struct WorkspacePrThreadsSection: View {
    let source: WorkspacePrThreadsSource
    @State private var showResolved = false

    var body: some View {
        let detail = source.detail.value
        let threads = detail?.reviewThreads ?? []
        let open = openPrThreads(threads)
        let resolved = threads.filter(\.isResolved)
        let conversation = detail?.conversation ?? []
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 6) {
                Text("Pull request ·").font(.caption.weight(.medium)).foregroundStyle(.secondary)
                Text(source.label).font(.caption.monospaced())
                if detail != nil {
                    Text("\(open.count) open\(resolved.isEmpty ? "" : " · \(resolved.count) resolved")")
                        .font(.caption).foregroundStyle(.secondary)
                }
                Spacer()
                Button("Refresh") { source.loadDetail(force: true) }
                    .controlSize(.small)
                    .disabled(source.detail.loading)
            }
            if let error = source.detail.error {
                Text(error).font(.caption).foregroundStyle(.red)
            }
            if let detail {
                if threads.isEmpty && conversation.isEmpty {
                    Text("No comments on the pull request yet.").font(.caption).foregroundStyle(.secondary)
                }
                if detail.reviewThreadsTruncated == true {
                    Text("Only the first \(threads.count) review threads are shown.")
                        .font(.caption).foregroundStyle(.secondary)
                }
                ForEach(open) { thread in
                    PrThreadView(pr: source, thread: thread, showsLocation: true)
                }
                if !resolved.isEmpty {
                    Button("\(showResolved ? "Hide" : "Show") \(resolved.count) resolved") { showResolved.toggle() }
                        .buttonStyle(.link).font(.caption)
                }
                if showResolved {
                    ForEach(resolved) { thread in
                        PrThreadView(pr: source, thread: thread, showsLocation: true)
                    }
                }
                if !conversation.isEmpty {
                    Text("Conversation").font(.caption.weight(.medium)).foregroundStyle(.secondary)
                    ForEach(Array(conversation.enumerated()), id: \.offset) { _, comment in
                        VStack(alignment: .leading, spacing: 2) {
                            Text(comment.author).font(.caption.weight(.medium)).foregroundStyle(.secondary)
                            MarkdownText(comment.body).textSelection(.enabled)
                        }
                        .padding(8)
                        .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: 6))
                    }
                    if detail.conversationTruncated == true {
                        Text("Only the first comments are shown.").font(.caption).foregroundStyle(.secondary)
                    }
                }
            } else if source.detail.error == nil {
                ProgressView().controlSize(.small)
            }
        }
    }
}

struct ReviewCommentCard: View {
    let model: WorkspaceDetailModel
    let comment: ReviewComment
    let showsLocation: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 6) {
                if showsLocation {
                    Button(formatCommentLocation(comment, repoName: model.repoNames)) {
                        model.openTab(.diff(repo: comment.workspaceRepoId, path: comment.path, worktree: nil))
                    }
                    .buttonStyle(.link)
                    .font(.caption.monospaced())
                    .lineLimit(1)
                }
                if let date = parseISODate(comment.createdAt) {
                    Text(date, style: .relative).font(.caption2).foregroundStyle(.secondary)
                }
                if comment.source == "verification" { Chip(text: "report finding", color: .cyan) }
                if comment.isResolved { Chip(text: "resolved") }
                Spacer()
                Button(comment.isResolved ? "Reopen" : "Resolve") { model.setResolved(comment, !comment.isResolved) }
                    .buttonStyle(.borderless).controlSize(.small)
                RemoveButton(label: "Delete this comment") { model.deleteComment(comment) }
            }
            Text(comment.body)
                .font(.callout)
                .strikethrough(comment.isResolved)
                .foregroundStyle(comment.isResolved ? .secondary : .primary)
                .textSelection(.enabled)
            if let sha = comment.commitSha {
                Text("at \(sha.prefix(7))").font(.caption2.monospaced()).foregroundStyle(.secondary)
            }
        }
        .padding(8)
        .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: 6))
    }
}

// MARK: - PR checks

/// The primary worktree's PR, as the server's poller last saw it, then its
/// checks read live from the provider.
private struct PrChecksView: View {
    let model: WorkspaceDetailModel
    let repo: WorkspaceRepoDetail

    var body: some View {
        ScrollView {
            summary.frame(maxWidth: .infinity, alignment: .leading)
            // Needs the link as well as the number, as the web's checks view does.
            if let pr = repo.pr, let number = pr.prNumber, let url = pr.prUrl {
                let ref = linkedPrRef(url: url, owner: repo.repo.owner, repo: repo.repo.repo, number: number)
                // A fresh view per PR, so a hand-off step never carries over to another PR.
                WorkspaceFailingChecks(model: model, ref: ref)
                    .id(ref.key)
                    .padding(.top, 8)
            }
        }
    }

    private var summary: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let pr = repo.pr, pr.lastPolledAt != nil {
                if let number = pr.prNumber {
                    HStack(spacing: 6) {
                        Text("#\(number)").font(.callout.monospaced())
                        Chip(text: pr.prState ?? "open", color: prStateColor(pr.prState))
                        if pr.isDraft == true { Chip(text: "draft") }
                        Spacer()
                        if let url = pr.prUrl {
                            Button("Open externally ↗") { openExternal(url) }.controlSize(.small)
                            CopyButton(text: url, help: "Copy the PR's link")
                        }
                    }
                    Text(checksLabel(pr.checkRollup)).foregroundStyle(checksColor(pr.checkRollup))
                    if let c = pr.checks {
                        Text("\(c.success) passing · \(c.failure) failing · \(c.pending) running")
                            .font(.caption).foregroundStyle(.secondary)
                    }
                    if let mergeable = pr.mergeable {
                        Text("mergeable: \(mergeable)").font(.caption).foregroundStyle(.secondary)
                    }
                } else {
                    Text("No PR for \(repo.branch) yet.").foregroundStyle(.secondary)
                }
                if let error = pr.lastError { Text(error).font(.caption).foregroundStyle(.red) }
            } else if repo.pr == nil, repo.prsPolledAt != nil {
                Text("No PR for \(repo.branch) yet.").foregroundStyle(.secondary)
                if let error = repo.prsPollError { Text(error).font(.caption).foregroundStyle(.red) }
            } else {
                Text("Not polled yet.").foregroundStyle(.secondary)
            }
        }
        .font(.callout)
    }
}

/// Every check on the PR, the failing ones pulled to the top with a button
/// that hands them to the workspace's coding agent. Read from the provider,
/// not the poller's counts, so each check can be named and opened. Named
/// after the web's `WorkspaceFailingChecks`, which it mirrors.
private struct WorkspaceFailingChecks: View {
    let model: WorkspaceDetailModel
    let ref: PrRef

    /// Typing into a busy agent, and sending a second time, are confirmed
    /// first, as for conflicts.
    private enum Step: Equatable {
        case idle, pending
        case needsConfirm(reason: String)
        case done(AgentHandOff)
        /// Asking whether to send again, so a stray second click doesn't.
        case confirmAgain(AgentHandOff)
        case error(String)
    }

    @State private var detail: PrDetail?
    @State private var loadError: String?
    @State private var refreshing = false
    @State private var step = Step.idle
    /// Only the newest read may write back, as Refresh can overlap the first load.
    @State private var latestLoad = 0

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            if let detail {
                let failing = detail.checks.filter(isFailingCheck)
                if !failing.isEmpty { failingSection(detail, failing) }
                VStack(alignment: .leading, spacing: 4) {
                    HStack {
                        Text("All checks").font(.caption.weight(.medium)).foregroundStyle(.secondary)
                        Spacer()
                        Button(refreshing ? "Refreshing…" : "Refresh") { Task { await load() } }
                            .controlSize(.small)
                            .disabled(refreshing)
                    }
                    PrChecksList(detail: detail, ref: ref, client: model.client).font(.caption)
                }
            } else if let loadError {
                Text(loadError).font(.caption).foregroundStyle(.red)
            } else {
                ProgressView().controlSize(.small)
            }
        }
        .task { await load() }
    }

    private func failingSection(_ detail: PrDetail, _ failing: [PrCheck]) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("\(failing.count) failing check\(failing.count == 1 ? "" : "s")")
                .font(.caption.weight(.medium))
            ForEach(Array(failing.enumerated()), id: \.offset) { _, check in
                HStack(spacing: 6) {
                    Text(checkGlyph(check)).foregroundStyle(.red)
                    if let url = clipboardSafeURL(check.url) {
                        Button(check.name) { openExternal(url) }.buttonStyle(.link).help(url)
                    } else {
                        Text(check.name)
                    }
                    Spacer()
                    Text(checkOutcome(check)).foregroundStyle(.secondary)
                }
                .font(.caption)
            }
            actions(detail)
        }
        .padding(8)
        .background(Color.red.opacity(0.1), in: RoundedRectangle(cornerRadius: 6))
        .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(Color.red.opacity(0.35)))
    }

    @ViewBuilder private func actions(_ detail: PrDetail) -> some View {
        let blocker = fixChecksBlocker(detail)
        VStack(alignment: .leading, spacing: 4) {
            switch step {
            case .idle, .pending, .error:
                Button(step == .pending ? "Handing off…" : "Fix with Claude") { handOff(confirm: false) }
                    .buttonStyle(.borderedProminent)
                    .tint(.red)
                    .controlSize(.small)
                    .disabled(step == .pending || blocker != nil)
                    .help(blocker ?? "Have the workspace's coding agent read the failing checks' logs, fix what the PR broke and push")
                if case .error(let message) = step {
                    Text(message).foregroundStyle(.red)
                }
            case .needsConfirm(let reason):
                Text("\(reason) Send anyway?").foregroundStyle(.orange)
                HStack {
                    Button("Send anyway") { handOff(confirm: true) }
                    Button("Cancel") { step = .idle }
                }
                .controlSize(.small)
            case .done(let delivered):
                Text(fixChecksDoneMessage(delivered)).foregroundStyle(.green)
                Button("Send again") { step = .confirmAgain(delivered) }
                    .controlSize(.small)
                    .help("Hand the failing checks to the agent again")
            case .confirmAgain(let delivered):
                Text(fixChecksDoneMessage(delivered)).foregroundStyle(.green)
                Text("Send the instructions again?").foregroundStyle(.orange)
                HStack {
                    // Unconfirmed, as on the web: a busy agent still gets its own "Send anyway?".
                    Button("Yes, send again") { handOff(confirm: false) }
                    Button("Cancel") { step = .done(delivered) }
                }
                .controlSize(.small)
            }
        }
        .font(.caption)
    }

    private func load() async {
        latestLoad += 1
        let seq = latestLoad
        refreshing = true
        defer { if seq == latestLoad { refreshing = false } }
        do {
            let fresh = try await model.client.prDetail(ref)
            guard seq == latestLoad else { return }
            detail = fresh
            loadError = nil
        } catch {
            // A failed refresh keeps the checks on screen.
            if seq == latestLoad, detail == nil { loadError = error.localizedDescription }
        }
    }

    private func handOff(confirm: Bool) {
        step = .pending
        Task {
            do {
                let result = try await model.client.fixPrChecks(ref, confirm: confirm)
                if result.needsConfirm {
                    step = .needsConfirm(reason: result.reason ?? "")
                    return
                }
                step = .done(result)
                // Not after the user has left this workspace for another.
                if result.outcome == "created", !model.stopped { model.app.openWorkspace(id: result.workspaceId) }
            } catch {
                step = .error(error.localizedDescription)
            }
        }
    }
}

// MARK: - Stack

/// The chain of PRs this repo's branch sits in, read in the worktree the
/// panel shows, and merging the stack up to the current layer. A layer
/// checked out in another of the repo's worktrees can be switched to from its
/// row. It loads on open and offers a refresh rather than polling: a read
/// costs a `gh stack view` and a provider call per layer.
private struct WorkspaceStackView: View {
    let model: WorkspaceDetailModel
    let repo: WorkspaceRepoDetail
    let worktree: String?

    @State private var loaded: WorkspaceStack?
    @State private var error: String?
    /// Nil leaves `gh` on the repo's last-used method.
    @State private var method: MergeMethod?
    /// The merge is irreversible and takes layers the button alone doesn't
    /// show, so it needs a second press with the count spelled out.
    @State private var confirming = false
    @State private var merging = false
    @State private var mergeOutput: String?
    /// Only the newest read may write back, as Refresh can be pressed twice.
    @State private var latestLoad = 0

    private var branch: String? {
        guard let worktree else { return repo.branch }
        return model.worktreeOptions(repo).first { $0.path == worktree }?.branch
    }

    var body: some View {
        Group {
            if let loaded {
                content(loaded)
            } else if let error {
                Text(error).font(.caption).foregroundStyle(.red)
            } else {
                ProgressView().controlSize(.small)
            }
        }
        .task { await load() }
    }

    @ViewBuilder private func content(_ read: WorkspaceStack) -> some View {
        if let stack = read.stack, !stack.entries.isEmpty {
            ScrollView {
                VStack(alignment: .leading, spacing: 8) {
                    if let error { Text("Couldn't refresh: \(error)").foregroundStyle(.red) }
                    HStack {
                        Text("\(stack.entries.count) PR\(stack.entries.count == 1 ? "" : "s")"
                            + (stack.stackNumber.map { " · stack #\($0)" } ?? ""))
                            .foregroundStyle(.secondary)
                        Button("Refresh") { Task { await load() } }.controlSize(.small)
                    }
                    StackLayers(model: model, repo: repo, stack: stack, branch: branch)
                    if let reason = read.prStackError {
                        Text("Checks and reviews are unavailable (\(reason)), so each layer shows only what gh stack knows.")
                            .foregroundStyle(.tertiary)
                    }
                    let stale = stackNeedsUpdateCount(stack)
                    if stale > 0 {
                        Text("\(stale) branch\(stale == 1 ? " needs" : "es need") restacking — run gh stack rebase in this workspace.")
                            .foregroundStyle(.orange)
                    }
                    if let reason = read.ghStackError {
                        Text("Derived from branch names; gh stack is unavailable here (\(reason)), so the stack can't be merged from yarvis.")
                            .foregroundStyle(.tertiary)
                    } else if let target = stackMergeTarget(read) {
                        mergeControls(stack, target: target)
                    }
                    if let mergeOutput {
                        Text(mergeOutput)
                            .font(.caption2.monospaced())
                            .textSelection(.enabled)
                            .padding(6)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: 4))
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .font(.caption)
        } else {
            VStack(alignment: .leading, spacing: 4) {
                Text("No stack for \(branch ?? "this detached HEAD").")
                if let reason = read.ghStackError { Text("gh stack: \(reason)").foregroundStyle(.tertiary) }
                if let reason = read.prStackError { Text("GitHub: \(reason)").foregroundStyle(.tertiary) }
            }
            .font(.caption)
            .foregroundStyle(.secondary)
        }
    }

    private func mergeControls(_ stack: PrStack, target: StackEntry) -> some View {
        let plan = stackMergePlan(stack, upTo: target.number)
        return VStack(alignment: .leading, spacing: 4) {
            Divider()
            HStack(spacing: 6) {
                Picker("Merge method", selection: $method) {
                    Text("Last-used method").tag(MergeMethod?.none)
                    Text("Squash").tag(MergeMethod?.some(.squash))
                    Text("Merge commit").tag(MergeMethod?.some(.merge))
                    Text("Rebase").tag(MergeMethod?.some(.rebase))
                }
                .labelsHidden()
                .fixedSize()
                Button(merging ? "Merging…"
                       : confirming ? "Merge \(plan.count) PR\(plan.count == 1 ? "" : "s") — confirm"
                       : "Merge stack up to #\(target.number)") {
                    if confirming { merge(target: target, plan: plan) } else { confirming = true }
                }
                .controlSize(.small)
                .disabled(merging)
                if confirming && !merging {
                    Button("Cancel") { confirming = false }.buttonStyle(.borderless).controlSize(.small)
                }
            }
            Text("Merges \(plan.map { "#\($0)" }.joined(separator: ", ")) — all of them or none.")
                .foregroundStyle(.tertiary)
        }
    }

    private func load() async {
        latestLoad += 1
        let seq = latestLoad
        error = nil
        do {
            let fresh = try await model.client.workspaceRepoStack(id: model.id, repo: repo.id, worktree: worktree)
            if seq == latestLoad { loaded = fresh }
        } catch {
            // What is on screen stays: a failed refresh says so without taking the stack away.
            if seq == latestLoad { self.error = error.localizedDescription }
        }
    }

    private func merge(target: StackEntry, plan: [Int]) {
        merging = true
        mergeOutput = nil
        let (client, id, repoId, worktree, method) = (model.client, model.id, repo.id, worktree, method)
        Task {
            defer {
                merging = false
                confirming = false
            }
            do {
                let result = try await model.app.withFreshCode {
                    try await client.mergeWorkspaceRepoStack(id: id, repo: repoId, upTo: target.number, expect: plan,
                                                             method: method, worktree: worktree)
                }
                mergeOutput = stackMergeMessage(result)
                await load()
            } catch {
                mergeOutput = error.localizedDescription
            }
        }
    }
}

/// A stack of PRs, top (furthest from the trunk) first, with the branch the
/// bottom targets underneath. A row opens its PR in a review workspace; a
/// layer checked out in another worktree of the repo has a View button.
private struct StackLayers: View {
    let model: WorkspaceDetailModel
    let repo: WorkspaceRepoDetail
    let stack: PrStack
    let branch: String?
    @State private var openError: String?
    /// Set while a layer opens, so a second click can't create a second review workspace.
    @State private var opening = false

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            ForEach(Array(stack.entries.reversed().enumerated()), id: \.offset) { _, entry in
                row(entry)
            }
            HStack(spacing: 6) {
                Text("└").frame(width: 14)
                Text(stack.entries.first?.baseRef.isEmpty == false ? stack.entries[0].baseRef : stack.trunk)
                    .font(.caption.monospaced())
            }
            .foregroundStyle(.secondary)
            if let openError { Text(openError).foregroundStyle(.red) }
        }
    }

    private func row(_ entry: StackEntry) -> some View {
        let glance = stackEntryGlance(entry)
        let isCurrent = entry.isCurrent == true
        let layerWorktree = entry.headRef == branch ? nil
            : model.worktreeOptions(repo).first { $0.branch == entry.headRef }
        return HStack(alignment: .top, spacing: 6) {
            Text(glance.icon).font(.caption2).foregroundStyle(prGlanceColor(glance)).frame(width: 14)
            Button { open(entry) } label: {
                VStack(alignment: .leading, spacing: 1) {
                    HStack(spacing: 4) {
                        if entry.hasPullRequest {
                            Text("#\(entry.number)").font(.caption.monospaced()).foregroundStyle(.secondary)
                        }
                        Text(entry.title.isEmpty ? entry.headRef : entry.title)
                            .foregroundStyle(entry.hasPullRequest ? .primary : .secondary)
                            .lineLimit(1)
                    }
                    HStack(spacing: 8) {
                        Text(glance.label).foregroundStyle(prGlanceColor(glance))
                        Text(entry.headRef).font(.caption2.monospaced()).lineLimit(1)
                        if entry.needsUpdate == true {
                            Text("needs restack").foregroundStyle(.orange)
                                .help("The layer below has moved since this branch")
                        }
                        if isCurrent { Text("you are here").foregroundStyle(.indigo) }
                    }
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .disabled(!entry.hasPullRequest || opening)
            .help(entry.hasPullRequest ? "Review #\(entry.number) in yarvis" : "This branch has no PR yet")
            if let wt = layerWorktree {
                Button("View") { model.sideSelection = SideSelection(workspaceRepoId: repo.id,
                                                                     worktree: wt.primary ? nil : wt.path).value }
                    .buttonStyle(.borderless)
                    .help("Show the files and changes in \(wt.primary ? repo.worktreePath : wt.path)")
            }
            if !entry.url.isEmpty {
                Button("↗") { openExternal(entry.url) }
                    .buttonStyle(.borderless)
                    .help("Open #\(entry.number) on GitHub")
            }
        }
        .padding(.horizontal, 4)
        .padding(.vertical, 3)
        .background(isCurrent ? Color.indigo.opacity(0.12) : .clear, in: RoundedRectangle(cornerRadius: 4))
    }

    private func open(_ entry: StackEntry) {
        guard let review = model.app.review, !opening else { return }
        openError = nil
        opening = true
        Task {
            defer { opening = false }
            do { try await review.openPr(entry.ref) } catch { openError = error.localizedDescription }
        }
    }
}

/// A Changes or All files list that couldn't load, with a way to ask again.
private struct SideLoadError: View {
    let model: WorkspaceDetailModel
    let error: String

    var body: some View {
        HStack(spacing: 6) {
            Text(error).font(.caption).foregroundStyle(.red)
            Button("Retry", action: model.retrySide).controlSize(.small)
        }
    }
}
