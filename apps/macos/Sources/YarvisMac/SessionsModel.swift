import Foundation
import Observation
import YarvisClient

/// The Sessions page: Claude Code's sessions and plans on the server's
/// machine, read-only, as the web's `SessionsPanel` shows them.
@MainActor @Observable
final class SessionsModel {
    enum View: String, CaseIterable, Identifiable {
        case sessions, plans
        var id: String { rawValue }
        var title: String { rawValue.capitalized }
    }

    private let client: YarvisClient

    var view: View = .sessions
    private(set) var projects: [CcProject] = []
    private(set) var projectDir = ""
    private(set) var sessions: [CcSession] = []
    /// The open session's transcript; nil shows the list.
    var transcript: [CcTranscriptEntry]?
    private(set) var plans: [CcPlan] = []
    /// The open plan's text; nil shows the list.
    var planContent: String?
    private(set) var error: String?

    private(set) var initialLoading = true
    private(set) var plansLoading = true
    private(set) var sessionsLoading = false
    private(set) var transcriptLoading = false
    private(set) var planLoading = false

    private var started = false
    /// Counts project selections so a slow answer for a project the user has
    /// already left can't overwrite the current one or clear its spinner.
    private var latestProject = 0

    init(client: YarvisClient) {
        self.client = client
    }

    func stop() {
        latestProject += 1
    }

    func handle(_ event: ServerEvent) {
        if event.kind == "sidecar.started" { resync() }
    }

    /// Reads the lists again, keeping the selected project when it's still there.
    func resync() {
        guard started else { return }
        Task { await load(keeping: projectDir) }
    }

    func appeared() {
        guard !started else { return }
        started = true
        Task { await load(keeping: nil) }
    }

    private func load(keeping dir: String?) async {
        async let plansDone: Void = loadPlans()
        do {
            let found = try await client.ccProjects()
            projects = found
            if let pick = found.first(where: { $0.dir == dir }) ?? found.first {
                await selectProject(pick.dir)
            } else {
                projectDir = ""
                sessions = []
            }
        } catch {
            fail(error)
        }
        initialLoading = false
        await plansDone
    }

    private func loadPlans() async {
        do {
            plans = try await client.ccPlans()
        } catch {
            fail(error)
        }
        plansLoading = false
    }

    func selectProject(_ dir: String) async {
        latestProject += 1
        let seq = latestProject
        projectDir = dir
        transcript = nil
        transcriptLoading = false
        sessionsLoading = true
        do {
            let next = try await client.ccSessions(projectDir: dir)
            if seq == latestProject { sessions = next }
        } catch {
            if seq == latestProject { fail(error) }
        }
        if seq == latestProject { sessionsLoading = false }
    }

    func openTranscript(_ session: CcSession) async {
        guard let id = session.id else { return }
        let seq = latestProject
        transcriptLoading = true
        do {
            let next = try await client.ccTranscript(projectDir: projectDir, sessionId: id)
            if seq == latestProject { transcript = next }
        } catch {
            if seq == latestProject { fail(error) }
        }
        if seq == latestProject { transcriptLoading = false }
    }

    func openPlan(_ plan: CcPlan) async {
        planLoading = true
        do {
            planContent = try await client.ccPlan(name: plan.name)
        } catch {
            fail(error)
        }
        planLoading = false
    }

    private func fail(_ error: Error) {
        self.error = error.localizedDescription
    }
}
