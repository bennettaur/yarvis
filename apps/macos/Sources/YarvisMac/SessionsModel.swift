import Foundation
import Observation
import YarvisClient

/// The Sessions page: the sessions running now, and Claude Code's saved
/// sessions and plans on the server's machine. Read-only, as the web's
/// `SessionsPanel` shows them.
@MainActor @Observable
final class SessionsModel {
    enum View: String, CaseIterable, Identifiable {
        case live, sessions, plans
        var id: String { rawValue }
        var title: String { rawValue.capitalized }
    }

    private unowned let app: AppModel
    private let client: YarvisClient

    var view: View = .sessions
    /// Nil until the first read answers. A failed poll keeps the last list.
    private(set) var live: [LiveSession]?
    private(set) var liveError: String?
    private(set) var projects: [CcProject] = []
    private(set) var projectDir = ""
    private(set) var sessions: [CcSession] = []
    /// The open session's transcript; nil shows the list.
    var transcript: [CcTranscriptEntry]?
    private(set) var plans: [CcPlan] = []
    /// The open plan's text; nil shows the list.
    var planContent: String?
    /// One per list, so a failed read hides only its own empty state. The
    /// last two also hold a failure to open a transcript or a plan.
    private(set) var projectsError: String?
    private(set) var sessionsError: String?
    private(set) var plansError: String?

    private(set) var initialLoading = true
    private(set) var plansLoading = true
    private(set) var sessionsLoading = false
    private(set) var transcriptLoading = false
    private(set) var planLoading = false

    private var started = false
    /// Counts project selections so a slow answer for a project the user has
    /// already left can't overwrite the current one or clear its spinner.
    private var latestProject = 0

    init(app: AppModel, client: YarvisClient) {
        self.app = app
        self.client = client
    }

    func stop() {
        latestProject += 1
    }

    /// Reads the lists again. The selected project, and a transcript open in
    /// it, stay up when the project is still there.
    func resync() {
        guard started else { return }
        Task { await load(initial: false) }
    }

    func appeared() {
        guard !started else { return }
        started = true
        Task { await load(initial: true) }
    }

    private func load(initial: Bool) async {
        async let plansDone: Void = loadPlans()
        do {
            let found = try await client.ccProjects()
            projects = found
            projectsError = nil
            // Read after the await, so a project picked while it ran is kept.
            if !initial, found.contains(where: { $0.dir == projectDir }) {
                await refreshSessions()
            } else if let first = found.first {
                await selectProject(first.dir)
            } else {
                latestProject += 1
                projectDir = ""
                sessions = []
                sessionsError = nil
                transcript = nil
            }
        } catch {
            projectsError = error.localizedDescription
        }
        initialLoading = false
        await plansDone
    }

    /// Reloads the selected project's sessions behind what's on screen.
    private func refreshSessions() async {
        let seq = latestProject
        do {
            let next = try await client.ccSessions(projectDir: projectDir)
            guard seq == latestProject else { return }
            sessions = next
            sessionsError = nil
        } catch {
            if seq == latestProject { sessionsError = error.localizedDescription }
        }
    }

    private func loadPlans() async {
        do {
            plans = try await client.ccPlans()
            plansError = nil
        } catch {
            plansError = error.localizedDescription
        }
        plansLoading = false
    }

    func refreshLive() async {
        do {
            let fresh = try await client.liveSessions()
            if fresh != live { live = fresh }
            liveError = nil
        } catch is CancellationError {
            // The user left the view.
        } catch let e as URLError where e.code == .cancelled {
            // The same, from the request.
        } catch {
            liveError = error.localizedDescription
        }
    }

    func open(_ session: LiveSession) {
        app.openWorkspace(id: session.workspaceId, focusSessionKey: session.sessionKey)
    }

    func selectProject(_ dir: String) async {
        latestProject += 1
        let seq = latestProject
        projectDir = dir
        sessions = []
        transcript = nil
        sessionsError = nil
        transcriptLoading = false
        sessionsLoading = true
        do {
            let next = try await client.ccSessions(projectDir: dir)
            guard seq == latestProject else { return }
            sessions = next
            // A resync during this read may have failed and left its error.
            sessionsError = nil
        } catch {
            if seq == latestProject { sessionsError = error.localizedDescription }
        }
        if seq == latestProject { sessionsLoading = false }
    }

    func openTranscript(_ session: CcSession) async {
        guard let id = session.id else { return }
        let seq = latestProject
        sessionsError = nil
        transcriptLoading = true
        do {
            let next = try await client.ccTranscript(projectDir: projectDir, sessionId: id)
            if seq == latestProject { transcript = next }
        } catch {
            if seq == latestProject { sessionsError = error.localizedDescription }
        }
        if seq == latestProject { transcriptLoading = false }
    }

    func openPlan(_ plan: CcPlan) async {
        plansError = nil
        planLoading = true
        do {
            planContent = try await client.ccPlan(name: plan.name)
        } catch {
            plansError = error.localizedDescription
        }
        planLoading = false
    }
}
