import Foundation
import Observation
import YarvisClient

/// The Tasks page: the user's open tasks, grouped by day, and the add form.
@MainActor @Observable
final class TasksModel {
    private unowned let app: AppModel
    private let client: YarvisClient

    /// Nil until the first load answers, so the page shows "Loading tasks…"
    /// only when it has nothing to show.
    private(set) var tasks: [UserTask]?
    private(set) var refreshing = false
    var error: String?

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
            let next = try await client.openUserTasks()
            guard generation == self.generation else { return }
            tasks = next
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

    func delete(_ task: UserTask) async {
        await act { try await self.client.deleteUserTask(id: task.id) }
    }

    /// Opens the New workspace form with the task's name and link filled in.
    /// With `startWork`, the agent starts on the task once the workspace is ready.
    func createWorkspace(for task: UserTask, startWork: Bool) {
        app.section = .workspaces
        app.workspaces?.startNewWorkspace(name: task.title, taskId: task.id, startWork: startWork ? true : nil)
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
