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
    /// The lines as last read or saved here, which a save checks against the server's.
    private(set) var opened = FactoryLineList()
    /// A save was refused because of what the server has now, so only a reload helps.
    private(set) var outOfDate = false

    init(client: YarvisClient) {
        self.client = client
    }

    /// Why Save is off, when this app can't read every line.
    var unreadable: String? {
        opened.unreadable.isEmpty
            ? nil : FactoryLinesSaveError.unreadable(opened.unreadable.count).localizedDescription
    }

    /// Reads the lines again, dropping what was edited here.
    func reloadLines() async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        do {
            adoptLines(try await client.coreSettings())
            error = nil
            notice = nil
        } catch {
            self.error = error.localizedDescription
        }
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
        opened = settings.factoryLines ?? FactoryLineList()
        drafts = FactoryLineDraft.drafts(opened, previous: drafts)
        outOfDate = false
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
            let settings: CoreSettings
            do {
                settings = try await self.client.setFactoryLines(sent, opened: self.opened)
            } catch let refusal as FactoryLinesSaveError {
                self.outOfDate = true
                throw refusal
            }
            // Lines edited while the save ran stay as edited.
            guard self.drafts == sent else {
                self.opened = settings.factoryLines ?? FactoryLineList()
                return false
            }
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
