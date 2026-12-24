import Foundation
import Observation
import YarvisClient

/// The Factory lines card: the lines as edited, and the factory-wide warning.
@MainActor @Observable
final class FactoryLinesModel {
    let client: YarvisClient

    private(set) var loaded = false
    var drafts: [FactoryLineDraft] = []
    var warning = ""
    private(set) var busy = false
    private(set) var error: String?
    private(set) var notice: String?

    init(client: YarvisClient) {
        self.client = client
    }

    func load() async {
        do {
            let settings = try await client.coreSettings()
            adoptLines(settings)
            adoptWarning(settings)
            loaded = true
            error = nil
        } catch {
            self.error = error.localizedDescription
        }
    }

    /// Saved rows keep their identity, so a login lookup still under way finds its line.
    private func adoptLines(_ settings: CoreSettings) {
        let rows = Dictionary(drafts.map { ($0.line.id, $0.id) }, uniquingKeysWith: { a, _ in a })
        drafts = (settings.factoryLines ?? []).map { FactoryLineDraft($0, id: rows[$0.id] ?? UUID()) }
    }

    private func adoptWarning(_ settings: CoreSettings) {
        warning = settings.factoryInFlightWarning.map(String.init) ?? ""
    }

    // A stale "Lines saved." next to an edited field would claim the new value is stored.
    func edited() { notice = nil }

    func add() {
        notice = nil
        drafts.append(.new(after: drafts))
    }

    func remove(_ id: UUID) {
        notice = nil
        drafts.removeAll { $0.id == id }
    }

    func saveLines() async {
        let sent = drafts
        await save("Lines saved.") {
            let settings = try await self.client.setFactoryLines(sent.map(\.line))
            // Lines edited while the save ran stay as edited.
            guard self.drafts == sent else { return false }
            self.adoptLines(settings)
            return true
        }
    }

    func saveWarning() async {
        let sent = warning
        await save("Warning saved.") {
            let settings = try await self.client.setFactoryInFlightWarning(FactoryLineRules.warning(sent))
            guard self.warning == sent else { return false }
            self.adoptWarning(settings)
            return true
        }
    }

    /// `action` takes on only what it saved, so unsaved edits to the rest of the card stay.
    /// It answers false when what it saved was edited since.
    private func save(_ message: String, _ action: () async throws -> Bool) async {
        guard !busy else { return }
        error = nil
        notice = nil
        busy = true
        defer { busy = false }
        do {
            notice = try await action() ? message : "\(message) Your later edits aren't saved yet."
        } catch {
            self.error = error.localizedDescription
        }
    }

    /// Adds a login's id to the line's authors, or says why it can't.
    func lookUp(_ login: String, for draftId: UUID) async -> String? {
        do {
            let id = try await client.githubUserId(login: login.trimmingCharacters(in: .whitespacesAndNewlines))
            if let i = drafts.firstIndex(where: { $0.id == draftId }) {
                drafts[i].addAuthor(id)
                edited()
            }
            return nil
        } catch {
            return error.localizedDescription
        }
    }
}

/// The Container builders card: the runtime on the server's Mac, and its images.
@MainActor @Observable
final class FactoryContainersModel {
    let client: YarvisClient

    private static let buildingPollInterval = Duration.seconds(5)

    private(set) var status: ContainerStatus?
    private(set) var error: String?

    init(client: YarvisClient) {
        self.client = client
    }

    var isBuilding: Bool { status?.isBuilding ?? false }

    func load() async {
        do {
            status = try await client.containerStatus()
            error = nil
        } catch {
            if !Task.isCancelled { self.error = error.localizedDescription }
        }
    }

    /// Reads the status again while an image is building.
    func followBuild() async {
        while isBuilding, !Task.isCancelled {
            do { try await Task.sleep(for: Self.buildingPollInterval) } catch { return }
            await load()
        }
    }
}
