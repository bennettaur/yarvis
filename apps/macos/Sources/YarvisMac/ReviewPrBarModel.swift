import Foundation
import Observation
import YarvisClient

/// The PR bar's state for one PR: its review and merge actions, the
/// workspace on its branch, the conflict hand-off, and, in a review
/// workspace, moving the checkout to new commits.
@MainActor @Observable
final class ReviewPrBarModel {
    /// Weak: actions finish after awaits, by which time the workspace may be gone.
    private weak var workspace: ReviewWorkspaceModel?
    /// The PR when there is no review workspace: the PRs page's detail.
    private weak var detached: (any PrProviderSource)?
    private let client: YarvisClient
    private let workspaceId: String
    private unowned let app: AppModel
    let prId: String
    private var stopped = false

    enum Prompt: Equatable { case approve, requestChanges, close }

    /// The open comment prompt, if any.
    var prompt: Prompt? {
        didSet {
            guard prompt != oldValue else { return }
            approval = prompt == .approve ? source.map { ApprovalForm(ref: $0.ref, opened: $0.seen) } : nil
        }
    }
    /// What the open approval prompt approves.
    private var approval: ApprovalForm?
    var promptBody = ""
    /// A review, merge or ready action is running; the others wait for it.
    private(set) var busy = false
    var actionError: String?
    /// Set by an approval, until the detail reads it back.
    private(set) var justApproved = false

    /// Where a registered key can sign an approval; nil until read, and when none can.
    private(set) var signingPage: URL?

    /// The Yarvis workspace on the PR's branch; nil when there is none.
    private(set) var linkedWorkspace: WorkspaceForPr?
    private(set) var workspaceLookedUp = false
    private(set) var startingWorkspace = false
    var workspaceError: String?

    enum ConflictStep: Equatable {
        case idle, pending
        case needsConfirm(reason: String)
        case done(AgentHandOff)
        case confirmAgain(AgentHandOff)
    }

    private(set) var conflictStep = ConflictStep.idle
    var conflictError: String?
    /// Reads made so far while the provider is still working out mergeability.
    var mergeabilityRechecks = 0

    enum RefreshPhase: Equatable {
        case idle
        case refreshing(line: String?)
        /// `target` is the provider head the refresh was started for.
        case done(target: String?)
        case failed(String)
    }

    private(set) var refreshPhase = RefreshPhase.idle
    private var refreshTask: Task<Void, Never>?
    /// What "Mark reviewed here" said, until the next action.
    var markMessage: String?
    private(set) var marking = false

    init(workspace: ReviewWorkspaceModel, prId: String) {
        self.workspace = workspace
        client = workspace.client
        workspaceId = workspace.id
        app = workspace.page.app
        self.prId = prId
    }

    /// For a PR outside any review workspace, which has no checkout to update.
    init(source: any PrProviderSource, app: AppModel) {
        detached = source
        client = source.client
        workspaceId = ""
        self.app = app
        prId = source.ref.key
    }

    func stop() {
        stopped = true
        refreshTask?.cancel()
        refreshTask = nil
    }

    private var pr: ReviewPrModel? { workspace?.prs[prId] }
    private var source: (any PrProviderSource)? { detached ?? pr }

    // MARK: Review and merge

    /// Said in the approval prompt once the PR has moved on from the commit it was opened at.
    var approvalNotice: String? {
        guard let pr = source else { return nil }
        return approval?.notice(shown: pr.seen.headSha, newCommits: pr.hasNewerCommits)
    }

    var approved: Bool { justApproved || source?.detail.value?.viewerReview == .approved }

    /// Runs one provider write, then reads back what it changed.
    private func run(_ write: @escaping (YarvisClient, PrRef, SeenCommits) async throws -> Void,
                     afterReview: Bool, onSuccess: (() -> Void)? = nil) {
        guard let pr = source, !busy else { return }
        busy = true
        actionError = nil
        let (ref, seen) = (pr.ref, pr.seen)
        Task { [client] in
            defer { busy = false }
            do {
                try await write(client, ref, seen)
                onSuccess?()
                prompt = nil
                promptBody = ""
                if afterReview { pr.invalidateLastReview() }
                pr.loadDetail(force: true)
                pr.loadStack(force: true)
            } catch {
                actionError = error.localizedDescription
            }
        }
    }

    func markReady() {
        run({ client, ref, _ in try await client.applyReviewAction(ref, .publish) }, afterReview: false)
    }

    func submitPrompt() {
        guard let prompt else { return }
        if prompt != .close, let refusal = source?.reviewRefusal {
            actionError = refusal
            return
        }
        let body = promptBody.trimmingCharacters(in: .whitespacesAndNewlines)
        switch prompt {
        case .approve:
            guard let approval else { return }
            run({ client, _, _ in
                try await approval.send(client, body: body.isEmpty ? nil : body)
            }, afterReview: true, onSuccess: { self.justApproved = true })
        case .requestChanges:
            guard !body.isEmpty else { return }
            run({ client, ref, seen in
                try await client.applyReviewAction(ref, .requestChanges, body: body, seen: seen)
            }, afterReview: true)
        case .close:
            run({ client, ref, _ in
                try await client.closePr(ref, comment: body.isEmpty ? nil : body)
            }, afterReview: false)
        }
    }

    /// A merge or auto-merge waiting on the user's confirmation, pinned to
    /// the commit that was on screen when they picked it.
    struct PendingMerge: Identifiable, Equatable {
        let id = UUID()
        let op: MergeOperation
        let method: MergeMethod
        let head: String
    }

    /// Why a confirmed merge didn't go out, so the sheet stays open saying so
    /// rather than closing as if it had.
    struct MergeNotSent: LocalizedError {
        let errorDescription: String?
    }

    var pendingMerge: PendingMerge?

    func merge(_ method: MergeMethod) { askToMerge(.merge, method) }

    func enableAutoMerge(_ method: MergeMethod) { askToMerge(.enableAutoMerge, method) }

    /// Reads which rules the merge would skip, then asks, naming each.
    func mergePastRules(_ method: MergeMethod) {
        guard let pr = source, !busy else { return }
        switch resolveMergePin(head: pr.mergePin.head, refusal: pr.mergePin.refusal) {
        case .refused(let reason):
            actionError = reason
        case .pinned(let head):
            busy = true
            actionError = nil
            let ref = pr.ref
            Task { [client] in
                defer { busy = false }
                do {
                    let offer = try await client.mergeBypass(ref)
                    guard !stopped else { return }
                    if let refusal = bypassRefusal(offer, method: method, head: head) {
                        actionError = refusal
                    } else {
                        pendingMerge = PendingMerge(op: .mergePastRules(offer), method: method, head: head)
                    }
                } catch {
                    actionError = error.localizedDescription
                }
            }
        }
    }

    /// Pins the commit on screen and asks first; with none to pin to it
    /// shows why instead.
    private func askToMerge(_ op: MergeOperation, _ method: MergeMethod) {
        guard let pr = source, !busy else { return }
        switch resolveMergePin(head: pr.mergePin.head, refusal: pr.mergePin.refusal) {
        case .pinned(let head):
            actionError = nil
            pendingMerge = PendingMerge(op: op, method: method, head: head)
        case .refused(let reason):
            actionError = reason
        }
    }

    /// The confirmation's action. Throws so the sheet keeps the error and
    /// stays open for a retry.
    func confirmMerge(_ pending: PendingMerge) async throws {
        guard let pr = source else { throw MergeNotSent(errorDescription: "This pull request is no longer open here.") }
        guard !busy else { throw MergeNotSent(errorDescription: "Another action on this PR is still in progress") }
        busy = true
        defer { busy = false }
        actionError = nil
        let ref = pr.ref
        switch pending.op {
        case .merge: try await client.mergePr(ref, method: pending.method, headSha: pending.head)
        case .enableAutoMerge: try await client.enableAutoMerge(ref, method: pending.method, headSha: pending.head)
        case .mergePastRules(let offer):
            do {
                try await client.mergePastRules(ref, method: pending.method, confirmed: offer)
            } catch {
                // A retry would send the same rules, so the sheet closes and
                // the bar says why. Picking again reads what is skipped now.
                actionError = error.localizedDescription
            }
        }
        pr.loadDetail(force: true)
        pr.loadStack(force: true)
    }

    func disableAutoMerge() {
        run({ client, ref, _ in try await client.disableAutoMerge(ref) }, afterReview: false)
    }

    /// The detail read back: an approval it shows no longer needs holding.
    func detailChanged() {
        justApproved = false
    }

    /// Only a device with `admin` can read the keys, so for any other the
    /// button stays hidden, as on the web.
    var canReadKeys: Bool { app.device?.has(.admin) == true }

    /// A failed read keeps the last answer.
    func loadSigningPage() async {
        await app.loadDevice()
        guard case .github = source?.ref, canReadKeys else {
            signingPage = nil
            return
        }
        guard let export = try? await client.exportSecurityKeys() else { return }
        signingPage = SecurityKeyRules.signingPage(origins: export.origins, server: client.baseURL)
    }

    // MARK: The PR's workspace

    func lookUpWorkspace() {
        guard let ref = source?.ref else { return }
        Task { [client] in
            // Read each time the bar appears, since a workspace may have been
            // started or archived since. A failed read keeps the last answer.
            do { linkedWorkspace = try await client.workspaceForPr(ref) } catch {}
            workspaceLookedUp = true
        }
    }

    func openOrStartWorkspace() {
        if let linkedWorkspace {
            app.openWorkspace(id: linkedWorkspace.id)
            return
        }
        guard let ref = source?.ref, !startingWorkspace else { return }
        startingWorkspace = true
        workspaceError = nil
        Task { [client] in
            defer { startingWorkspace = false }
            do {
                let started = try await client.startWorkspaceForPr(ref)
                guard !stopped else { return }
                app.openWorkspace(id: started.workspaceId)
            } catch {
                workspaceError = error.localizedDescription
            }
        }
    }

    // MARK: Conflicts

    func resolveConflicts(confirm: Bool) {
        guard let pr = source else { return }
        let ref = pr.ref
        conflictStep = .pending
        conflictError = nil
        Task { [client] in
            do {
                let handOff = try await client.resolvePrConflicts(ref, confirm: confirm)
                if handOff.needsConfirm {
                    conflictStep = .needsConfirm(reason: handOff.reason ?? "")
                    return
                }
                conflictStep = .done(handOff)
                pr.loadDetail(force: true)
                if handOff.outcome == "created" && !stopped { app.openWorkspace(id: handOff.workspaceId) }
            } catch {
                conflictError = error.localizedDescription
                conflictStep = .idle
            }
        }
    }

    func askSendAgain() {
        if case .done(let handOff) = conflictStep { conflictStep = .confirmAgain(handOff) }
    }

    func openHandOffWorkspace(_ handOff: AgentHandOff) {
        app.openWorkspace(id: handOff.workspaceId)
    }

    func cancelConflictStep() {
        switch conflictStep {
        case .confirmAgain(let handOff): conflictStep = .done(handOff)
        default: conflictStep = .idle
        }
    }

    // MARK: The checkout

    var refreshing: Bool {
        if case .refreshing = refreshPhase { return true }
        return false
    }

    /// Moves the checkout to the PR's latest head and follows the run's log.
    func refreshCheckout() {
        guard let pr, !refreshing else { return }
        let target = pr.status.value?.headSha
        refreshPhase = .refreshing(line: nil)
        markMessage = nil
        let (ws, id) = (workspaceId, prId)
        refreshTask = Task { [client] in
            do {
                _ = try await client.refreshReviewPr(workspaceId: ws, prId: id)
                var failure: String?
                for try await event in try client.reviewPrProgress(workspaceId: ws, prId: id) {
                    guard !Task.isCancelled else { return }
                    switch event {
                    case .log(let line): refreshPhase = .refreshing(line: line)
                    case .done(_, let status, let error):
                        if error != nil || status == "failed" { failure = error ?? "The update failed." }
                    case .start: break
                    }
                }
                guard !Task.isCancelled else { return }
                await workspace?.read()
                if let failure {
                    refreshPhase = .failed(failure)
                } else {
                    refreshPhase = .done(target: target)
                    pr.invalidateLastReview()
                    pr.loadStatus(force: true)
                }
            } catch {
                guard !Task.isCancelled else { return }
                refreshPhase = .failed(error.localizedDescription)
            }
        }
    }

    func dismissRefresh() {
        refreshPhase = .idle
    }

    func markReviewedHere() {
        guard let pr, !marking else { return }
        marking = true
        markMessage = nil
        let (ws, id) = (workspaceId, prId)
        Task { [client] in
            defer { marking = false }
            do {
                let mark = try await client.markReviewedHere(workspaceId: ws, prId: id)
                markMessage = "Marked reviewed at \(mark.headSha.prefix(7)). “Since last review” starts from here now."
                pr.invalidateLastReview()
            } catch {
                actionError = error.localizedDescription
            }
        }
    }
}
