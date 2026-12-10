import Foundation
import Observation
import YarvisClient

/// The new-workspace form, then the provision log once it is created.
@MainActor @Observable
final class NewWorkspaceModel {
    enum Branches: Equatable {
        case loading
        case loaded([String])
        case failed(String)
    }

    private unowned let app: AppModel
    private let client: YarvisClient
    /// `harness` is what the form's picker settled on, so the opened workspace's
    /// auto-started session runs on it; nil is the user's default.
    private let onCreated: @MainActor (String, String?) async -> Void
    /// From another page's "Start work": the server writes the brief and
    /// starts the agent itself.
    let startWork: Bool?

    var name: String
    var taskId: String?
    private(set) var repos: [Repo] = []
    private(set) var reposError: String?
    private(set) var tasks: [WorkspaceTask] = []
    var ticked: Set<String> = []
    private(set) var branches: [String: Branches] = [:]
    /// The existing branch picked per repo id; empty or absent is a new branch.
    var chosenBranch: [String: String] = [:]
    /// The harness the picker settled on; nil is the user's default.
    var harnessId: String?
    /// The configured harnesses, for the picker. The fallback has none, so a
    /// config that can't be read hides the picker and the default runs.
    private(set) var agentConfig = AgentConfig.fallback
    var error: String?
    private(set) var busy = false

    /// Set once the workspace exists and its provision log is showing.
    private(set) var provisioningName: String?
    private(set) var log = ""
    private var stream: Task<Void, Never>?
    /// The form closed; a create still in flight doesn't start following it.
    private var stopped = false

    init(app: AppModel, client: YarvisClient, name: String, taskId: String?, startWork: Bool?,
         onCreated: @escaping @MainActor (String, String?) async -> Void) {
        self.app = app
        self.client = client
        self.name = name
        self.taskId = taskId
        self.startWork = startWork
        self.onCreated = onCreated
        Task { await load() }
    }

    func stop() {
        stopped = true
        stream?.cancel()
    }

    private func load() async {
        do {
            repos = try await client.repos()
        } catch {
            reposError = error.localizedDescription
        }
        tasks = (try? await client.openTasks()) ?? []
        // A config that can't be read leaves the fallback, whose empty harness
        // list hides the picker: the default runs, as with a single harness.
        agentConfig = (try? await client.agentConfig()) ?? .fallback
    }

    func toggle(_ repo: Repo) {
        if ticked.contains(repo.id) {
            ticked.remove(repo.id)
        } else {
            ticked.insert(repo.id)
            switch branches[repo.id] {
            case nil, .failed?: loadBranches(repo.id)
            case .loading?, .loaded?: break
            }
        }
    }

    func loadBranches(_ repoId: String) {
        branches[repoId] = .loading
        Task {
            do {
                branches[repoId] = .loaded(try await client.repoBranches(repoId: repoId))
            } catch {
                branches[repoId] = .failed(error.localizedDescription)
            }
        }
    }

    func create() {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {
            error = "Pick a name."
            return
        }
        // In the list's order, so the workspace's repos read as the form did.
        let repoIds = repos.map(\.id).filter { ticked.contains($0) }
        let new = NewWorkspace(name: trimmed, repoIds: repoIds,
                               existingBranches: chosenBranch.filter { ticked.contains($0.key) },
                               taskId: taskId, startWork: startWork, harness: harnessId)
        busy = true
        error = nil
        Task {
            defer { busy = false }
            do {
                let created = try await app.withFreshCode { [client] in try await client.createWorkspace(new) }
                provision(created)
            } catch {
                self.error = error.localizedDescription
            }
        }
    }

    /// Follows the provision. A failure of the whole run stays on the log;
    /// anything else opens the workspace, which shows a failed repo's log.
    private func provision(_ ws: WorkspaceSummary) {
        guard !stopped else { return }
        provisioningName = ws.name
        log = ""
        stream = Task {
            var failure: String?
            do {
                for try await event in try client.provisionStream(id: ws.id) {
                    if let text = provisionLogText(event) { log += text }
                    if case .error(let message) = event { failure = message }
                }
            } catch {
                failure = error.localizedDescription
            }
            // A cancel (the form closed) ends the loop without throwing, and
            // must not open the workspace over whatever the user went to.
            guard !Task.isCancelled else { return }
            if let failure {
                self.error = failure
            } else {
                await onCreated(ws.id, harnessId)
            }
        }
    }
}
