import Foundation
import Observation
import YarvisClient

/// The LLM Providers tab: the model catalogue and custom providers.
@MainActor @Observable
final class ProvidersTabModel {
    private let settings: SettingsModel
    private var client: YarvisClient { settings.client }

    // MARK: Model catalogue

    private(set) var catalog: ModelCatalog?
    private(set) var providers: [ProviderInfo] = []
    private(set) var catalogError: String?
    private(set) var catalogBusy = false
    /// The Add model row per provider.
    var newModelIds: [String: String] = [:]
    var newModelCapabilities: [String: [String]] = [:]

    // MARK: Custom providers

    struct ProviderDraft: Equatable {
        var id: String?
        var name = ""
        var baseUrl = ""
        var apiKind = "openai"
        var models: [CustomProviderModel] = []
        var headerNames: [String] = []
    }

    private(set) var customProviders: [CustomProvider] = []
    private(set) var providerSecrets: [String: CustomProviderSecretStatus] = [:]
    /// The provider being edited: a draft with no id is a new one.
    var draft: ProviderDraft?
    /// Typed secret values, keyed `<provider>:apiKey` or `<provider>:header:<name>`.
    var secretInputs: [String: String] = [:]
    /// Secrets with a save or clear running, so a second press can't save twice.
    private(set) var secretBusy: Set<String> = []
    private(set) var customError: String?
    /// Each tested model's results, keyed by `testKey`, until it is tested
    /// again or its provider is edited.
    private(set) var modelTests: [String: [ModelCheckResult]] = [:]
    private(set) var modelTestsRunning: Set<String> = []
    /// Each provider's connection test, by id, until it is tested again or edited.
    private(set) var connectionTests: [String: ConnectionTestResult] = [:]
    private(set) var connectionTestsRunning: Set<String> = []
    var deleting: CustomProvider?

    init(settings: SettingsModel) {
        self.settings = settings
    }

    func load() async {
        async let a: Void = refreshCatalog()
        async let b: Void = refreshCustomProviders()
        _ = await (a, b)
    }

    func stop() {
        secretInputs = [:]
    }

    // MARK: Model catalogue

    func refreshCatalog() async {
        do {
            // Any capability lists every provider; their models are read from the catalogue instead.
            async let loaded = client.modelCatalog()
            async let provs = client.providers(capability: "chat")
            (catalog, providers) = try await (loaded, provs)
            catalogError = nil
        } catch {
            catalogError = error.localizedDescription
        }
    }

    var providerIds: [String] {
        catalog.map { ProvidersRules.providerIds(providers: providers, catalog: $0) } ?? []
    }

    func label(_ providerId: String) -> String {
        providers.first { $0.id == providerId }?.label ?? providerId
    }

    func rows(_ providerId: String) -> [ProviderModel] {
        catalog?.models.filter { $0.providerId == providerId } ?? []
    }

    func defaults(_ providerId: String) -> [ModelInfo] {
        catalog?.defaults[providerId] ?? []
    }

    func newCapabilities(_ providerId: String) -> [String] {
        newModelCapabilities[providerId] ?? ["chat"]
    }

    func toggleNewCapability(_ providerId: String, _ capability: String) {
        let current = newCapabilities(providerId)
        newModelCapabilities[providerId] = current.contains(capability)
            ? current.filter { $0 != capability } : current + [capability]
    }

    func canAdd(_ providerId: String) -> Bool {
        !(newModelIds[providerId] ?? "").trimmingCharacters(in: .whitespaces).isEmpty
            && !newCapabilities(providerId).isEmpty
    }

    private func runCatalog(_ action: () async throws -> Void) async {
        catalogBusy = true
        defer { catalogBusy = false }
        do {
            try await action()
            await refreshCatalog()
        } catch {
            catalogError = error.localizedDescription
        }
    }

    func addModel(_ providerId: String) async {
        guard canAdd(providerId) else { return }
        let modelId = (newModelIds[providerId] ?? "").trimmingCharacters(in: .whitespaces)
        let capabilities = newCapabilities(providerId)
        let defaults = defaults(providerId)
        let rowCount = rows(providerId).count
        await runCatalog {
            if rowCount == 0 {
                for input in ProvidersRules.materializedDefaults(providerId: providerId, defaults: defaults) {
                    try await client.saveProviderModel(input)
                }
            }
            try await client.saveProviderModel(ProviderModelInput(
                providerId: providerId, modelId: modelId, capabilities: capabilities,
                sortOrder: rowCount + defaults.count))
            newModelIds[providerId] = ""
            newModelCapabilities[providerId] = nil
        }
    }

    func toggle(_ row: ProviderModel, _ capability: String) async {
        guard let capabilities = ProvidersRules.toggled(row.capabilities, capability) else { return }
        await runCatalog {
            try await client.saveProviderModel(ProviderModelInput(
                providerId: row.providerId, modelId: row.modelId, capabilities: capabilities, enabled: row.enabled,
                sortOrder: row.sortOrder, compactAtTokens: .some(row.compactAtTokens)))
        }
    }

    /// Empty clears the value, which hands the model back to the global setting.
    func setThreshold(_ row: ProviderModel, _ raw: String) async {
        guard let value = ProvidersRules.threshold(raw, saved: row.compactAtTokens) else { return }
        await runCatalog {
            try await client.saveProviderModel(ProviderModelInput(
                providerId: row.providerId, modelId: row.modelId, capabilities: row.capabilities, enabled: row.enabled,
                sortOrder: row.sortOrder, compactAtTokens: value))
        }
    }

    func remove(_ row: ProviderModel) async {
        await runCatalog { try await client.deleteProviderModel(providerId: row.providerId, modelId: row.modelId) }
    }

    func reset(_ providerId: String) async {
        await runCatalog { try await client.resetProviderModels(providerId: providerId) }
    }

    // MARK: Custom providers

    func refreshCustomProviders() async {
        do {
            async let rows = client.customProviders()
            async let statuses = client.customProviderSecretStatus()
            let (r, s) = try await (rows, statuses)
            customProviders = r
            providerSecrets = Dictionary(s.map { ($0.providerId, $0) }, uniquingKeysWith: { a, _ in a })
            customError = nil
        } catch {
            customError = error.localizedDescription
        }
    }

    func beginNew() { draft = ProviderDraft() }

    func beginEdit(_ p: CustomProvider) {
        draft = ProviderDraft(id: p.id, name: p.name, baseUrl: p.baseUrl, apiKind: p.apiKind, models: p.models,
                              headerNames: p.headerNames)
    }

    func cancelEdit() { draft = nil }

    func saveDraft() async {
        guard let d = draft else { return }
        switch ProvidersRules.customProviderInput(name: d.name, baseUrl: d.baseUrl, apiKind: d.apiKind,
                                                  models: d.models, headerNames: d.headerNames) {
        case .failure(let refusal):
            customError = refusal.message
        case .success(let input):
            do {
                if let id = d.id {
                    try await client.updateCustomProvider(id: id, input)
                } else {
                    try await client.createCustomProvider(input)
                }
                await load()
                if let id = d.id {
                    let edited = Self.testKey(id, "")
                    modelTests = modelTests.filter { !$0.key.hasPrefix(edited) }
                    connectionTests[id] = nil
                }
                draft = nil
            } catch {
                customError = error.localizedDescription
            }
        }
    }

    func delete(_ p: CustomProvider) async {
        do {
            try await client.deleteCustomProvider(id: p.id)
            try await client.deleteAllCustomProviderSecrets(providerId: p.id)
            settings.secretsChanged()
            await load()
        } catch {
            customError = error.localizedDescription
        }
    }

    static func testKey(_ providerId: String, _ model: String) -> String { "\(providerId):\(model)" }

    func testModel(_ providerId: String, _ model: String) async {
        let key = Self.testKey(providerId, model)
        guard modelTestsRunning.insert(key).inserted else { return }
        defer { modelTestsRunning.remove(key) }
        modelTests[key] = nil
        customError = nil
        func saved() -> CustomProvider? { customProviders.first { $0.id == providerId } }
        let tested = saved()
        do {
            let checks = try await client.testCustomProviderModel(id: providerId, model: model)
            // An edit saved while the checks ran makes them about the old settings.
            if saved() == tested { modelTests[key] = checks }
        } catch {
            customError = error.localizedDescription
        }
    }

    func testConnection(_ providerId: String) async {
        guard connectionTestsRunning.insert(providerId).inserted else { return }
        defer { connectionTestsRunning.remove(providerId) }
        connectionTests[providerId] = nil
        customError = nil
        func saved() -> CustomProvider? { customProviders.first { $0.id == providerId } }
        let tested = saved()
        do {
            let result = try await client.testCustomProvider(id: providerId)
            // An edit saved while the test ran makes it about the old settings.
            if saved() == tested { connectionTests[providerId] = result }
        } catch {
            customError = error.localizedDescription
        }
    }

    static func inputKey(_ providerId: String, _ slot: String) -> String { "\(providerId):\(slot)" }

    func secretPresent(_ providerId: String, slot: String) -> Bool {
        guard let status = providerSecrets[providerId] else { return false }
        if slot == "apiKey" { return status.apiKeyPresent }
        return status.headers?[String(slot.dropFirst("header:".count))] ?? false
    }

    func saveSecret(_ providerId: String, slot: String) async {
        let key = Self.inputKey(providerId, slot)
        let value = (secretInputs[key] ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
        guard !value.isEmpty, secretBusy.insert(key).inserted else { return }
        defer { secretBusy.remove(key) }
        do {
            try await client.setCustomProviderSecret(providerId: providerId, slot: slot, value: value)
            secretInputs[key] = ""
            settings.secretsChanged()
            await refreshCustomProviders()
        } catch {
            customError = error.localizedDescription
        }
    }

    func clearSecret(_ providerId: String, slot: String) async {
        let key = Self.inputKey(providerId, slot)
        guard secretBusy.insert(key).inserted else { return }
        defer { secretBusy.remove(key) }
        do {
            try await client.deleteCustomProviderSecret(providerId: providerId, slot: slot)
            settings.secretsChanged()
            await refreshCustomProviders()
        } catch {
            customError = error.localizedDescription
        }
    }
}
