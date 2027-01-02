import SwiftUI
import UniformTypeIdentifiers
import YarvisClient

struct WorkspaceDetailView: View {
    @Bindable var model: WorkspaceDetailModel

    var body: some View {
        if let detail = model.detail {
            VStack(alignment: .leading, spacing: 0) {
                WorkspaceHeader(model: model, detail: detail)
                    .padding(10)
                Divider()
                let actions = provisionActions(detail)
                if model.detailLoaded, actions.show, model.provisionLog == nil {
                    ProvisionActionBar(model: model, detail: detail, actions: actions)
                    Divider()
                }
                WorkspaceBody(model: model, detail: detail)
            }
            .sheet(isPresented: $model.showArchive) {
                ArchiveSheet(model: model, detail: detail)
            }
            .sheet(isPresented: $model.showLinkWork) {
                LinkWorkSheet(model: model, detail: detail)
            }
        } else if let error = model.loadError {
            VStack(spacing: 8) {
                Text(error).foregroundStyle(.red)
                Button("Retry", action: model.reload)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        } else {
            ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }
}

// MARK: - Header

/// The name, status and path, the agent and archive actions, then the repos,
/// PRs and linked work. Rows wrap in a narrow window, and the lower half
/// folds away for more room to work.
private struct WorkspaceHeader: View {
    @Bindable var model: WorkspaceDetailModel
    let detail: WorkspaceDetail
    @AppStorage("workspaces.headerCollapsed") private var collapsed = false

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Button { collapsed.toggle() } label: {
                    Image(systemName: collapsed ? "chevron.right" : "chevron.down").frame(width: 12)
                }
                .buttonStyle(.borderless)
                .help(collapsed ? "Show repos, PRs and linked work" : "Hide repos, PRs and linked work")
                .accessibilityLabel(collapsed ? "Show details" : "Hide details")
                FlowLayout(spacing: 8) {
                    WorkspaceNameHeading(name: detail.name, prNumber: detail.mainPrNumber, rename: model.rename)
                    WorkspaceStatusChip(status: detail.status)
                    AgentActivityIndicator(activity: model.page?.agentActivity[detail.id])
                    if detail.codeInContainer { InContainerChip() }
                    HStack(spacing: 4) {
                        Text(detail.rootPath)
                            .font(.caption.monospaced())
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                            .truncationMode(.head)
                        CopyButton(text: detail.rootPath, help: "Copy the workspace's path")
                    }
                }
            }
            if let error = model.agentError {
                Text(error).font(.caption).foregroundStyle(.red).fixedSize(horizontal: false, vertical: true)
            }
            WorkspaceSessions(sessions: model.page?.liveSessions ?? [])
            FlowLayout(spacing: 8) {
                if model.showsHarnessPicker {
                    Picker("Agent harness", selection: Binding(
                        get: { chosenHarness(model.agentConfig, picked: model.pickedHarness)?.id ?? "" },
                        set: { model.pickedHarness = $0 })) {
                        ForEach(model.agentConfig.harnesses) { Text($0.name).tag($0.id) }
                    }
                    .labelsHidden()
                    .fixedSize()
                }
                if model.showsStartButton {
                    Button(model.startButtonLabel, action: model.startAgent)
                        .disabled(model.startingAgent)
                }
                if detail.isActive, !detail.codeInContainer {
                    Button("Teammates") { model.openTab(.teammates) }
                }
                if !detail.isArchived {
                    Button("Link work…") { model.showLinkWork = true }
                    let label = archiveButtonLabel(detail)
                    Button(label) { model.showArchive = true }
                        .disabled(label == "Archiving…")
                }
            }
            if !collapsed {
                if let note = model.agentConfigError {
                    Text(note).font(.caption).foregroundStyle(.secondary)
                }
                if !detail.repos.isEmpty {
                    FlowLayout(spacing: 6) {
                        ForEach(detail.repos) { RepoChip(model: model, repo: $0, hasCheckout: !detail.codeInContainer) }
                    }
                }
                if detail.isActive, !detail.readyRepos.isEmpty {
                    PrBlock(model: model, detail: detail)
                }
                LinkedWorkRows(model: model, detail: detail)
            }
            if let error = model.actionError {
                Text(error).font(.caption).foregroundStyle(.red)
            }
        }
    }
}

/// The name, with an inline rename. Enter or leaving the field saves,
/// Escape cancels, and a failure keeps the field open.
private struct WorkspaceNameHeading: View {
    let name: String
    let prNumber: Int?
    let rename: (String) async -> String?
    @State private var editing = false
    @State private var draft = ""
    @State private var error: String?
    @State private var saving = false
    @FocusState private var focused: Bool

    var body: some View {
        HStack(spacing: 6) {
            if editing {
                TextField("Name", text: $draft)
                    .textFieldStyle(.roundedBorder)
                    .frame(minWidth: 200, maxWidth: 360)
                    .focused($focused)
                    .onSubmit(save)
                    .onExitCommand {
                        editing = false
                        error = nil
                    }
                    .onChange(of: draft) { _, new in
                        if new.count > 200 { draft = String(new.prefix(200)) }
                    }
                    .onChange(of: focused) { _, isFocused in
                        if !isFocused && editing { save() }
                    }
                    .disabled(saving)
                if let error { Text(error).font(.caption).foregroundStyle(.red) }
            } else {
                Text(name).font(.title3.weight(.semibold)).lineLimit(1)
                if let prNumber {
                    Text(verbatim: "#\(prNumber)").font(.title3).foregroundStyle(.secondary).fixedSize()
                }
                Button("Rename") {
                    draft = name
                    error = nil
                    editing = true
                    focused = true
                }
                .buttonStyle(.borderless)
                .controlSize(.small)
                .help("Rename this workspace. Its folder and branch keep their current names.")
            }
        }
    }

    private func save() {
        guard !saving else { return }
        saving = true
        Task {
            defer { saving = false }
            if let failure = await rename(draft) {
                error = failure
            } else {
                editing = false
                error = nil
            }
        }
    }
}

private struct RepoChip: View {
    let model: WorkspaceDetailModel
    let repo: WorkspaceRepoDetail
    /// False for a build whose code lives in a container: there is no worktree here to copy or run in.
    let hasCheckout: Bool

    var body: some View {
        HStack(spacing: 5) {
            Text(repo.repo.name).font(.caption.weight(.medium))
            Text(repo.branch).font(.caption.monospaced()).foregroundStyle(.secondary)
            RepoStatusChip(status: repo.status)
            if hasCheckout {
                CopyButton(text: repo.worktreePath, help: "Copy the worktree's path")
                if let script = runScript(repo) {
                    Button("Run") { model.openTab(.run(repo: repo.id)) }
                        .buttonStyle(.borderless)
                        .controlSize(.small)
                        .help(script)
                }
                EnvControl(model: model, repo: repo, canFill: model.detail?.status == "active")
            }
            if repo.status == "error" {
                Button("Setup log") { model.openTab(.setupLog(repo: repo.id)) }
                    .buttonStyle(.borderless)
                    .foregroundStyle(.red)
                    .controlSize(.small)
            }
        }
        .padding(.horizontal, 6)
        .padding(.vertical, 3)
        .background(.quaternary.opacity(0.5), in: RoundedRectangle(cornerRadius: 6))
    }
}

/// Fills a repo's env template from 1Password into its worktree, and removes
/// the file again. Shows where the file is, never what is in it.
private struct EnvControl: View {
    let model: WorkspaceDetailModel
    let repo: WorkspaceRepoDetail
    let canFill: Bool
    @State private var running: WorkspaceDetailModel.EnvAction?
    @State private var error: String?

    var body: some View {
        if let file = repo.envFile {
            Text("\(file.path) filled\(expiry(file))").font(.caption).foregroundStyle(.secondary)
        }
        if canFill, let label = envFillLabel(repo) {
            Button(running == .fill ? "Waiting for 1Password…" : label) { run(.fill) }
                .buttonStyle(.borderless).controlSize(.small)
                .disabled(running != nil)
                .help("Reads this repo's env template from 1Password and writes it into the worktree. Anything running there, coding agents included, can read the file.")
        }
        if repo.envFile != nil {
            Button(running == .remove ? "Removing…" : "Remove secrets") { run(.remove) }
                .buttonStyle(.borderless).controlSize(.small)
                .disabled(running != nil)
        }
        if let error { Text(error).font(.caption).foregroundStyle(.red) }
    }

    private func expiry(_ file: WorkspaceEnvFile) -> String {
        guard let at = file.expiresAt.flatMap(parseISODate) else { return "" }
        return ", removed " + at.formatted(.dateTime.weekday(.abbreviated).hour().minute())
    }

    private func run(_ action: WorkspaceDetailModel.EnvAction) {
        running = action
        error = nil
        Task {
            defer { running = nil }
            error = await model.changeEnv(repo: repo.id, action)
        }
    }
}

// MARK: - PRs

private struct PrBlock: View {
    let model: WorkspaceDetailModel
    let detail: WorkspaceDetail

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            ForEach(detail.readyRepos) { repo in
                RepoPrStatus(model: model, repo: repo, showName: detail.repos.count > 1)
            }
            HStack(spacing: 8) {
                Button("Detect PRs again", action: model.detectPrs)
                    .controlSize(.small)
                    .disabled(model.detecting)
                if let note = model.detectNote {
                    Text(note.text).font(.caption).foregroundStyle(note.isError ? .red : .secondary)
                }
            }
        }
    }
}

private struct RepoPrStatus: View {
    let model: WorkspaceDetailModel
    let repo: WorkspaceRepoDetail
    let showName: Bool
    @State private var expanded = false

    /// More folded PRs than this scroll, so the header leaves room for the tabs below.
    private static let maxUnscrolledPrs = 6

    var body: some View {
        let prs = (repo.prs ?? []).filter { $0.prNumber != nil }
        let (shown, folded) = foldPrs(prs)
        VStack(alignment: .leading, spacing: 3) {
            FlowLayout(spacing: 6) {
                if showName { Text(repo.repo.name).font(.caption.weight(.medium)) }
                if prs.isEmpty {
                    Text(repo.prsPolledAt != nil ? "No PR yet" : "PR not polled yet")
                        .font(.caption).foregroundStyle(.secondary)
                }
                if let error = repo.prsPollError {
                    Text("Couldn't search for PRs: \(error)").font(.caption).foregroundStyle(.red)
                }
                if let sync = model.sync[repo.id] {
                    ForEach(syncChips(sync), id: \.text) { chip in
                        Chip(text: chip.text, color: chip.isPull ? .orange : .secondary)
                    }
                }
                if let sync = model.sync[repo.id] {
                    SyncActionsControl(model: model, repo: repo, sync: sync)
                }
                if let checkedOut = branchDrift(model.sync[repo.id], tracked: repo.branch) {
                    Chip(text: "On \(checkedOut), tracking \(repo.branch)", color: .orange)
                    Button("Track current branch") { model.trackCurrentBranch(repo: repo.id) }
                        .controlSize(.small)
                        .help("Track \(checkedOut) instead of \(repo.branch). PRs from \(repo.branch) are unlinked and PRs are searched for again.")
                }
                LinkPrControl(model: model, workspaceRepoId: repo.id)
                if let error = model.prErrors[repo.id] {
                    Text(error).font(.caption).foregroundStyle(.red)
                }
            }
            rows(shown)
            if !folded.isEmpty {
                FlowLayout(spacing: 6) {
                    Button(expanded ? "▾ Hide \(folded.count) PRs" : "▸ Show \(folded.count) more PRs") {
                        expanded.toggle()
                    }
                    .controlSize(.small)
                    ForEach(prGlanceCounts(folded), id: \.glance) { state in
                        Text("\(state.glance.icon) \(state.count)")
                            .font(.caption)
                            .foregroundStyle(prGlanceColor(state.glance))
                            .help("\(state.glance.label): \(state.count)")
                            .accessibilityLabel("\(state.glance.label): \(state.count)")
                    }
                }
                if expanded {
                    if folded.count > Self.maxUnscrolledPrs {
                        ScrollView { rows(folded).frame(maxWidth: .infinity, alignment: .leading) }
                            .frame(height: 160)
                    } else {
                        rows(folded)
                    }
                }
            }
        }
    }

    private func rows(_ prs: [WorkspaceRepoPr]) -> some View {
        VStack(alignment: .leading, spacing: 3) {
            ForEach(prs, id: \.prNumber) { pr in
                PrRow(model: model, repo: repo, pr: pr)
            }
        }
    }
}

private struct PrRow: View {
    let model: WorkspaceDetailModel
    let repo: WorkspaceRepoDetail
    let pr: WorkspaceRepoPr
    @State private var openingReview = false
    @State private var reviewError: String?

    private func openInReview(_ number: Int) {
        guard let review = model.app.review else { return }
        let ref = linkedPrRef(url: pr.prUrl, owner: repo.repo.owner, repo: repo.repo.repo, number: number)
        openingReview = true
        reviewError = nil
        Task {
            defer { openingReview = false }
            do { try await review.openPr(ref) } catch { reviewError = error.localizedDescription }
        }
    }

    var body: some View {
        let number = pr.prNumber ?? 0
        let state = pr.prState ?? "open"
        FlowLayout(spacing: 6) {
            Text("#\(number)").font(.caption.monospaced())
            Chip(text: state, color: prStateColor(state))
            if pr.isDraft == true { Chip(text: "draft") }
            if let review = prReview(pr.reviewDecision) {
                Chip(text: review.label, color: review.approved ? .green : .orange)
            }
            if let head = pr.headBranch, head != repo.branch {
                Text(head).font(.caption.monospaced()).foregroundStyle(.secondary)
            }
            Text(checksLabel(pr.checkRollup)).font(.caption).foregroundStyle(checksColor(pr.checkRollup))
            if hasConflicts(pr.mergeable) { Chip(text: "⚠ merge conflicts", color: .red) }
            Button(openingReview ? "Opening…" : "Open in review workspace") { openInReview(number) }
                .buttonStyle(.borderless).controlSize(.small)
                .disabled(openingReview)
            if let reviewError { Text(reviewError).font(.caption).foregroundStyle(.red) }
            if let url = pr.prUrl {
                Button("Open ↗") { openExternal(url) }
                    .buttonStyle(.borderless).controlSize(.small)
                CopyButton(text: url, help: "Copy the PR's link")
            }
            Button("Unlink") { model.unlinkPr(repo: repo.id, number: number) }
                .buttonStyle(.borderless).controlSize(.small)
        }
        .opacity(state.lowercased() == "closed" ? 0.6 : 1)
    }
}

/// Pull, merge-base and push buttons for whichever directions have work, and
/// what the last one did.
private struct SyncActionsControl: View {
    let model: WorkspaceDetailModel
    let repo: WorkspaceRepoDetail
    let sync: SyncStatus
    @State private var busy: WorkspaceRepoAction?
    @State private var note: SyncActionNote?

    var body: some View {
        HStack(spacing: 4) {
            ForEach(syncActions(sync, branch: repo.branch, base: repo.baseBranch ?? "base"), id: \.label) { item in
                Button(busy == item.action ? busyLabel(item.action) : item.label) { run(item.action) }
                    .controlSize(.small)
                    .disabled(busy != nil)
                    .help(item.help)
            }
            if let note {
                Text(note.text).font(.caption).foregroundStyle(color(note.tone))
            }
        }
    }

    private func busyLabel(_ action: WorkspaceRepoAction) -> String {
        switch action {
        case .pull: "Pulling…"
        case .mergeBase: "Merging…"
        case .push: "Pushing…"
        }
    }

    private func color(_ tone: SyncActionNote.Tone) -> Color {
        switch tone {
        case .ok: .secondary
        case .warning: .orange
        case .error: .red
        }
    }

    private func run(_ action: WorkspaceRepoAction) {
        busy = action
        note = nil
        Task {
            defer { busy = nil }
            note = await model.runRepoAction(repo: repo.id, action)
        }
    }
}

private struct LinkPrControl: View {
    let model: WorkspaceDetailModel
    let workspaceRepoId: String
    @State private var open = false
    @State private var input = ""
    @State private var error: String?
    @State private var busy = false

    var body: some View {
        if open {
            HStack(spacing: 4) {
                TextField("PR #", text: $input)
                    .textFieldStyle(.roundedBorder)
                    .frame(width: 70)
                    .onSubmit(link)
                    .onExitCommand(perform: close)
                Button("Link", action: link).controlSize(.small).disabled(busy)
                Button("Cancel", action: close).controlSize(.small)
                if let error { Text(error).font(.caption).foregroundStyle(.red) }
            }
        } else {
            Button("Link PR") { open = true }
                .buttonStyle(.borderless).controlSize(.small)
        }
    }

    private func close() {
        open = false
        input = ""
        error = nil
    }

    private func link() {
        busy = true
        Task {
            defer { busy = false }
            if let failure = await model.linkPr(repo: workspaceRepoId, input: input) {
                error = failure
            } else {
                close()
            }
        }
    }
}

private struct LinkedWorkRows: View {
    let model: WorkspaceDetailModel
    let detail: WorkspaceDetail

    var body: some View {
        let archived = detail.isArchived
        if !detail.tasks.isEmpty {
            FlowLayout(spacing: 10) {
                ForEach(detail.tasks) { task in
                    HStack(spacing: 2) {
                        Text("\(task.status == "done" ? "✓" : "○") \(task.title)")
                            .font(.caption)
                            .foregroundStyle(task.status == "done" ? .green : .primary)
                        if !archived {
                            RemoveButton(label: "Unlink \(task.title)") { model.unlinkTask(task) }
                        }
                    }
                }
            }
        }
        if !detail.issues.isEmpty {
            FlowLayout(spacing: 10) {
                ForEach(detail.issues) { issue in
                    HStack(spacing: 3) {
                        Chip(text: issue.provider)
                        let title = issue.title ?? issue.externalId
                        if issue.url != nil {
                            Button(title) { openExternal(issue.url) }.buttonStyle(.link).font(.caption)
                        } else {
                            Text(title).font(.caption)
                        }
                        if !archived {
                            RemoveButton(label: "Unlink \(title)") { model.unlinkIssue(issue) }
                        }
                    }
                }
            }
        }
    }
}

// MARK: - Provisioning

private struct ProvisionActionBar: View {
    let model: WorkspaceDetailModel
    let detail: WorkspaceDetail
    let actions: ProvisionActions

    var body: some View {
        HStack(spacing: 8) {
            Button(actions.label, action: model.provision)
            if actions.showIgnore {
                Button("Ignore and use anyway", action: model.ignoreFailure)
                if let error = model.ignoreError {
                    Text(error).font(.caption).foregroundStyle(.red)
                } else if let error = detail.error {
                    Text(error).font(.caption).foregroundStyle(.red).lineLimit(3)
                }
            }
            if let error = model.provisionError {
                Text(error).font(.caption).foregroundStyle(.red)
            }
            Spacer()
        }
        .padding(10)
    }
}

/// A monospaced log that keeps its end in view as it grows.
struct LogPane: View {
    let text: String

    var body: some View {
        ScrollViewReader { proxy in
            ScrollView {
                Text(text.isEmpty ? "Starting…" : text)
                    .font(.caption.monospaced())
                    .foregroundStyle(text.isEmpty ? .secondary : .primary)
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(10)
                Color.clear.frame(height: 1).id("end")
            }
            .onAppear { proxy.scrollTo("end", anchor: .bottom) }
            .onChange(of: text) { proxy.scrollTo("end", anchor: .bottom) }
        }
    }
}

// MARK: - Body

private struct WorkspaceBody: View {
    @Bindable var model: WorkspaceDetailModel
    let detail: WorkspaceDetail

    var body: some View {
        if let log = model.provisionLog {
            LogPane(text: log)
        } else if detail.isArchived {
            ArchivedView(detail: detail)
        } else {
            HSplitView {
                WorkspaceMainTabs(model: model)
                    .frame(minWidth: 360, maxWidth: .infinity, maxHeight: .infinity)
                Group {
                    if detail.codeInContainer {
                        Text("The code lives in this build's container.")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .padding(12)
                            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                    } else if detail.isTearingDown {
                        Text("Removing worktrees…")
                            .foregroundStyle(.secondary)
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                    } else {
                        WorkspaceSidePanel(model: model)
                    }
                }
                .frame(minWidth: 220, idealWidth: 300, maxWidth: 520, maxHeight: .infinity)
            }
        }
    }
}

private struct ArchivedView: View {
    let detail: WorkspaceDetail

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text("This workspace is archived. Its worktrees have been removed.")
                .foregroundStyle(.secondary)
            if let summary = detail.summary, !summary.isEmpty {
                GroupBox("Summary") {
                    Text(summary).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
                }
            }
            if let url = detail.mergedPrUrl, !url.isEmpty {
                Button(url) { openExternal(url) }.buttonStyle(.link)
            }
            ForEach(detail.tasks) { task in
                Text("\(task.status == "done" ? "✓" : "○") \(task.title)")
            }
            Spacer()
        }
        .padding(16)
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// Marks a drag as a workspace tab, so an editor doesn't take it as text and a
/// terminal doesn't take it as a file.
private let workspaceTabType = UTType(exportedAs: "dev.yarvis.workspace-tab")

/// The workspace's tabs, one showing or two at once. The bodies are siblings
/// placed by frame, so changing sides doesn't rebuild a tab's view.
private struct WorkspaceMainTabs: View {
    @Bindable var model: WorkspaceDetailModel
    @State private var dragged: WorkspaceTab?
    @State private var hint: CGRect?
    /// The ratio while the divider is dragged; saved when the drag ends.
    @State private var dragRatio: Double?
    private static let stripHeight: CGFloat = 32

    var body: some View {
        GeometryReader { geo in
            let tabs = model.tabs
            let frames = SplitTabsFrames(size: geo.size, strip: Self.stripHeight, direction: tabs.direction,
                                         ratio: dragRatio ?? tabs.ratio)
            ZStack(alignment: .topLeading) {
                ForEach(tabs.sides, id: \.self) { side in
                    strip(side).place(in: frames.strips[side])
                }
                ForEach(tabs.sides.map { (side: $0, tab: tabs.shown(on: $0)) }, id: \.tab) { shown in
                    content(shown.tab)
                        .environment(\.sideInUse, shown.side == tabs.focusedSide)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                        .background(ClickReporter { model.focusSide(shown.side) })
                        .clipped()
                        .place(in: frames.bodies[shown.side])
                }
                if let divider = frames.divider, let direction = tabs.direction {
                    dividerView(direction, size: geo.size).place(in: divider)
                }
                if let hint {
                    Rectangle().fill(Color.accentColor.opacity(0.15))
                        .border(Color.accentColor.opacity(0.6), width: 2)
                        .allowsHitTesting(false)
                        .place(in: hint)
                }
            }
            .coordinateSpace(name: "workspaceTabs")
            .onDrop(of: [workspaceTabType], delegate: TabDrop(model: model, frames: frames, dragged: $dragged, hint: $hint))
        }
    }

    private func strip(_ side: TabSide) -> some View {
        let shown = model.tabs.shown(on: side)
        let focused = model.tabs.direction != nil && model.tabs.focusedSide == side
        return HStack(spacing: 0) {
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 2) {
                    ForEach(model.tabs.tabs(on: side)) { tab in
                        HStack(spacing: 4) {
                            // Not a button, which would keep a drag from starting on the title.
                            Text(model.tabTitle(tab))
                                .fontWeight(shown == tab ? .semibold : .regular)
                                .accessibilityAddTraits(shown == tab ? [.isButton, .isSelected] : .isButton)
                                .accessibilityAction { model.select(tab) }
                            if tab != .terminals {
                                RemoveButton(label: "Close \(model.tabTitle(tab))") { model.closeTab(tab) }
                            }
                        }
                        .padding(.horizontal, 8)
                        .padding(.vertical, 4)
                        .background(shown == tab ? Color.secondary.opacity(0.15) : .clear,
                                    in: RoundedRectangle(cornerRadius: 5))
                        .contentShape(Rectangle())
                        .onTapGesture { model.select(tab) }
                        .onDrag {
                            dragged = tab
                            let item = NSItemProvider()
                            item.registerDataRepresentation(for: workspaceTabType, visibility: .ownProcess) { done in
                                done(Data(), nil)
                                return nil
                            }
                            return item
                        }
                    }
                }
                .padding(4)
            }
            if side == .first {
                Button("Side by side") { model.moveSelectedTabToOtherSide() }
                    .controlSize(.small)
                    .keyboardShortcut("\\", modifiers: .command)
                    .disabled(model.tabs.tabs.count < 2)
                    .help("Move the tab to the other side (⌘\\)")
                    .padding(.trailing, 6)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .overlay(alignment: .bottom) {
            Rectangle().fill(focused ? Color.accentColor : Color(nsColor: .separatorColor)).frame(height: 1)
        }
    }

    private func dividerView(_ direction: SplitDirection, size: CGSize) -> some View {
        let vertical = direction == .vertical
        return Rectangle().fill(Color(nsColor: .separatorColor))
            .overlay {
                Color.clear
                    .frame(width: vertical ? 8 : nil, height: vertical ? nil : 8)
                    .contentShape(Rectangle())
                    .onHover { inside in
                        if inside {
                            (vertical ? NSCursor.resizeLeftRight : NSCursor.resizeUpDown).push()
                        } else {
                            NSCursor.pop()
                        }
                    }
                    .gesture(DragGesture(coordinateSpace: .named("workspaceTabs"))
                        .onChanged { drag in
                            let ratio = vertical ? drag.location.x / max(size.width, 1)
                                : drag.location.y / max(size.height, 1)
                            let range = SplitTabs<WorkspaceTab>.ratioRange
                            dragRatio = min(max(ratio, range.lowerBound), range.upperBound)
                        }
                        .onEnded { _ in
                            if let dragRatio { model.setTabRatio(dragRatio) }
                            dragRatio = nil
                        })
            }
    }

    @ViewBuilder private func content(_ tab: WorkspaceTab) -> some View {
        switch tab {
        case .terminals:
            if let surface = model.surface {
                TerminalSurfaceView(model: surface)
            } else {
                Spacer()
            }
        case .diff:
            if let diff = model.diffs[tab] { WorkspaceDiffView(model: diff, detail: model).id(tab) }
        case .editor:
            if let editor = model.editors[tab] { WorkspaceEditorView(model: editor).id(tab) }
        case .setupLog(let repo):
            let wr = model.repo(repo)
            VStack(alignment: .leading, spacing: 0) {
                if let error = wr?.error {
                    Text(error).font(.caption).foregroundStyle(.red).padding(8)
                }
                if let code = wr?.setupExitCode {
                    Text("exit code \(code)").font(.caption).foregroundStyle(.secondary).padding(.horizontal, 8)
                }
                LogPane(text: wr?.setupLog ?? "No setup output.")
            }
        case .teammates:
            WorkspaceTeammatesView(model: model)
        case .run(let repo):
            let wr = model.repo(repo)
            VStack(alignment: .leading, spacing: 0) {
                HStack(spacing: 4) {
                    Text("run · \(wr?.repo.name ?? "repo")")
                    Text(wr?.repo.runScript ?? "").font(.caption.monospaced()).foregroundStyle(.tertiary)
                }
                .font(.caption).foregroundStyle(.secondary)
                .padding(.horizontal, 8).padding(.vertical, 4)
                if let controller = model.runs[repo] {
                    TerminalHost(controller: controller).id(ObjectIdentifier(controller))
                } else {
                    ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
                }
            }
        }
    }
}

private extension View {
    func place(in rect: CGRect?) -> some View {
        let rect = rect ?? .zero
        return frame(width: rect.width, height: rect.height).offset(x: rect.minX, y: rect.minY)
    }
}

/// Splits the view, or moves a tab to the other side, where a dragged tab lands.
private struct TabDrop: DropDelegate {
    let model: WorkspaceDetailModel
    let frames: SplitTabsFrames
    @Binding var dragged: WorkspaceTab?
    @Binding var hint: CGRect?

    private func landing(_ info: DropInfo) -> (side: TabSide, direction: SplitDirection, area: CGRect)? {
        // A lone tab has nothing to split from.
        guard let dragged, model.tabs.tabs.contains(dragged), model.tabs.tabs.count > 1 else { return nil }
        return frames.landing(at: info.location, from: model.tabs.side(of: dragged),
                              stacked: NSEvent.modifierFlags.contains(.option))
    }

    func dropUpdated(info: DropInfo) -> DropProposal? {
        let area = landing(info)?.area
        if hint != area { hint = area }
        // Copy, because holding Option rules out a move.
        return DropProposal(operation: area == nil ? .cancel : .copy)
    }

    func dropExited(info: DropInfo) { hint = nil }

    func performDrop(info: DropInfo) -> Bool {
        let to = landing(info)
        let tab = dragged
        hint = nil
        dragged = nil
        guard let to, let tab else { return false }
        model.moveTab(tab, to: to.side, to.direction)
        return true
    }
}

/// Reports a click anywhere in its area, including one an AppKit terminal or
/// editor in front of it handles.
private struct ClickReporter: NSViewRepresentable {
    let onClick: () -> Void

    func makeNSView(context: Context) -> ReporterView { ReporterView() }

    func updateNSView(_ view: ReporterView, context: Context) { view.onClick = onClick }

    final class ReporterView: NSView {
        var onClick: (() -> Void)?
        // Read in deinit, which isn't on the main actor; only the main actor writes it.
        nonisolated(unsafe) private var monitor: Any?

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            if let monitor { NSEvent.removeMonitor(monitor) }
            monitor = nil
            guard window != nil else { return }
            monitor = NSEvent.addLocalMonitorForEvents(matching: .leftMouseDown) { [weak self] event in
                // AppKit calls local monitors on the main thread.
                nonisolated(unsafe) let click = event
                MainActor.assumeIsolated {
                    guard let self, click.window === self.window,
                          self.bounds.contains(self.convert(click.locationInWindow, from: nil)) else { return }
                    self.onClick?()
                }
                return event
            }
        }

        deinit {
            if let monitor { NSEvent.removeMonitor(monitor) }
        }
    }
}
