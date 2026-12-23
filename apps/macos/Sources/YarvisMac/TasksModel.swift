import Foundation
import Observation
import YarvisClient

/// The Tasks page: open and recently finished tasks, whose to show, and the
/// add form.
@MainActor @Observable
final class TasksModel {
    private unowned let app: AppModel
    private let client: YarvisClient

    enum OwnerFilter: String, CaseIterable, Identifiable {
        case mine, yarvis, all
        var id: String { rawValue }
        var title: String {
            switch self {
            case .mine: return "Mine"
            case .yarvis: return "Yarvis"
            case .all: return "All"
            }
        }
        var owners: [UserTask.Owner] {
            switch self {
            case .mine: return [.user]
            case .yarvis: return [.yarvis]
            case .all: return [.user, .yarvis]
            }
        }
    }

    /// How many finished tasks the Done section shows for each owner.
    private static let doneLimit = 30

    var filter: OwnerFilter = .mine {
        didSet {
            guard filter != oldValue else { return }
            // The other owner's tasks don't belong under this filter.
            tasks = nil
            done = []
            error = nil
            Task { await refresh() }
        }
    }

    /// The open tasks. Nil until the first load answers, so the page shows
    /// "Loading tasks…" only when it has nothing to show.
    private(set) var tasks: [UserTask]?
    /// Newest finished first.
    private(set) var done: [UserTask] = []
    private(set) var refreshing = false
    var error: String?

    /// The one of Yarvis's tasks waiting on "Delete this task?".
    var pendingDelete: UserTask?

    var newTitle = ""
    var newScope: UserTask.Scope = .daily

    /// Bumped per load, so an older answer that lands last is dropped.
    private var generation = 0
    private var started = false

    init(app: AppModel, client: YarvisClient) {
        self.app = app
        self.client = client
    }

    func stop() {
        generation += 1
        refreshing = false
    }

    /// Reloads once the page has been opened, even if its first load failed
    /// because the server wasn't up yet.
    func resync() {
        guard started else { return }
        Task { await refresh() }
    }

    /// The page came on screen. What was loaded stays up while it reloads.
    func appeared() {
        started = true
        Task { await refresh() }
    }

    func refresh() async {
        generation += 1
        let generation = generation
        refreshing = true
        do {
            var open: [UserTask] = []
            var finished: [UserTask] = []
            for owner in filter.owners {
                async let openTasks = client.openTasks(owner: owner)
                async let doneTasks = client.doneTasks(owner: owner, limit: Self.doneLimit)
                open += try await openTasks
                finished += try await doneTasks
            }
            guard generation == self.generation else { return }
            tasks = open
            done = finished.sorted { ($0.completedAt ?? "") > ($1.completedAt ?? "") }
            error = nil
        } catch {
            guard generation == self.generation else { return }
            self.error = error.localizedDescription
        }
        refreshing = false
    }

    func add() async {
        let title = newTitle.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !title.isEmpty else { return }
        let scope = newScope
        await act {
            try await self.client.createUserTask(title: title, scope: scope,
                                                 targetDate: scope == .daily ? taskToday() : nil)
            self.newTitle = ""
        }
    }

    func complete(_ task: UserTask) async {
        await act { try await self.client.completeUserTask(id: task.id) }
    }

    func reopen(_ task: UserTask) async {
        await act { try await self.client.reopenUserTask(id: task.id) }
    }

    /// Asks first for one of Yarvis's tasks, since the user may not know what
    /// it's for. The user's own go at once.
    func requestDelete(_ task: UserTask) {
        if task.owner == .yarvis {
            pendingDelete = task
        } else {
            Task { await delete(task) }
        }
    }

    func delete(_ task: UserTask) async {
        await act { try await self.client.deleteUserTask(id: task.id) }
    }

    /// Opens the New workspace form with the task's name and link filled in.
    /// With `startWork`, the agent starts on the task once the workspace is ready.
    func createWorkspace(for task: UserTask, startWork: Bool) {
        app.section = .workspaces
        app.workspaces?.startNewWorkspace(name: task.workspaceName, taskId: task.id, startWork: startWork ? true : nil)
    }

    private func act(_ action: () async throws -> Void) async {
        do {
            try await action()
            // The last failure no longer describes the list, even if the
            // reload below is overtaken by another.
            error = nil
            await refresh()
        } catch {
            self.error = error.localizedDescription
        }
    }
}
