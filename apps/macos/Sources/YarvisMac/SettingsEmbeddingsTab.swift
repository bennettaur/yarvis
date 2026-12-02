import SwiftUI
import YarvisClient

/// Settings → Embeddings: the OpenAI-compatible endpoint memory embeddings
/// come from. The structure is saved by the sidecar; the API key and header
/// values go to the server's secret store, which the sidecar reads at start.
struct SettingsEmbeddingsTab: View {
    let settings: SettingsModel
    private var client: YarvisClient { settings.client }
    @State private var config: EmbeddingsConfig?
    @State private var health: EmbedderHealth?
    @State private var secrets: EmbeddingsSecretStatus?
    @State private var draft = EmbeddingsRules.Draft(nil)
    /// Values for headers not saved to the config yet, so a new header ships
    /// with its value on the same Save rather than restarting the sidecar
    /// with a name and nothing to send.
    @State private var pendingValues: [String: String] = [:]
    @State private var pendingName = ""
    @State private var pendingValue = ""
    @State private var error: String?
    @State private var notice: String?
    @State private var busy: String?
    @State private var confirmDisable = false

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            SettingsSectionHeader(title: "Embeddings provider", blurb: "Generate memory embeddings through an OpenAI-compatible endpoint — a LiteLLM gateway fronting Gemini, or a Qwen3 embedding server (e.g. base URL http://localhost:4000/v1, model gemini-embedding-001). The model's output is truncated to the dimension below (sent as dimensions). Without a provider, Yarvis uses Gemini directly (if keyed) or an offline fallback.")
            ErrorLine(text: error)
            if let notice { Text(notice).font(.callout).foregroundStyle(.green) }
            if let active = health?.active {
                Text(EmbeddingsRules.activeLine(active)).font(.caption).foregroundStyle(.secondary)
            }
            if let health, !health.ok {
                VStack(alignment: .leading, spacing: 8) {
                    Text(EmbeddingsRules.mismatchWarning(health.mismatchedCount)).font(.caption)
                    Button(busy == "reembed" ? "Re-embedding…" : "Re-embed all") { Task { await reembed() } }
                        .buttonStyle(.borderedProminent).tint(.orange)
                        .disabled(busy != nil)
                }
                .padding(10)
                .background(.orange.opacity(0.12), in: RoundedRectangle(cornerRadius: 8))
            }
            SettingsCard { structure }
            if config != nil { secretRows }
        }
        .task { await refresh() }
        .onDisappear {
            pendingValues = [:]
            pendingValue = ""
        }
        .confirmationDialog("Disable the embeddings provider? Yarvis will fall back to Gemini or the offline hash embedder.",
                            isPresented: $confirmDisable) {
            Button("Disable", role: .destructive) { Task { await disable() } }
        }
    }

    @ViewBuilder
    private var structure: some View {
        labeled("Base URL") {
            TextField("Base URL", text: $draft.baseUrl, prompt: Text("http://localhost:4000/v1"))
        }
        HStack(alignment: .top) {
            labeled("Model") { TextField("Model", text: $draft.model, prompt: Text("gemini-embedding-001")) }
            labeled("Dimension") {
                TextField("Dimension", text: $draft.dimensions, prompt: Text("1536"))
                    .help("Length of the vector the model returns. It must match the size your memory store was built with, and existing memories need Re-embed all after a change.")
            }
        }
        VStack(alignment: .leading, spacing: 6) {
            Text("EXTRA HEADERS").font(.caption.weight(.medium)).foregroundStyle(.secondary)
            SettingsHint("Provide a value if the endpoint needs one to connect. Values are stored in the macOS Keychain and can be updated below.")
            ForEach(draft.headerNames, id: \.self) { name in
                HStack {
                    Text(name)
                    Text(EmbeddingsRules.headerStatus(pending: pendingValues[name],
                                                      present: secrets?.headers[name] ?? false))
                        .font(.caption).foregroundStyle(.secondary)
                    Spacer()
                    Button { removeHeader(name) } label: { Image(systemName: "xmark") }
                        .buttonStyle(.borderless).accessibilityLabel("Remove \(name)")
                }
                .padding(.horizontal, 6).padding(.vertical, 3)
                .background(.quaternary, in: RoundedRectangle(cornerRadius: 5))
            }
            HStack {
                TextField("Header name", text: $pendingName, prompt: Text("X-Tenant")).onSubmit(addHeader)
                SecureField("Header value", text: $pendingValue, prompt: Text("Value (optional)")).onSubmit(addHeader)
                Button("Add", action: addHeader)
            }
            .labelsHidden()
        }
        HStack {
            Spacer()
            if config != nil {
                Button("Disable", role: .destructive) { confirmDisable = true }.disabled(busy != nil)
            }
            Button(busy == "config" ? "Saving…" : "Save") { Task { await save() } }
                .buttonStyle(.borderedProminent).disabled(busy != nil)
        }
    }

    @ViewBuilder
    private var secretRows: some View {
        SecretField(label: "API key", helper: "Sent as Authorization: Bearer. Leave unset if your endpoint needs no key.",
                    present: secrets?.apiKeyPresent ?? false, busy: busy != nil,
                    onSave: { v in await saveSecret("apiKey", v) },
                    onClear: { Task { await clearSecret("apiKey") } })
        ForEach(config?.headerNames ?? [], id: \.self) { name in
            let slot = EmbeddingsRules.headerSlot(name)
            SecretField(label: name, helper: "Custom header value.", present: secrets?.headers[name] ?? false,
                        busy: busy != nil,
                        onSave: { v in await saveSecret(slot, v) },
                        onClear: { Task { await clearSecret(slot) } })
        }
    }

    private func labeled<Content: View>(_ label: String, @ViewBuilder _ content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(label.uppercased()).font(.caption).foregroundStyle(.secondary)
            content().labelsHidden().textFieldStyle(.roundedBorder)
        }
    }

    private func addHeader() {
        let name = pendingName.trimmingCharacters(in: .whitespaces)
        guard !name.isEmpty, !draft.headerNames.contains(name) else { return }
        draft.headerNames.append(name)
        if !pendingValue.isEmpty { pendingValues[name] = pendingValue }
        pendingName = ""
        pendingValue = ""
    }

    private func removeHeader(_ name: String) {
        draft.headerNames.removeAll { $0 == name }
        pendingValues[name] = nil
    }

    private func refresh() async {
        do {
            async let result = client.embeddingsConfig()
            async let status = client.embeddingsSecretStatus()
            let (r, s) = try await (result, status)
            config = r.config
            health = r.health
            secrets = s
            draft = EmbeddingsRules.Draft(r.config)
            error = nil
        } catch {
            self.error = error.localizedDescription
        }
    }

    private func save() async {
        notice = nil
        let input: EmbeddingsConfig
        switch EmbeddingsRules.validate(draft) {
        case .success(let ok): input = ok
        case .failure(let problem):
            error = problem.message
            return
        }
        let writes = input.headerNames.compactMap { name -> (String, String)? in
            let value = pendingValues[name]?.trimmingCharacters(in: .whitespaces) ?? ""
            return value.isEmpty ? nil : (name, value)
        }
        busy = "config"
        defer { busy = nil }
        var step = "save config"
        do {
            try await client.saveEmbeddingsConfig(input)
            for (name, value) in writes {
                step = "store header value"
                try await client.setEmbeddingsSecret(slot: EmbeddingsRules.headerSlot(name), value: value)
            }
            if !writes.isEmpty {
                for (name, _) in writes { pendingValues[name] = nil }
                step = "restart sidecar"
                try await client.restartSidecarAndWait()
                settings.sidecarRestarted()
            }
            step = "refresh"
            await refresh()
        } catch {
            self.error = "\(step) failed: \(error.localizedDescription)"
        }
    }

    private func disable() async {
        busy = "config"
        defer { busy = nil }
        do {
            try await client.deleteEmbeddingsConfig()
            await refresh()
        } catch {
            self.error = error.localizedDescription
        }
    }

    private func saveSecret(_ slot: String, _ value: String) async -> Bool {
        busy = "secret"
        defer { busy = nil }
        do {
            try await client.setEmbeddingsSecret(slot: slot, value: value)
            try await client.restartSidecarAndWait()
            settings.sidecarRestarted()
            await refresh()
            return true
        } catch {
            self.error = error.localizedDescription
            return false
        }
    }

    private func clearSecret(_ slot: String) async {
        busy = "secret"
        defer { busy = nil }
        do {
            try await client.deleteEmbeddingsSecret(slot: slot)
            try await client.restartSidecarAndWait()
            settings.sidecarRestarted()
            await refresh()
        } catch {
            self.error = error.localizedDescription
        }
    }

    private func reembed() async {
        busy = "reembed"
        notice = nil
        defer { busy = nil }
        do {
            let n = try await client.reembedMemories()
            await refresh()
            error = nil
            notice = EmbeddingsRules.reembedded(n)
        } catch {
            self.error = error.localizedDescription
        }
    }
}
