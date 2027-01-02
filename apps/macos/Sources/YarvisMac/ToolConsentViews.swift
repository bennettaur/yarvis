import Observation
import SwiftUI
import YarvisClient

/// A name or description from outside the app, such as one an MCP server chose
/// or a workspace's title. Shown as plain text in its own direction, with
/// hidden characters written out, so it can't rearrange or pass for the app's
/// words around it.
struct ServerText: View {
    let text: String

    var body: some View { Self.isolated(text) }

    static func isolated(_ text: String) -> Text {
        // First-strong isolate, closed after the text.
        Text(verbatim: "\u{2068}\(showInvisible(text))\u{2069}")
    }
}

/// The arguments a tool declares: part of what the user is about to allow.
struct ToolArguments: View {
    let tool: RegistryTool

    var body: some View {
        DisclosureGroup("Arguments it takes") {
            ScrollView {
                ServerText(text: tool.inputSchema?.prettyPrinted ?? "{}").font(.caption.monospaced())
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            .frame(maxHeight: 160)
        }
        .font(.caption)
        .foregroundStyle(.secondary)
    }
}

/// An MCP tool's risk, whether it is the app's suggestion or the user's word, and setting it.
struct RiskControl: View {
    let tool: RegistryTool
    let disabled: Bool
    let onSet: (ToolRisk) -> Void

    var body: some View {
        if let risk = tool.effectiveRisk {
            HStack(spacing: 8) {
                Picker("", selection: Binding(get: { risk }, set: { onSet($0) })) {
                    ForEach(ToolRisk.allCases, id: \.self) { Text("Risk: \($0.label)").tag($0) }
                }
                .labelsHidden()
                .fixedSize()
                .tint(risk == .high ? .red : nil)
                .help(risk.hint)
                .accessibilityLabel("Risk of \(showInvisible(tool.name))")
                Text(tool.confirmedRisk == nil ? "suggested" : "confirmed")
                    .foregroundStyle(tool.confirmedRisk == nil ? .orange : .green)
                if let riskier = tool.riskierSuggestion {
                    Text("suggested: \(riskier.label)").foregroundStyle(.orange).help(riskier.hint)
                }
                if tool.confirmedRisk == nil {
                    Button("Confirm") { onSet(risk) }
                        .accessibilityLabel("Confirm the risk of \(showInvisible(tool.name))")
                }
            }
            .font(.caption)
            .controlSize(.small)
            .disabled(disabled)
        }
    }
}

/// Whether the user trusts an MCP server, where it runs, and changing that.
struct ServerTrust: View {
    let server: McpServer
    let disabled: Bool
    let onSet: (Bool) -> Void

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Toggle(isOn: Binding(get: { server.trusted }, set: { onSet($0) })) {
                Text(server.trusted ? "Trusted server" : "Untrusted server")
                    .foregroundStyle(server.trusted ? .green : .orange)
            }
            .toggleStyle(.checkbox)
            .help("Tools you confirmed as read run without asking on a server you trust. Changing its address or command takes the trust away.")
            .accessibilityLabel("Trust \(server.name)")
            .disabled(disabled)
            Text(verbatim: showInvisible(ToolsRules.serverTarget(server))).font(.caption.monospaced())
                .foregroundStyle(.secondary)
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
        }
        .font(.caption)
    }
}

/// The rating and server trust of the MCP tool an approval prompt is about,
/// and changing them from there. Changing one never answers the call.
@MainActor @Observable
final class PromptToolModel {
    /// Bumped to have every prompt on screen read its tool again, since several
    /// can be about one tool or server.
    @MainActor @Observable
    final class Reloads {
        static let shared = Reloads()
        private(set) var count = 0
        func bump() { count += 1 }
    }

    /// What decides which tool to show, and when to read it again.
    struct Key: Hashable {
        var toolId: String?
        var hash: String?
        var reloads: Int
    }

    private(set) var state = PromptToolState(promptHash: nil)
    private(set) var busy = false
    private var toolId: String?

    static func key(_ toolId: String?, _ hash: String?) -> Key {
        Key(toolId: toolId, hash: hash, reloads: Reloads.shared.count)
    }

    /// The state for the prompt on screen, never the last prompt's while this one's loads.
    func state(for toolId: String?, _ hash: String?) -> PromptToolState {
        self.toolId == toolId && state.promptHash == hash ? state : PromptToolState(promptHash: hash)
    }

    func load(_ key: Key, client: YarvisClient) async {
        if toolId != key.toolId || state.promptHash != key.hash {
            toolId = key.toolId
            state = PromptToolState(promptHash: key.hash)
        }
        guard let id = key.toolId else { return }
        do {
            let tool = try await client.agentTool(id: id)
            guard !Task.isCancelled else { return }
            state.listed = tool.map(PromptToolState.Listed.found) ?? .gone
        } catch {
            guard !Task.isCancelled else { return }
            state.error = "Couldn't read this tool's risk: \(error.localizedDescription)"
        }
    }

    /// `shown` is what the prompt had on screen, which a reload may have replaced since.
    func setRisk(_ risk: ToolRisk, shown: PromptToolState, client: YarvisClient) {
        guard let rating = shown.rating(risk), let name = shown.found?.tool.name else { return }
        save { try await client.setToolsRisk([rating]).updated.isEmpty ? toolChangedMessage(name) : nil }
    }

    func setTrusted(_ server: McpServer, _ trusted: Bool, client: YarvisClient) {
        save {
            try await client.setServerTrust(server, trusted)
            return nil
        }
    }

    /// Runs one change, then has every prompt show what the server now has.
    private func save(_ change: @escaping @Sendable () async throws -> String?) {
        guard !busy else { return }
        busy = true
        state.error = nil
        let prompt = (toolId, state.promptHash)
        Task {
            var failure: String?
            do { failure = try await change() } catch { failure = error.localizedDescription }
            Reloads.shared.bump()
            busy = false
            if prompt == (toolId, state.promptHash) { state.error = failure }
        }
    }
}

/// The risk and server trust of the tool an approval prompt is about, set right
/// there. They decide about later calls, never the one that is waiting.
struct PromptToolTags: View {
    let model: PromptToolModel
    let state: PromptToolState
    let client: YarvisClient
    /// False while a click may have been aimed at something else; the controls wait for it.
    let armed: Bool

    var body: some View {
        if state.listed != .loading || state.error != nil {
            VStack(alignment: .leading, spacing: 4) {
                if let found = state.found {
                    RiskControl(tool: found.tool, disabled: model.busy || !armed || !state.isCurrent) {
                        model.setRisk($0, shown: state, client: client)
                    }
                    if let server = found.server {
                        ServerTrust(server: server, disabled: model.busy || !armed) {
                            model.setTrusted(server, $0, client: client)
                        }
                    }
                    if !found.tool.description.isEmpty {
                        FittedScrollView(maxHeight: 80) {
                            VStack(alignment: .leading, spacing: 1) {
                                Text("Its server says:").foregroundStyle(.tertiary)
                                ServerText(text: found.tool.description).foregroundStyle(.secondary)
                                    .textSelection(.enabled)
                            }
                            .frame(maxWidth: .infinity, alignment: .leading)
                        }
                    }
                }
                if let effect = state.effectLine { Text(effect).foregroundStyle(.secondary) }
                if let warning = state.warning { Text(warning).foregroundStyle(.orange) }
                if let error = state.error { Text(verbatim: error).foregroundStyle(.red) }
            }
            .font(.caption)
            .fixedSize(horizontal: false, vertical: true)
        }
    }
}
