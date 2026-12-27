import AppKit
import Observation
import SwiftUI
import YarvisClient

/// Settings → Devices → Security keys, as the web's `SecurityKeysSection`.
@MainActor @Observable
final class SecurityKeysModel {
    private let settings: SettingsModel
    private var client: YarvisClient { settings.client }

    /// Nil until read.
    private(set) var keys: [SecurityKey]?
    private(set) var loadError: String?
    private(set) var actionError: String?
    private(set) var busy = false
    private(set) var revokingId: String?
    private(set) var copied = false
    var confirmingRevoke: SecurityKey?

    init(settings: SettingsModel) {
        self.settings = settings
    }

    var active: [SecurityKey] { SecurityKeyRules.active(keys ?? []) }
    var registrationPage: URL? { SecurityKeyRules.registrationPage(server: client.baseURL) }

    func load() async {
        do {
            keys = try await client.securityKeys()
            loadError = nil
        } catch {
            loadError = error.localizedDescription
        }
    }

    func revoke(_ key: SecurityKey) async {
        guard begin() else { return }
        revokingId = key.id
        defer {
            busy = false
            revokingId = nil
        }
        do {
            try await settings.app.withFreshCode { [client] in try await client.revokeSecurityKey(id: key.id) }
        } catch {
            actionError = error.localizedDescription
        }
        await load()
    }

    func copyPublicKeys() async {
        guard begin() else { return }
        defer { busy = false }
        do {
            copied = copyToPasteboard(try await client.exportSecurityKeys().fileText)
        } catch {
            actionError = error.localizedDescription
        }
    }

    private func begin() -> Bool {
        guard !busy else { return false }
        busy = true
        actionError = nil
        copied = false
        return true
    }
}

struct SecurityKeysSection: View {
    @State private var model: SecurityKeysModel

    init(settings: SettingsModel) {
        _model = State(initialValue: SecurityKeysModel(settings: settings))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Security keys").font(.headline)
            Text(SecurityKeyRules.help).font(.caption).foregroundStyle(.secondary)
            ErrorLine(text: model.actionError ?? model.loadError)
            ForEach(model.active) { key in
                HStack {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(key.name).bold()
                        Text(SecurityKeyRules.detail(key) { $0.formatted(date: .numeric, time: .omitted) })
                            .font(.caption).foregroundStyle(.secondary)
                    }
                    Spacer()
                    Button(model.revokingId == key.id ? "Revoking…" : "Revoke", role: .destructive) {
                        model.confirmingRevoke = key
                    }
                    .disabled(model.busy)
                }
                Divider()
            }
            if model.keys != nil && model.active.isEmpty {
                Text("No security keys.").font(.caption).foregroundStyle(.secondary)
            }
            if let page = model.registrationPage {
                Button("Add key in browser") { openWebLink(page) }
                Text("A key works only for the web address it was added on, so keys are added in your browser: "
                    + "there, go to Settings → Devices → Security keys.")
                    .font(.caption).foregroundStyle(.secondary)
            } else {
                Text(SecurityKeyRules.ipAddressRefusal).font(.caption).foregroundStyle(.secondary)
            }
            if !model.active.isEmpty {
                HStack {
                    Button(model.copied ? "Copied" : "Copy public keys") { Task { await model.copyPublicKeys() } }
                        .disabled(model.busy)
                    Text("For a repo whose CI checks the signatures itself. They hold nothing secret.")
                        .font(.caption).foregroundStyle(.secondary)
                }
            }
        }
        .task { await model.load() }
        // A key added in the browser shows on the way back.
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            Task { await model.load() }
        }
        .confirmationDialog(
            model.confirmingRevoke.map(SecurityKeyRules.revokeQuestion) ?? "",
            isPresented: Binding(get: { model.confirmingRevoke != nil },
                                 set: { if !$0 { model.confirmingRevoke = nil } }),
            presenting: model.confirmingRevoke
        ) { key in
            Button("Revoke", role: .destructive) { Task { await model.revoke(key) } }
        }
    }
}
