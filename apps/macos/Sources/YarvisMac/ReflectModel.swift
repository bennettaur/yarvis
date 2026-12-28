import AppKit
import Foundation
import Observation
import YarvisClient

/// The Reflect page: the reports, the one open, and when they are made.
@MainActor @Observable
final class ReflectModel {
    private unowned let app: AppModel
    private let client: YarvisClient

    /// Nil until the first read answers.
    private(set) var reports: [ReportEntry]?
    private(set) var schedule: ReportSchedule?
    /// Reports read so far, so going back to one shows it at once.
    private var details: [String: VerificationReportDetail] = [:]
    /// The report the user chose; the newest shows until then.
    private var pickedId: String?
    var settingsOpen = false
    private(set) var making = false

    private var actionError: String?
    private var listError: String?
    private var reportError: String?
    private var scheduleError: String?
    var problem: String? { actionError ?? listError ?? reportError ?? scheduleError }

    private var started = false
    private var stopped = false
    /// Reports already reported as opened, so a slow list reload doesn't send it twice.
    private var markedOpened: Set<String> = []

    /// How often a report is read again while its suggestions are written, as on the web.
    private static let pollInterval: Duration = .seconds(3)

    init(app: AppModel, client: YarvisClient) {
        self.app = app
        self.client = client
    }

    func stop() { stopped = true }

    func resync() {
        guard started else { return }
        Task { await reload() }
    }

    var selectedId: String? { pickedId ?? reports?.first?.id }
    var report: VerificationReportDetail? { selectedId.flatMap { details[$0] } }

    private var pageVisible: Bool {
        guard app.section == .reflect, NSApp.isActive,
              let window = NSApp.mainWindow ?? NSApp.keyWindow else { return false }
        return window.occlusionState.contains(.visible)
    }

    func appeared() {
        started = true
        Task { await reload() }
    }

    private func reload() async {
        async let list: Void = loadList()
        async let schedule: Void = loadSchedule()
        _ = await (list, schedule)
        await loadReport()
    }

    func select(_ id: String) {
        pickedId = id
        reportError = nil
        Task { await loadReport() }
    }

    /// Opens a report by link. It may be newer than the list on screen.
    func open(_ id: String) {
        started = true
        select(id)
        Task {
            await loadList()
            // The report can arrive before the list that says it is unread.
            await markShownOpened()
        }
    }

    private func loadList() async {
        do {
            reports = try await client.verificationReports()
            listError = nil
        } catch {
            listError = error.localizedDescription
        }
    }

    private func loadSchedule() async {
        do {
            schedule = try await client.reportSchedule()
            scheduleError = nil
        } catch {
            scheduleError = error.localizedDescription
        }
    }

    private func loadReport() async {
        guard let id = selectedId else { return }
        do {
            let read = try await client.verificationReport(id: id)
            details[id] = read
            if id == selectedId { reportError = nil }
        } catch {
            if id == selectedId { reportError = error.localizedDescription }
        }
        await markShownOpened()
    }

    /// Opening a report settles its bell item, so it counts only once shown.
    private func markShownOpened() async {
        guard !stopped, app.section == .reflect, let id = report?.id, !markedOpened.contains(id),
              reports?.contains(where: { $0.id == id && $0.openedAt == nil }) == true else { return }
        markedOpened.insert(id)
        do {
            try await client.markVerificationReportOpened(id: id)
            await loadList()
            // The list may start with a newer report, which is then the one selected.
            if report == nil { await loadReport() }
        } catch {
            markedOpened.remove(id)
            actionError = error.localizedDescription
        }
    }

    /// Reads the open report again until its suggestions are in.
    func followSuggestions() async {
        while !Task.isCancelled, report?.suggestions.state == .running {
            do { try await Task.sleep(for: Self.pollInterval) } catch { return }
            if pageVisible { await loadReport() }
        }
    }

    func makeOne() async {
        making = true
        actionError = nil
        defer { making = false }
        do {
            let id = try await client.makeVerificationReport()
            pickedId = id
            settingsOpen = false
            await loadList()
            await loadReport()
        } catch {
            actionError = error.localizedDescription
        }
    }

    func setSchedule(_ next: ReportSchedule) {
        actionError = nil
        Task {
            do {
                schedule = try await client.saveReportSchedule(next)
            } catch {
                actionError = error.localizedDescription
            }
        }
    }

    // MARK: Acting on a report

    /// Runs `action` and reads the report again. Returns why it failed.
    private func act(_ action: () async throws -> Void) async -> String? {
        var failure: String?
        do { try await action() } catch { failure = error.localizedDescription }
        await loadReport()
        return failure
    }

    func readCommentsAgain(_ reportId: String) async -> String? {
        await act { try await client.readReportCommentsAgain(id: reportId) }
    }

    func retrySuggestions(_ reportId: String) async -> String? {
        await act { try await client.retryReportSuggestions(id: reportId) }
    }

    func dismiss(_ suggestionId: String) async -> String? {
        await act { try await client.dismissImprovement(id: suggestionId) }
    }

    func startSession(_ reportId: String, suggestionIds: [String]) async -> String? {
        await act { try await client.startReportSession(id: reportId, suggestionIds: suggestionIds) }
    }

    func openPr(_ target: JSONValue) { app.attention?.navigate(target) }
    func openWorkspace(_ id: String) { app.openWorkspace(id: id) }
    func openRoutines() {
        app.headsDown?.tab = .routines
        app.section = .headsDown
    }
}
