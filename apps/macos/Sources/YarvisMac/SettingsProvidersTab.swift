import SwiftUI
import YarvisClient

/// Settings → LLM Providers, as the web's `ModelCatalogSection` and `CustomProviderSection`.
struct SettingsProvidersTab: View {
    @State private var model: ProvidersTabModel

    init(settings: SettingsModel) {
        _model = State(initialValue: ProvidersTabModel(settings: settings))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            Text("LLM Providers").font(.title2.bold())
            ModelCatalogCard(model: model)
            CustomProvidersCard(model: model)
        }
        .task { await model.load() }
        .onDisappear { model.stop() }
    }
}

// MARK: Models

private struct ModelCatalogCard: View {
    @Bindable var model: ProvidersTabModel

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Models").font(.headline)
            if let catalog = model.catalog {
                Text(.init("What each provider offers, and what each model can do. A provider uses the built-in list until you change it here. Tags decide where a model shows up — only **chat** models can answer a turn, and only **tts** models can speak one."))
                    .font(.caption).foregroundStyle(.secondary)
                ForEach(model.providerIds, id: \.self) { providerId in
                    ProviderCatalog(model: model, providerId: providerId, capabilities: catalog.capabilities)
                }
                ErrorLine(text: model.catalogError)
            } else {
                Text(model.catalogError ?? "Loading…").foregroundStyle(.secondary)
            }
        }
    }
}

/// A catalogue entry as shown: a saved row, or one of the built-in defaults.
private struct ShownModel: Identifiable {
    let id: String
    let capabilities: [String]
    let compactAtTokens: Double?
    let row: ProviderModel?
}

private struct ProviderCatalog: View {
    @Bindable var model: ProvidersTabModel
    let providerId: String
    let capabilities: [String]

    private var rows: [ProviderModel] { model.rows(providerId) }
    private var defaults: [ModelInfo] { model.defaults(providerId) }
    private var customised: Bool { !rows.isEmpty }
    private var shown: [ShownModel] {
        customised
            ? rows.map { ShownModel(id: $0.modelId, capabilities: $0.capabilities, compactAtTokens: $0.compactAtTokens, row: $0) }
            : defaults.map { ShownModel(id: $0.id, capabilities: $0.capabilities, compactAtTokens: $0.compactAtTokens, row: nil) }
    }

    var body: some View {
        SettingsCard(title: model.label(providerId), accessory: {
            HStack {
                Chip(text: customised ? "CUSTOMISED" : "BUILT-IN LIST")
                if customised {
                    Button("Reset to built-in list") { Task { await model.reset(providerId) } }
                        .controlSize(.small)
                        .disabled(model.catalogBusy)
                }
            }
        }) {
            if shown.isEmpty {
                Text("No models yet. Add one below.").font(.caption).foregroundStyle(.tertiary)
            }
            ForEach(shown) { m in
                ModelRow(model: model, shown: m, capabilities: capabilities)
            }
            addRow
            if !customised && !defaults.isEmpty {
                Text("Adding a model copies this built-in list into your settings, so it stays editable.")
                    .font(.caption).foregroundStyle(.tertiary)
            }
        }
    }

    private var addRow: some View {
        HStack {
            TextField("", text: Binding(get: { model.newModelIds[providerId] ?? "" },
                                        set: { model.newModelIds[providerId] = $0 }),
                      prompt: Text("model id"))
                .textFieldStyle(.roundedBorder)
                .font(.system(.body, design: .monospaced))
                .frame(maxWidth: 220)
                .accessibilityLabel("Model id")
            ForEach(capabilities, id: \.self) { capability in
                Toggle(capability, isOn: Binding(get: { model.newCapabilities(providerId).contains(capability) },
                                                 set: { _ in model.toggleNewCapability(providerId, capability) }))
                    .toggleStyle(.checkbox)
                    .help(ProvidersRules.capabilityHints[capability] ?? "")
            }
            Button("Add model") { Task { await model.addModel(providerId) } }
                .disabled(model.catalogBusy || !model.canAdd(providerId))
        }
        .font(.caption)
    }
}

private struct ModelRow: View {
    let model: ProvidersTabModel
    let shown: ShownModel
    let capabilities: [String]
    @State private var threshold = ""
    @FocusState private var thresholdFocused: Bool

    var body: some View {
        HStack(spacing: 8) {
            Text(shown.id).font(.system(.caption, design: .monospaced))
            Spacer()
            if shown.capabilities.contains("chat") {
                if let row = shown.row {
                    TextField("", text: $threshold, prompt: Text("global"))
                        .textFieldStyle(.roundedBorder)
                        .frame(width: 90)
                        .help("Estimated tokens past which a chat on this model is summarized. Empty uses the global setting.")
                        .accessibilityLabel("Summarize \(shown.id) chats past (tokens)")
                        .focused($thresholdFocused)
                        // Return only ends editing, so the blur below is the one save.
                        .onSubmit { thresholdFocused = false }
                        .onChange(of: thresholdFocused) { _, focused in
                            guard !focused else { return }
                            // A value the server would refuse goes back to the saved one.
                            if ProvidersRules.threshold(threshold, saved: row.compactAtTokens) == nil {
                                threshold = ProvidersRules.thresholdText(row.compactAtTokens)
                            }
                            Task { await model.setThreshold(row, threshold) }
                        }
                        .disabled(model.catalogBusy)
                } else if let tokens = shown.compactAtTokens {
                    Chip(text: "SUMMARIZE \(Int((tokens / 1000).rounded()))K")
                }
            }
            ForEach(capabilities, id: \.self) { capability in
                let on = shown.capabilities.contains(capability)
                // Untagging is only offered on a saved row: toggling a default
                // would have to write the whole list out first, which Add model does.
                if let row = shown.row {
                    Toggle(capability.uppercased(), isOn: Binding(get: { on }, set: { _ in Task { await model.toggle(row, capability) } }))
                        .toggleStyle(.checkbox)
                        .font(.caption2)
                        .foregroundStyle(on ? .primary : .tertiary)
                        .help(ProvidersRules.capabilityHints[capability] ?? "")
                        .disabled(model.catalogBusy)
                } else if on {
                    Chip(text: capability.uppercased(), help: ProvidersRules.capabilityHints[capability])
                }
            }
            if let row = shown.row {
                Button("Remove") { Task { await model.remove(row) } }
                    .controlSize(.small)
                    .disabled(model.catalogBusy)
            }
        }
        .padding(.vertical, 2)
        .onAppear { threshold = ProvidersRules.thresholdText(shown.compactAtTokens) }
        // A refresh replaces what was typed rather than leaving it stale.
        .onChange(of: shown.compactAtTokens) { _, saved in threshold = ProvidersRules.thresholdText(saved) }
    }
}

// MARK: Custom providers

private struct CustomProvidersCard: View {
    @Bindable var model: ProvidersTabModel

    var body: some View {
        SettingsCard(title: "Custom providers",
                     help: "Point Yarvis at an OpenAI- or Anthropic-shaped proxy (e.g. a litellm endpoint). Structure is stored in the database; the API key and header values are stored in the macOS Keychain.",
                     accessory: {
                         if model.draft == nil { Button("Add provider") { model.beginNew() }.controlSize(.small) }
                     }) {
            ErrorLine(text: model.customError)
            if model.draft != nil { ProviderEditor(model: model) }
            if model.customProviders.isEmpty && model.draft == nil {
                Text("No custom providers configured.").font(.caption).foregroundStyle(.secondary)
            }
            ForEach(model.customProviders) { p in
                if model.draft?.id != p.id { ProviderCard(model: model, provider: p) }
            }
        }
        .confirmationDialog("Delete this provider? Stored credentials will be cleared.",
                            isPresented: Binding(get: { model.deleting != nil }, set: { if !$0 { model.deleting = nil } }),
                            presenting: model.deleting) { p in
            Button("Delete", role: .destructive) { Task { await model.delete(p) } }
        }
    }
}

private struct ProviderEditor: View {
    @Bindable var model: ProvidersTabModel

    private func field(_ key: WritableKeyPath<ProvidersTabModel.ProviderDraft, String>) -> Binding<String> {
        Binding(get: { model.draft?[keyPath: key] ?? "" }, set: { model.draft?[keyPath: key] = $0 })
    }

    private func list(_ key: WritableKeyPath<ProvidersTabModel.ProviderDraft, [String]>) -> Binding<[String]> {
        Binding(get: { model.draft?[keyPath: key] ?? [] }, set: { model.draft?[keyPath: key] = $0 })
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .top) {
                LabeledField(label: "Name") {
                    TextField("", text: field(\.name), prompt: Text("litellm proxy")).textFieldStyle(.roundedBorder)
                }
                LabeledField(label: "API protocol") {
                    Picker("", selection: field(\.apiKind)) {
                        ForEach(ProvidersRules.apiKinds, id: \.value) { Text($0.label).tag($0.value) }
                    }
                    .labelsHidden()
                }
            }
            LabeledField(label: "Base URL") {
                TextField("", text: field(\.baseUrl), prompt: Text("https://litellm.example.com/v1")).textFieldStyle(.roundedBorder)
            }
            ProviderModelsEditor(models: Binding(get: { model.draft?.models ?? [] }, set: { model.draft?.models = $0 }),
                                 capabilities: model.catalog?.capabilities ?? ProvidersRules.modelCapabilities)
            ChipListEditor(title: "Extra header names", placeholder: "X-Tenant", helper: "Values are entered after saving.",
                           items: list(\.headerNames))
            HStack {
                Spacer()
                Button("Cancel") { model.cancelEdit() }
                Button("Save") { Task { await model.saveDraft() } }.buttonStyle(.borderedProminent)
            }
        }
        .padding(12)
        .overlay(RoundedRectangle(cornerRadius: 8).stroke(.quaternary))
    }
}

/// The models a proxy serves, each with its capability tags, as the web's `ModelListEditor`.
private struct ProviderModelsEditor: View {
    @Binding var models: [CustomProviderModel]
    let capabilities: [String]
    @State private var pending = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text("MODELS").font(.caption.weight(.medium)).foregroundStyle(.secondary)
            Text(.init("Tags decide where a model shows up. Tag **reasoning** on models that take an effort level."))
                .font(.caption).foregroundStyle(.secondary)
            ForEach(models) { entry in
                HStack(spacing: 8) {
                    Text(entry.id).font(.system(.caption, design: .monospaced))
                    Spacer()
                    ForEach(capabilities, id: \.self) { capability in
                        Toggle(capability.uppercased(), isOn: Binding(
                            get: { entry.capabilities.contains(capability) },
                            set: { _ in toggle(entry.id, capability) }))
                            .toggleStyle(.checkbox)
                            .font(.caption2)
                            .help(ProvidersRules.capabilityHints[capability] ?? "")
                    }
                    Button { models.removeAll { $0.id == entry.id } } label: { Image(systemName: "xmark") }
                        .buttonStyle(.borderless)
                        .accessibilityLabel("Remove \(entry.id)")
                }
            }
            HStack {
                TextField("", text: $pending, prompt: Text("gpt-4o"))
                    .textFieldStyle(.roundedBorder)
                    .font(.system(.body, design: .monospaced))
                    .accessibilityLabel("Model id")
                    .onSubmit(add)
                Button("Add", action: add)
            }
        }
    }

    private func add() {
        let next = ProvidersRules.adding(pending, to: models)
        guard next != models else { return }
        models = next
        pending = ""
    }

    private func toggle(_ id: String, _ capability: String) {
        guard let i = models.firstIndex(where: { $0.id == id }),
              let next = ProvidersRules.toggled(models[i].capabilities, capability) else { return }
        models[i].capabilities = next
    }
}

private struct ProviderCard: View {
    @Bindable var model: ProvidersTabModel
    let provider: CustomProvider

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                VStack(alignment: .leading) {
                    Text(provider.name).bold()
                    Text("\(provider.apiKind) · \(provider.baseUrl)").font(.caption).foregroundStyle(.secondary)
                }
                Spacer()
                Button("Edit") { model.beginEdit(provider) }.controlSize(.small)
                Button("Delete", role: .destructive) { model.deleting = provider }.controlSize(.small)
            }
            connectionTest
            ForEach(provider.models) { modelRow($0) }
            secretRow(label: "API key", help: ProvidersRules.apiKeyHelp(apiKind: provider.apiKind), slot: "apiKey")
            ForEach(provider.headerNames, id: \.self) { name in
                secretRow(label: name, help: "Custom header value.", slot: "header:\(name)")
            }
        }
        .padding(12)
        .overlay(RoundedRectangle(cornerRadius: 8).stroke(.quaternary))
    }

    @ViewBuilder private var connectionTest: some View {
        let running = model.connectionTestsRunning.contains(provider.id)
        HStack(spacing: 8) {
            Button(running ? "Testing…" : "Test connection") { Task { await model.testConnection(provider.id) } }
                .controlSize(.small)
                .disabled(running)
            if let result = model.connectionTests[provider.id], result.ok {
                Text(result.line).foregroundStyle(.green)
            }
        }
        .font(.caption)
        if let result = model.connectionTests[provider.id] {
            VStack(alignment: .leading, spacing: 2) {
                if !result.ok { Text(verbatim: result.line).foregroundStyle(.red) }
                if let detail = result.detail {
                    DisclosureGroup("Details") {
                        Text(verbatim: detail).font(.caption.monospaced()).frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
                if let missing = result.missingLine(provider.models) {
                    Text(verbatim: missing).foregroundStyle(.orange).fixedSize(horizontal: false, vertical: true)
                }
            }
            .font(.caption)
            .textSelection(.enabled)
        }
    }

    @ViewBuilder private func modelRow(_ entry: CustomProviderModel) -> some View {
        let key = ProvidersTabModel.testKey(provider.id, entry.id)
        let running = model.modelTestsRunning.contains(key)
        HStack(spacing: 8) {
            Text(entry.id).font(.system(.caption, design: .monospaced))
            ForEach(entry.capabilities, id: \.self) { capability in
                Text(capability.uppercased()).font(.caption2).foregroundStyle(.secondary)
                    .help(ProvidersRules.capabilityHints[capability] ?? "")
            }
            Spacer()
            if ProvidersRules.canTest(entry, apiKind: provider.apiKind) {
                Button(running ? "Testing…" : "Test") { Task { await model.testModel(provider.id, entry.id) } }
                    .controlSize(.small)
                    .disabled(running)
            }
        }
        ForEach(model.modelTests[key] ?? []) { result in
            VStack(alignment: .leading, spacing: 2) {
                Text(ProvidersRules.checkLine(result)).foregroundStyle(result.ok ? .green : .red)
                if let detail = result.detail {
                    DisclosureGroup("Details") {
                        Text(detail).font(.caption.monospaced()).frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
            }
            .font(.caption)
            .textSelection(.enabled)
        }
    }

    private func secretRow(label: String, help: String, slot: String) -> some View {
        let key = ProvidersTabModel.inputKey(provider.id, slot)
        return SecretRow(label: label, help: help, present: model.secretPresent(provider.id, slot: slot),
                         value: Binding(get: { model.secretInputs[key] ?? "" }, set: { model.secretInputs[key] = $0 }),
                         busy: model.secretBusy.contains(key),
                         onSave: { Task { await model.saveSecret(provider.id, slot: slot) } },
                         onClear: { Task { await model.clearSecret(provider.id, slot: slot) } })
    }
}
