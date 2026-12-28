import AppKit
import Foundation
import Observation
import YarvisClient

/// The In progress list, one copy shared by the attention bar and the Tasks
/// page, as the web's `useWip`.
@MainActor @Observable
final class WipModel {
    private let client: YarvisClient

    private(set) var overview = WipOverview()
    private(set) var error: String?
    private(set) var loading = false
    private var loadedAt: ContinuousClock.Instant?
    /// Bumped per load, so an older answer that lands last is dropped.
    private var generation = 0

    /// The list searches GitHub, so it isn't reloaded too often.
    private static let refreshInterval: Duration = .seconds(300)
    /// A list younger than this is shown again without a reload, so moving
    /// between pages doesn't spend the user's GitHub quota.
    private static let freshFor: Duration = .seconds(60)
    /// Checked more often than it reloads, so an app that comes back to the
    /// front after a long time catches up soon.
    private static let checkInterval: Duration = .seconds(60)

    init(client: YarvisClient) {
        self.client = client
    }

    /// Loads the list and keeps it fresh for as long as a view shows it.
    func follow() async {
        reload(ifOlderThan: Self.freshFor)
        while !Task.isCancelled {
            do { try await Task.sleep(for: Self.checkInterval) } catch { return }
            if NSApp.isActive { reload(ifOlderThan: Self.refreshInterval) }
        }
    }

    private func reload(ifOlderThan age: Duration) {
        if let loadedAt, ContinuousClock.now - loadedAt < age { return }
        reload()
    }

    /// A failed reload keeps the list already shown. `refresh` is the user
    /// asking, which skips the answers the server holds for a few minutes.
    func reload(refresh: Bool = false) {
        generation += 1
        let generation = generation
        loadedAt = .now
        loading = true
        Task {
            let result: Result<WipOverview, Error>
            do { result = .success(try await client.wipOverview(refresh: refresh)) } catch { result = .failure(error) }
            guard generation == self.generation else { return }
            loading = false
            switch result {
            case .success(let read):
                overview = read
                error = nil
            case .failure(let failure):
                error = failure.localizedDescription
                // Nothing to show yet, so the next view to ask tries again.
                if overview.isEmpty { loadedAt = nil }
            }
        }
    }
}
