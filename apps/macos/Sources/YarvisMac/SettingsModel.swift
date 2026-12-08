import Foundation
import Observation
import YarvisClient

/// In the web's order. Connection, approvals and account are this app's own;
/// the web shows approvals and the account on its Devices tab.
enum SettingsTab: String, CaseIterable, Identifiable {
    // The web's tabs in its order, after the native-only Connection, with
    // approvals and the account before Devices.
    case connection, credentials, providers, tools, repos
    case prs, voice, embeddings, telegram, wip, assistant
    case approvals, account, devices
    case appearance, diagnostics

    var id: String { rawValue }

    var title: String {
        switch self {
        case .connection: return "Connection"
        case .credentials: return "Credentials"
        case .providers: return "LLM Providers"
        case .tools: return "Tools & MCP"
        case .repos: return "Repositories"
        case .prs: return "PR review"
        case .voice: return "Voice"
        case .embeddings: return "Embeddings"
        case .telegram: return "Telegram"
        case .wip: return "Work in progress"
        case .assistant: return "Assistant"
        case .appearance: return "Appearance"
        case .diagnostics: return "Diagnostics"
        case .approvals: return "Approvals"
        case .account: return "Account"
        case .devices: return "Devices"
        }
    }

    var symbol: String {
        switch self {
        case .connection: return "network"
        case .credentials: return "key"
        case .providers: return "cpu"
        case .tools: return "wrench.and.screwdriver"
        case .repos: return "externaldrive.connected.to.line.below"
        case .prs: return "arrow.triangle.pull"
        case .voice: return "waveform"
        case .embeddings: return "point.3.connected.trianglepath.dotted"
        case .telegram: return "paperplane"
        case .wip: return "tray.full"
        case .assistant: return "sparkles"
        case .appearance: return "paintpalette"
        case .diagnostics: return "stethoscope"
        case .approvals: return "checkmark.seal"
        case .account: return "person.crop.circle"
        case .devices: return "laptopcomputer.and.iphone"
        }
    }
}

/// The Settings page: the tab shown, devices, the account and the vault.
/// The Credentials, Providers, Tools and Repositories tabs keep their own models.
@MainActor @Observable
final class SettingsModel {
    unowned let app: AppModel
    let client: YarvisClient

    var tab: SettingsTab = .connection {
        didSet { if tab != oldValue { clearSecrets() } }
    }

    // MARK: Vault

    /// `absent`, `uninitialized`, `locked` or `unlocked`; nil until read.
    private(set) var vaultState: String?
    var vaultPassphrase = ""
    var recoveryKey = ""
    var useRecoveryKey = false
    private(set) var vaultBusy = false
    private(set) var vaultError: String?

    /// True while the server's vault is locked (or has never been set up),
    /// which keeps the server's features, chat and workspaces among them, from loading.
    var vaultNeedsUnlock: Bool { SettingsRules.vaultBlocksApp(vaultState) }

    // MARK: Devices

    private(set) var me: Device?
    private(set) var devices: [DeviceRecord] = []
    private(set) var devicesLoaded = false
    private(set) var devicesError: String?
    var revoking: DeviceRecord?
    private(set) var busyDevice: String?

    var tokenName = ""
    var tokenScopes: Set<Scope> = [.read, .chat]
    private(set) var tokenBusy = false
    private(set) var tokenError: String?
    /// The token just made. It's shown once, then dropped.
    private(set) var mintedToken: String?

    // MARK: Account

    private(set) var backupCodesLeft: Int?
    var signOutOthers = false
    var currentPassphrase = ""
    var newPassphrase = ""
    private(set) var accountBusy = false
    private(set) var accountError: String?
    private(set) var accountNotice: String?
    private(set) var enrollment: TotpEnrollment?
    var enrollmentCode = ""
    /// New backup codes, shown once.
    private(set) var newBackupCodes: [String]?

    private var vaultTask: Task<Void, Never>?

    init(app: AppModel, client: YarvisClient) {
        self.app = app
        self.client = client
        refreshVault()
        reloadDevices()
    }

    func stop() {
        vaultTask?.cancel()
        clearSecrets()
        newBackupCodes = nil
    }

    /// Drops everything secret the page holds, so it doesn't outlive the
    /// screen that showed it. New backup codes stay until Done: the old ones
    /// stopped working when these were made, so losing them to a tab switch
    /// could lock the user out.
    func clearSecrets() {
        mintedToken = nil
        enrollment = nil
        enrollmentCode = ""
        currentPassphrase = ""
        newPassphrase = ""
        vaultPassphrase = ""
        recoveryKey = ""
    }

    var isAdmin: Bool { (me ?? app.device)?.has(.admin) ?? false }
    var thisDevice: Device? { me ?? app.device }
    var serverURL: String { client.baseURL.absoluteString }
    var approvals: [Approval] { app.attention?.approvals ?? [] }

    func answer(_ approval: Approval, approve: Bool, allowForSecs: Int? = nil) {
        app.attention?.answer(approval, approve: approve, allowForSecs: allowForSecs)
    }

    func signOut() {
        Task { await app.signOut() }
    }

    func openInBrowser() {
        app.openInBrowser()
    }

    /// After a tab changed a secret, so a new key or provider shows on pages
    /// that read answers given under the old one.
    func secretsChanged() {
        app.chat?.resync()
        app.workspaces?.resync()
        app.attention?.reload()
    }

    // MARK: Events

    func handle(_ event: ServerEvent) {
        switch event.kind {
        case "vault.locked", "vault.unlocked":
            refreshVault()
        case "device.created", "device.revoked":
            reloadDevices()
        case "account.changed", "account.reset", "account.backup_code_used":
            reloadAccount()
        default:
            break
        }
    }

    func resync() {
        refreshVault()
        reloadDevices()
    }

    /// Shows a tab by the web's key. A key this page doesn't have shows Connection.
    func open(tab key: String) {
        let wanted = SettingsTab(rawValue: key) ?? .connection
        tab = wanted == .account && !isAdmin ? .connection : wanted
    }

    // MARK: Vault

    /// Reads the vault state from the unauthenticated status route, which
    /// answers even while the vault is locked.
    func refreshVault() {
        vaultTask?.cancel()
        let base = client.baseURL
        vaultTask = Task {
            guard let status = try? await YarvisClient.status(baseURL: base), !Task.isCancelled else { return }
            applyVault(status.vault)
        }
    }

    private func applyVault(_ state: String?) {
        let wasBlocked = vaultNeedsUnlock
        vaultState = state
        if SettingsRules.pagesNeedReload(wasBlocked: wasBlocked, vault: state) {
            app.chat?.resync()
            app.workspaces?.resync()
            app.attention?.reload()
            reloadDevices()
        }
    }

    func unlockVault() async {
        guard !vaultBusy else { return }
        vaultBusy = true
        vaultError = nil
        defer { vaultBusy = false }
        defer {
            vaultPassphrase = ""
            recoveryKey = ""
        }
        do {
            if useRecoveryKey {
                try await client.unlockVault(recoveryKey: recoveryKey.trimmingCharacters(in: .whitespacesAndNewlines))
            } else {
                try await client.unlockVault(passphrase: vaultPassphrase)
            }
            applyVault("unlocked")
        } catch let error as YarvisError where SettingsRules.isAlreadyUnlocked(error) {
            applyVault("unlocked")
        } catch {
            vaultError = error.localizedDescription
        }
    }

    // MARK: Devices

    func reloadDevices() {
        Task { await loadDevices() }
    }

    private func loadDevices() async {
        do {
            me = try await client.me()
            if isAdmin {
                devices = try await client.devices()
                backupCodesLeft = try await client.backupCodesLeft()
            } else {
                devices = []
                backupCodesLeft = nil
            }
            devicesError = nil
        } catch YarvisError.unauthorized {
            return
        } catch {
            devicesError = error.localizedDescription
        }
        devicesLoaded = true
    }

    private func reloadAccount() {
        guard isAdmin else { return }
        Task { backupCodesLeft = try? await client.backupCodesLeft() }
    }

    /// Account changes need admin, so the tab is hidden without it.
    var tabs: [SettingsTab] { SettingsTab.allCases.filter { $0 != .account || isAdmin } }

    var activeDevices: [DeviceRecord] { SettingsRules.active(devices) }

    func revoke(_ device: DeviceRecord) async {
        busyDevice = device.deviceId
        devicesError = nil
        defer { busyDevice = nil }
        do {
            _ = try await app.withFreshCode { [client] in try await client.revokeDevice(id: device.deviceId) }
        } catch {
            devicesError = error.localizedDescription
            return
        }
        if SettingsRules.revokeEndsSession(device, thisDeviceId: thisDevice?.deviceId) {
            await app.signOut()
        } else {
            await loadDevices()
        }
    }

    func mintToken() async {
        if let problem = SettingsRules.tokenProblem(name: tokenName, scopes: tokenScopes) {
            tokenError = problem
            return
        }
        tokenBusy = true
        tokenError = nil
        defer { tokenBusy = false }
        let name = tokenName.trimmingCharacters(in: .whitespacesAndNewlines)
        let scopes = mintableScopes.filter(tokenScopes.contains)
        do {
            let minted = try await app.withFreshCode { [client] in try await client.mintToken(name: name, scopes: scopes) }
            mintedToken = minted.token
            tokenName = ""
            await loadDevices()
        } catch {
            tokenError = error.localizedDescription
        }
    }

    func dismissToken() {
        mintedToken = nil
    }

    // MARK: Account

    var canChangePassphrase: Bool {
        SettingsRules.canChangePassphrase(current: currentPassphrase, new: newPassphrase)
    }

    /// Runs one account change behind the fresh-code prompt and shows its outcome.
    private func account<T: Sendable>(_ action: @escaping @Sendable (YarvisClient) async throws -> T,
                                      done: (T) -> String?) async {
        accountBusy = true
        accountError = nil
        accountNotice = nil
        defer { accountBusy = false }
        do {
            let result = try await app.withFreshCode { [client] in try await action(client) }
            accountNotice = done(result)
            reloadAccount()
            reloadDevices()
        } catch {
            accountError = error.localizedDescription
        }
    }

    func changePassphrase() async {
        guard canChangePassphrase else { return }
        let (current, new, others) = (currentPassphrase, newPassphrase, signOutOthers)
        await account({ try await $0.changePassphrase(current: current, new: new, signOutOtherDevices: others) }) {
            return SettingsRules.passphraseChanged(otherDevicesSignedOut: $0.count)
        }
        // A refused attempt shouldn't leave the passphrases on screen either.
        currentPassphrase = ""
        newPassphrase = ""
    }

    func startEnrollment() async {
        await account({ try await $0.startTotpEnrollment() }) {
            enrollment = $0
            enrollmentCode = ""
            return nil
        }
    }

    func cancelEnrollment() {
        enrollment = nil
        enrollmentCode = ""
    }

    func finishEnrollment() async {
        guard let enrollment else { return }
        let (code, others) = (enrollmentCode.trimmingCharacters(in: .whitespaces), signOutOthers)
        await account({ try await $0.finishTotpEnrollment(id: enrollment.enrollmentId, code: code,
                                                          signOutOtherDevices: others) }) { _ in
            cancelEnrollment()
            return "The new authenticator is in use."
        }
    }

    func makeBackupCodes() async {
        await account({ try await $0.regenerateBackupCodes() }) {
            newBackupCodes = $0
            return nil
        }
    }

    func dismissBackupCodes() {
        newBackupCodes = nil
    }

    func signOutOtherDevices() async {
        await account({ try await $0.signOutOtherDevices() }) { SettingsRules.devicesSignedOut($0.count) }
    }
}
