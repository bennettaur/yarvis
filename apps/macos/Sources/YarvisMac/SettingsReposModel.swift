import Foundation
import Observation
import YarvisClient

/// The Repositories tab: the repo registry, the workspace agent with its
/// harnesses, slash commands and channel switch, the terminal cap, and disk
/// space with its build folder cleanup.
/// Each part saves on its own and keeps its own messages, so saving one
/// never discards another's edits.
@MainActor @Observable
final class ReposTabModel {
    private let settings: SettingsModel
    private var client: YarvisClient { settings.client }

    // MARK: Repos

    private(set) var repos: [Repo] = []
    var draft: ReposRules.Draft?
    private(set) var reposError: String?
    var deleting: Repo?
    /// One save at a time: a second would compare against a signed-approval
    /// setting the first is still changing. The card is disabled meanwhile.
    private(set) var savingRepo = false
    private(set) var envWarnings: [EnvTemplateWarning] = []

    // MARK: Core settings

    private(set) var core: CoreSettings?

    // Agent
    var agentName = ""
    var agentCommand = ""
    private(set) var agentBusy = false
    private(set) var agentError: String?
    private(set) var agentNotice: String?

    // Harnesses
    var harnesses: [ReposRules.HarnessDraft] = []
    var defaultHarness = ReposRules.builtinHarnessId
    private(set) var harnessSecrets: [HarnessSecretStatus] = []
    /// Typed secret values, keyed `<harness id>:<variable>`.
    var harnessSecretInputs: [String: String] = [:]
    private(set) var harnessSecretBusy: String?
    private(set) var harnessSecretErrors: [String: String] = [:]
    private(set) var harnessBusy = false
    private(set) var harnessError: String?
    private(set) var harnessNotice: String?

    // Slash commands
    var slashCommands = ""
    private(set) var slashBusy = false
    private(set) var slashError: String?
    private(set) var slashNotice: String?

    // Channel messaging
    private(set) var channelBusy = false
    private(set) var channelError: String?

    // Terminals
    var ptyCap = ""
    private(set) var ptyBusy = false
    private(set) var ptyError: String?
    private(set) var ptyNotice: String?

    // Disk space
    enum DiskBusy { case thresholds, cargo, scan, clean }
    private(set) var diskStatus: DiskStatus?
    var diskDrafts = DiskRules.Drafts()
    private(set) var buildScan: BuildFolderScan?
    private(set) var diskBusy: DiskBusy?
    private(set) var diskError: String?
    private(set) var diskNotice: String?
    /// The cleanup waiting for the user's confirmation.
    var pendingClean: DiskRules.CleanPlan?

    init(settings: SettingsModel) {
        self.settings = settings
    }

    func load() async {
        async let a: Void = refreshRepos()
        async let b: Void = loadCore()
        async let c: Void = refreshHarnessSecrets()
        async let d: Void = refreshDiskStatus()
        _ = await (a, b, c, d)
    }

    func stop() {
        harnessSecretInputs = [:]
    }

    // MARK: Repos

    /// Checks the draft's template once typing pauses; the view restarts it on
    /// each edit. A failed check shows nothing, since saving doesn't depend on it.
    func checkEnvTemplate() async {
        envWarnings = []
        guard let template = draft?.envTemplate, !template.isEmpty else { return }
        guard (try? await Task.sleep(for: .milliseconds(400))) != nil else { return }
        let found = (try? await client.checkEnvTemplate(template)) ?? []
        if !Task.isCancelled { envWarnings = found }
    }

    func refreshRepos() async {
        do {
            repos = try await client.repos()
            reposError = nil
        } catch {
            reposError = error.localizedDescription
        }
    }

    func beginNew() { draft = ReposRules.Draft() }
    func beginEdit(_ r: Repo) { draft = ReposRules.Draft(r) }
    func cancelEdit() { draft = nil }

    func saveDraft() async {
        guard !savingRepo, let d = draft else { return }
        savingRepo = true
        defer { savingRepo = false }
        switch ReposRules.input(d) {
        case .failure(let refusal):
            reposError = refusal.message
        case .success(let input):
            do {
                if let id = d.id {
                    let signing = ReposRules.signingChange(d, saved: repos.first { $0.id == id },
                                                           cloneUrl: input.cloneUrl)
                    try await client.updateRepo(
                        id: id, input, signing: signing,
                        code: { [app = settings.app] in await app.askForCode(refusal: $0) },
                        stored: { self.draft?.signingStored($0) })
                } else {
                    try await client.createRepo(input)
                }
                await refreshRepos()
                draft = nil
            } catch {
                // Part of the save may have gone through, and the next one
                // compares its clone URL against this list.
                await refreshRepos()
                reposError = error.localizedDescription
            }
        }
    }

    func delete(_ r: Repo) async {
        do {
            try await client.deleteRepo(id: r.id)
            await refreshRepos()
        } catch {
            reposError = error.localizedDescription
        }
    }

    // MARK: Core settings

    private func loadCore() async {
        do {
            let next = try await client.coreSettings()
            core = next
            adoptAgent(next)
            adoptHarnesses(next)
            slashCommands = ReposRules.formatCommands(next.allowedSlashCommands)
            ptyCap = next.maxPtySessions.map(String.init) ?? ""
            diskDrafts.adoptThresholds(next)
            diskDrafts.adoptSharedCargo(next)
        } catch {
            agentError = error.localizedDescription
            ptyError = error.localizedDescription
            diskError = error.localizedDescription
        }
    }

    private func adoptAgent(_ next: CoreSettings) {
        core = next
        agentName = next.agentName ?? ""
        agentCommand = next.agentCommand ?? ""
    }

    /// `rowIds` carries saved rows' identities over a save, so a secret value
    /// typed in a row but not yet set stays with it.
    private func adoptHarnesses(_ next: CoreSettings, rowIds: [String: UUID] = [:]) {
        core = next
        harnesses = (next.agentHarnesses ?? []).map { ReposRules.HarnessDraft($0, rowId: rowIds[$0.id] ?? UUID()) }
        defaultHarness = next.defaultAgentHarness ?? ReposRules.builtinHarnessId
    }

    // A stale "Saved." next to an edited field would claim the new value is stored.
    func agentEdited() {
        agentNotice = nil
        agentError = nil
    }

    func saveAgent() async {
        agentError = nil
        agentNotice = nil
        agentBusy = true
        defer { agentBusy = false }
        let name = agentName.trimmingCharacters(in: .whitespacesAndNewlines)
        let command = agentCommand.trimmingCharacters(in: .whitespacesAndNewlines)
        do {
            adoptAgent(try await client.setAgent(name: name.isEmpty ? nil : name, command: command.isEmpty ? nil : command))
            agentNotice = "Saved. Applies to the next agent session started."
        } catch {
            agentError = error.localizedDescription
        }
    }

    // MARK: Harnesses

    var storedHarnesses: [HarnessConfig] { core?.agentHarnesses ?? [] }
    var builtinName: String { core?.agentName ?? core?.defaultAgentName ?? "Claude" }

    func harnessEdited() {
        harnessNotice = nil
        harnessError = nil
    }

    /// Edits a row's id, keeping the default on it, or Save would send an id that no longer exists.
    func setHarnessId(_ rowId: UUID, _ id: String) {
        guard let i = harnesses.firstIndex(where: { $0.rowId == rowId }) else { return }
        if harnesses[i].id == defaultHarness { defaultHarness = id }
        harnesses[i].id = id
        harnessEdited()
    }

    func addHarness(kind: String) {
        harnesses.append(ReposRules.newHarness(kind: kind, drafts: harnesses, stored: storedHarnesses))
        harnessNotice = nil
    }

    func removeHarness(_ rowId: UUID) {
        if harnesses.first(where: { $0.rowId == rowId })?.id == defaultHarness {
            defaultHarness = ReposRules.builtinHarnessId
        }
        harnesses.removeAll { $0.rowId == rowId }
        harnessNotice = nil
    }

    func saveHarnesses() async {
        harnessError = nil
        harnessNotice = nil
        harnessBusy = true
        defer { harnessBusy = false }
        let rowIds = Dictionary(harnesses.map { ($0.config.id, $0.rowId) }, uniquingKeysWith: { a, _ in a })
        do {
            let next = try await client.setAgentHarnesses(harnesses.map(\.config), defaultHarness: defaultHarness)
            adoptHarnesses(next, rowIds: rowIds)
            await refreshHarnessSecrets()
            harnessNotice = "Saved. Applies to the next agent session started."
        } catch {
            harnessError = error.localizedDescription
            // What is stored may still have changed, such as by another
            // window's save, so read it back rather than assume.
            if let next = try? await client.coreSettings() {
                core = next
                let saved = Set((next.agentHarnesses ?? []).map(\.id))
                for i in harnesses.indices where harnesses[i].savedId == nil && saved.contains(harnesses[i].config.id) {
                    harnesses[i].savedId = harnesses[i].config.id
                }
            }
        }
    }

    func refreshHarnessSecrets() async {
        do {
            harnessSecrets = try await client.agentHarnessSecretStatus()
        } catch {
            harnessError = "Could not read the harness secrets: \(error.localizedDescription)"
        }
    }

    /// Secret names as last saved; only these can be given a value.
    func savedSecretEnv(_ draft: ReposRules.HarnessDraft) -> [String] {
        guard let id = draft.savedId else { return [] }
        return storedHarnesses.first { $0.id == id }?.secretEnv ?? []
    }

    func harnessSecretPresent(_ harnessId: String, _ key: String) -> Bool {
        harnessSecrets.contains { $0.harnessId == harnessId && $0.key == key && $0.present }
    }

    static func secretKey(_ harnessId: String, _ name: String) -> String { "\(harnessId):\(name)" }

    /// Writes one secret variable, or clears it with nil.
    func writeHarnessSecret(_ harnessId: String, _ name: String, clear: Bool) async {
        let key = Self.secretKey(harnessId, name)
        harnessSecretBusy = key
        harnessSecretErrors[key] = nil
        defer { harnessSecretBusy = nil }
        do {
            try await client.setAgentHarnessSecret(harnessId: harnessId, key: name,
                                                   value: clear ? nil : harnessSecretInputs[key] ?? "")
            harnessSecretInputs[key] = ""
            await refreshHarnessSecrets()
        } catch {
            harnessSecretErrors[key] = error.localizedDescription
        }
    }

    func harnessSecretError(_ harnessId: String, _ name: String) -> String? {
        harnessSecretErrors[Self.secretKey(harnessId, name)]
    }

    // MARK: Slash commands

    func slashEdited() {
        slashNotice = nil
        slashError = nil
    }

    func saveSlashCommands() async {
        slashError = nil
        slashNotice = nil
        slashBusy = true
        defer { slashBusy = false }
        do {
            let next = try await client.setAllowedSlashCommands(ReposRules.parseCommands(slashCommands))
            core = next
            slashCommands = ReposRules.formatCommands(next.allowedSlashCommands)
            slashNotice = "Saved. Applies to the next slash command sent."
        } catch {
            slashError = error.localizedDescription
        }
    }

    // MARK: Channel messaging

    var channelMessaging: Bool { core?.channelMessaging == true }

    func toggleChannelMessaging() async {
        channelError = nil
        channelBusy = true
        defer { channelBusy = false }
        do {
            core = try await client.setChannelMessaging(!channelMessaging)
        } catch {
            channelError = error.localizedDescription
        }
    }

    // MARK: Terminals

    func ptyEdited() {
        ptyNotice = nil
        ptyError = nil
    }

    func savePtyCap() async {
        ptyError = nil
        ptyNotice = nil
        let value: Int?
        switch ReposRules.ptyCap(ptyCap, maxConfigurable: core?.maxConfigurablePtySessions) {
        case .failure(let refusal):
            ptyError = refusal.message
            return
        case .success(let v):
            value = v
        }
        ptyBusy = true
        defer { ptyBusy = false }
        do {
            let next = try await client.setMaxPtySessions(value)
            core = next
            ptyCap = next.maxPtySessions.map(String.init) ?? ""
            ptyNotice = "Saved. Applies to the next terminal you open."
        } catch {
            ptyError = error.localizedDescription
        }
    }

    // MARK: Disk space

    func diskEdited() {
        diskNotice = nil
        diskError = nil
    }

    private func refreshDiskStatus() async {
        do {
            diskStatus = try await client.diskStatus()
        } catch {
            diskError = error.localizedDescription
        }
    }

    private func runDisk(_ kind: DiskBusy, _ action: () async throws -> String?) async {
        diskError = nil
        diskNotice = nil
        diskBusy = kind
        defer { diskBusy = nil }
        do {
            diskNotice = try await action()
        } catch {
            diskError = error.localizedDescription
        }
    }

    func saveDiskThresholds() async {
        await runDisk(.thresholds) {
            let next = try await client.saveDiskThresholds(diskDrafts)
            core = next
            diskDrafts.adoptThresholds(next)
            await refreshDiskStatus()
            return "Saved. Applies to the next check and the next agent session."
        }
    }

    func saveSharedCargo() async {
        await runDisk(.cargo) {
            let next = try await client.setSharedCargoTargetDir(DiskRules.cargoFolder(diskDrafts.sharedCargo))
            core = next
            diskDrafts.adoptSharedCargo(next)
            return "Saved. Applies to terminals and agent sessions started from now on."
        }
    }

    func scanBuildFolders() async {
        await runDisk(.scan) {
            let result = try await client.scanBuildFolders()
            buildScan = result
            return result.folders.isEmpty ? "No build folders found in any workspace." : nil
        }
    }

    func clean(_ plan: DiskRules.CleanPlan) async {
        await runDisk(.clean) {
            do {
                let (outcome, scan) = try await client.cleanAndRescan(plan) { await refreshDiskStatus() }
                buildScan = scan
                return DiskRules.cleanNotice(outcome)
            } catch {
                // The server may have deleted folders, or still be deleting
                // them after a timeout, so the old list can't be trusted. The
                // web keeps it.
                buildScan = nil
                await refreshDiskStatus()
                throw error
            }
        }
    }
}
