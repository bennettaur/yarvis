import Foundation
import Observation
import YarvisClient

/// The Credentials tab: the secret store, the built-in secrets, GitHub
/// sign-in and the plain integration settings. Lives only while the tab is
/// on screen, so typed secrets go with it.
@MainActor @Observable
final class CredentialsTabModel {
    private let settings: SettingsModel
    private var client: YarvisClient { settings.client }

    private(set) var core: CoreSettings?

    // Secret store
    var selectedBackend = "keychain"
    var vault = ""
    var item = ""
    private(set) var backendBusy = false
    private(set) var backendNotice: String?
    private(set) var backendError: String?

    // Secrets
    private(set) var secrets: [SecretStatus] = []
    var inputs: [String: String] = [:]
    /// Secrets with a save or clear running, so a second press can't restart the sidecar twice.
    private(set) var secretBusy: Set<String> = []
    private(set) var secretsError: String?
    private(set) var database: DatabaseInfo?
    private(set) var databaseLoaded = false
    private(set) var databaseError: String?

    // GitHub sign-in
    private(set) var githubConfigured = false
    private(set) var githubFlow: GithubDeviceFlowStart?
    private(set) var githubMessage: String?
    private(set) var githubBusy = false
    private var githubPoll: Task<Void, Never>?
    /// Set when the tab goes away, so a sign-in still starting cancels itself.
    private var stopped = false

    // Integration settings, keyed by core command
    var drafts: [String: String] = [:]
    private(set) var integrationBusy: String?
    private(set) var integrationError: String?

    init(settings: SettingsModel) {
        self.settings = settings
    }

    func load() async {
        stopped = false
        async let coreTask: Void = loadCore()
        async let secretsTask: Void = refreshSecrets()
        async let dbTask: Void = loadDatabase()
        async let githubTask: Void = loadGithubConfigured()
        _ = await (coreTask, secretsTask, dbTask, githubTask)
    }

    /// Leaving the tab mid-sign-in stops the sidecar polling GitHub for nothing.
    func stop() {
        stopped = true
        cancelGithubSignIn()
        inputs = [:]
    }

    private func loadCore() async {
        do {
            let next = try await client.coreSettings()
            adoptBackend(next)
            adoptIntegrations(next)
        } catch {
            backendError = error.localizedDescription
            integrationError = error.localizedDescription
        }
    }

    // The two adopt halves are separate so saving one section doesn't
    // discard what was typed in the other, as on the web where they're two components.
    private func adoptBackend(_ next: CoreSettings) {
        core = next
        selectedBackend = CredentialsRules.selectedBackend(next)
        vault = next.onePasswordVault ?? ""
        item = next.onePasswordItem ?? ""
    }

    private func adoptIntegrations(_ next: CoreSettings) {
        core = next
        drafts = Dictionary(uniqueKeysWithValues: CredentialsRules.integrationSettings.map {
            ($0.command, next[keyPath: $0.key] ?? "")
        })
    }

    private func loadDatabase() async {
        do {
            database = try await client.databaseInfo()
        } catch {
            databaseError = error.localizedDescription
        }
        databaseLoaded = true
    }

    private func loadGithubConfigured() async {
        githubConfigured = (try? await client.githubSignInConfigured()) ?? false
    }

    func refreshSecrets() async {
        do {
            secrets = try await client.secretStatus()
            secretsError = nil
        } catch {
            secretsError = error.localizedDescription
        }
    }

    func isPresent(_ key: String) -> Bool { secrets.first { $0.key == key }?.present ?? false }

    /// Restarts the sidecar so a changed secret reaches it, then lets the
    /// other pages reload what the old sidecar answered.
    private func restartSidecar() async throws {
        try await client.restartSidecarAndWait()
        settings.sidecarRestarted()
    }

    // MARK: Secret store

    var pinned: String? { core?.configuredSecretBackend }
    var canSaveBackend: Bool { core.map(CredentialsRules.canSaveBackend) ?? true }
    var inUse: String { core.map(CredentialsRules.activeBackend) ?? "keychain" }

    func saveBackend() async {
        backendBusy = true
        backendError = nil
        backendNotice = nil
        defer { backendBusy = false }
        let backend = selectedBackend
        let vault = self.vault.trimmingCharacters(in: .whitespacesAndNewlines)
        let item = self.item.trimmingCharacters(in: .whitespacesAndNewlines)
        do {
            let result = try await settings.app.withFreshCode { [client] in
                try await client.setSecretBackend(backend, vault: vault.isEmpty ? nil : vault, item: item.isEmpty ? nil : item)
            }
            adoptBackend(result.settings)
            backendNotice = CredentialsRules.copyNotice(result.copied, backend: backend)
            // Re-saving the same store moved nothing; restarting would drop a running turn for no reason.
            if CredentialsRules.switchNeedsRestart(result.copied) {
                try await restartSidecar()
                await refreshSecrets()
            }
        } catch {
            backendError = error.localizedDescription
        }
    }

    // MARK: Secrets

    /// The field is cleared only once the write landed: a locked 1Password or
    /// a dismissed Touch ID prompt refuses it, and a cleared field would look saved.
    func saveSecret(_ key: String) async {
        let value = (inputs[key] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        guard !value.isEmpty, secretBusy.insert(key).inserted else { return }
        defer { secretBusy.remove(key) }
        secretsError = nil
        do {
            try await client.setSecret(key, value: value)
            inputs[key] = ""
            try await restartSidecar()
            await refreshSecrets()
        } catch {
            secretsError = error.localizedDescription
        }
    }

    func clearSecret(_ key: String) async {
        guard secretBusy.insert(key).inserted else { return }
        defer { secretBusy.remove(key) }
        secretsError = nil
        do {
            try await client.deleteSecret(key)
            try await restartSidecar()
            await refreshSecrets()
        } catch {
            secretsError = error.localizedDescription
        }
    }

    // MARK: GitHub sign-in

    func startGithubSignIn() async {
        githubMessage = nil
        githubBusy = true
        defer { githubBusy = false }
        do {
            let flow = try await client.startGithubSignIn()
            if stopped {
                Task { [client] in try? await client.cancelGithubSignIn(id: flow.id) }
                return
            }
            githubFlow = flow
            openExternal(flow.verificationUri)
            pollGithub(flow.id)
        } catch {
            githubMessage = error.localizedDescription
        }
    }

    func cancelGithubSignIn() {
        githubPoll?.cancel()
        githubPoll = nil
        guard let id = githubFlow?.id else { return }
        githubFlow = nil
        Task { [client] in try? await client.cancelGithubSignIn(id: id) }
    }

    /// One status request at a time, so a slow sidecar can't run the
    /// outcome, and its restart, twice. GitHub's own 5s poll is the sidecar's.
    private func pollGithub(_ id: String) {
        githubPoll?.cancel()
        githubPoll = Task {
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(2))
                if Task.isCancelled { return }
                let status: GithubDeviceFlowStatus
                do {
                    status = try await client.githubSignInStatus(id: id)
                } catch {
                    finishGithub(error.localizedDescription)
                    return
                }
                guard let outcome = CredentialsRules.githubOutcome(status) else { continue }
                guard status.state == "authorized" else {
                    finishGithub(outcome)
                    return
                }
                let who = CredentialsRules.githubWho(status)
                githubFlow = nil
                githubMessage = "Signed in\(who). Restarting the sidecar with the new token…"
                // The sidecar already stored the token; it only takes effect on a restart.
                do {
                    try await restartSidecar()
                    await refreshSecrets()
                    githubMessage = outcome
                } catch {
                    githubMessage = "Signed in\(who), but restarting the sidecar failed: \(error.localizedDescription)"
                }
                githubPoll = nil
                return
            }
        }
    }

    private func finishGithub(_ message: String) {
        githubFlow = nil
        githubPoll = nil
        githubMessage = message
    }

    func openGithub() {
        openExternal(githubFlow?.verificationUri)
    }

    // MARK: Integration settings

    func saveIntegration(_ meta: IntegrationSettingMeta) async {
        integrationBusy = meta.command
        integrationError = nil
        defer { integrationBusy = nil }
        let value = (drafts[meta.command] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        do {
            adoptIntegrations(try await client.setIntegrationSetting(meta.command, value.isEmpty ? nil : value))
            // These ride into the sidecar's environment at spawn.
            try await restartSidecar()
        } catch {
            integrationError = error.localizedDescription
        }
    }
}
