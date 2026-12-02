import SwiftUI
import YarvisClient

/// Settings → Credentials, as the web's `SecretBackendSection`,
/// `KeychainSection` and `IntegrationSettingsSection`.
struct SettingsCredentialsTab: View {
    @State private var model: CredentialsTabModel

    init(settings: SettingsModel) {
        _model = State(initialValue: CredentialsTabModel(settings: settings))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            Text("Credentials").font(.title2.bold())
            SecretStoreCard(model: model)
            SecretsCard(model: model)
            IntegrationSettingsCard(model: model)
        }
        .task { await model.load() }
        .onDisappear { model.stop() }
    }
}

private struct SecretStoreCard: View {
    @Bindable var model: CredentialsTabModel

    private var help: String {
        model.pinned == nil
            ? "Where the secrets below are kept. Switching copies them into the new store and leaves the old copy in place — unless the new store already holds secrets, which are never overwritten."
            : "Where the secrets below are kept. The server's config file sets this (`[secrets] backend` in server.toml), so it can't be switched here. Change it there and restart the server."
    }

    var body: some View {
        SettingsCard(title: "Secret store", help: help) {
            if model.pinned == nil {
                Picker("", selection: $model.selectedBackend) {
                    ForEach(CredentialsRules.backendChoices, id: \.value) { Text($0.label).tag($0.value) }
                }
                .pickerStyle(.radioGroup)
                .horizontalRadioGroupLayout()
                .labelsHidden()
            }
            if model.canSaveBackend && model.selectedBackend == "onepassword" {
                Text(.init("Needs the 1Password CLI (`op`) with desktop app integration turned on — that integration is what puts each access behind Touch ID. The item is created on first save as a Secure Note; the secrets live in its notes field."))
                    .font(.caption).foregroundStyle(.secondary)
                LabeledField(label: "Vault") {
                    TextField("", text: $model.vault, prompt: Text("Private")).textFieldStyle(.roundedBorder)
                }
                LabeledField(label: "Item title") {
                    TextField("", text: $model.item, prompt: Text("Yarvis Secrets")).textFieldStyle(.roundedBorder)
                }
            }
            HStack {
                if model.canSaveBackend {
                    Button(model.backendBusy ? "Switching…" : "Save") { Task { await model.saveBackend() } }
                        .buttonStyle(.borderedProminent)
                        .disabled(model.backendBusy || model.core == nil)
                }
                Text("In use: \(CredentialsRules.storeName(model.inUse))").font(.caption).foregroundStyle(.secondary)
            }
            NoticeLine(text: model.backendNotice, color: .secondary)
            ErrorLine(text: model.backendError)
        }
    }
}

private struct SecretsCard: View {
    @Bindable var model: CredentialsTabModel

    var body: some View {
        SettingsCard(title: "Secrets",
                     help: "Stored in whichever secret store is selected above. Saving reloads the sidecar so changes take effect right away.") {
            VStack(alignment: .leading, spacing: 14) {
                DatabaseRow(model: model)
                ForEach(CredentialsRules.secrets) { meta in
                    VStack(alignment: .leading, spacing: 4) {
                        if meta.key == "github_token" { GithubSignInRow(model: model) }
                        SecretRow(label: meta.label, help: meta.help, present: model.isPresent(meta.key),
                                  placeholder: meta.placeholder,
                                  value: Binding(get: { model.inputs[meta.key] ?? "" },
                                                 set: { model.inputs[meta.key] = $0 }),
                                  busy: model.secretBusy.contains(meta.key),
                                  onSave: { Task { await model.saveSecret(meta.key) } },
                                  onClear: { Task { await model.clearSecret(meta.key) } })
                    }
                }
            }
            ErrorLine(text: model.secretsError)
        }
    }
}

/// The database URL the server uses, read-only: it's set where the server
/// starts, since the server needs it before anyone can sign in.
private struct DatabaseRow: View {
    let model: CredentialsTabModel

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text("Database URL").bold()
            if let info = model.database {
                Text(info.url).font(.system(.caption, design: .monospaced)).textSelection(.enabled)
                Text("Set \(CredentialsRules.databaseSourceText(info.source)). To change it, change it there and restart the server.")
                    .font(.caption).foregroundStyle(.secondary)
            } else if model.databaseLoaded {
                Text(model.databaseError ?? "The server didn't say which database it uses.")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
    }
}

private struct GithubSignInRow: View {
    let model: CredentialsTabModel

    var body: some View {
        if model.githubConfigured {
            VStack(alignment: .leading, spacing: 6) {
                if let flow = model.githubFlow {
                    Text("Enter this code on GitHub to sign in, then approve Yarvis:")
                    Text(flow.userCode).font(.system(.title3, design: .monospaced)).kerning(3).textSelection(.enabled)
                    HStack {
                        Button("Open GitHub") { model.openGithub() }.buttonStyle(.borderedProminent)
                        Button("Cancel") { model.cancelGithubSignIn() }
                    }
                    Text("Waiting for you to approve on GitHub…").font(.caption).foregroundStyle(.secondary)
                } else {
                    Button("Sign in with GitHub") { Task { await model.startGithubSignIn() } }
                        .disabled(model.githubBusy)
                }
                if let message = model.githubMessage {
                    Text(message).font(.caption).foregroundStyle(.secondary)
                }
            }
            .padding(.bottom, 4)
        }
    }
}

private struct IntegrationSettingsCard: View {
    @Bindable var model: CredentialsTabModel

    var body: some View {
        SettingsCard(title: "Settings",
                     help: "Stored in `~/.yarvis/settings.json`, not the Keychain. Saving reloads the sidecar so changes take effect right away.") {
            VStack(alignment: .leading, spacing: 14) {
                ForEach(CredentialsRules.integrationSettings) { meta in
                    VStack(alignment: .leading, spacing: 4) {
                        Text(meta.label).bold()
                        Text(meta.help).font(.caption).foregroundStyle(.secondary)
                        HStack {
                            TextField("", text: Binding(get: { model.drafts[meta.command] ?? "" },
                                                        set: { model.drafts[meta.command] = $0 }),
                                      prompt: Text(meta.placeholder))
                                .textFieldStyle(.roundedBorder)
                            Button(model.integrationBusy == meta.command ? "Saving…" : "Save") {
                                Task { await model.saveIntegration(meta) }
                            }
                            .buttonStyle(.borderedProminent)
                            .disabled(model.integrationBusy != nil || model.core == nil)
                        }
                    }
                }
            }
            ErrorLine(text: model.integrationError)
        }
    }
}
