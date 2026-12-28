import Foundation
import Observation
import YarvisClient

/// The Factory lines card: the lines as edited, and the factory-wide warning.
@MainActor @Observable
final class FactoryLinesModel {
    let client: YarvisClient

    private(set) var loaded = false
    var form = FactoryLinesForm()
    var warning = ""
    private var savedWarning = ""
    private(set) var busy = false
    private(set) var error: String?
    private(set) var notice: String?

    init(client: YarvisClient) {
        self.client = client
    }

    /// Reads the lines again, dropping what was edited here.
    func reloadLines() async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        do {
            form.adopt(try await client.coreSettings())
            error = nil
            notice = nil
        } catch {
            self.error = error.localizedDescription
        }
    }

    func load() async {
        do {
            let settings = try await client.coreSettings()
            form.adopt(settings)
            // An import reads everything again, and a warning still being typed stays.
            if warning == savedWarning { adoptWarning(settings) }
            loaded = true
            error = nil
        } catch {
            self.error = error.localizedDescription
        }
    }

    private func adoptWarning(_ settings: CoreSettings) {
        savedWarning = settings.factoryInFlightWarning.map(String.init) ?? ""
        warning = savedWarning
    }

    // A stale "Lines saved." next to an edited field would claim the new value is stored.
    func edited() { notice = nil }

    func add() {
        notice = nil
        form.drafts.append(.new(after: form.drafts))
    }

    func remove(_ id: UUID) {
        notice = nil
        form.drafts.removeAll { $0.id == id }
    }

    func saveLines() async {
        let sent = form.drafts
        await save("Lines saved.") {
            do {
                return self.form.saved(try await self.client.setFactoryLines(sent, opened: self.form.opened), sent: sent)
            } catch {
                self.form.failed(error)
                throw error
            }
        }
    }

    func saveWarning() async {
        let sent = warning
        await save("Warning saved.") {
            let settings = try await self.client.setFactoryInFlightWarning(FactoryLineRules.warning(sent))
            let typedSince = self.warning != sent ? self.warning : nil
            self.adoptWarning(settings)
            if let typedSince { self.warning = typedSince }
            return typedSince == nil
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
            if let i = form.drafts.firstIndex(where: { $0.id == draftId }) {
                form.drafts[i].addAuthor(id)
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
