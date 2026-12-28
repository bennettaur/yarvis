import SwiftUI
import YarvisClient

/// Settings → Work in progress: which sources feed the "In progress" list,
/// and the GitHub issue labels behind its labeled-issues source.
struct SettingsWipTab: View {
    let client: YarvisClient
    @Environment(AppModel.self) private var app
    @State private var config: WipConfig?
    @State private var labelInput = ""
    @State private var saving = false
    @State private var saved = false
    @State private var error: String?

    var body: some View {
        Group {
            if let config {
                form(config)
            } else if let error {
                Text("Couldn't load config: \(error)").foregroundStyle(.red)
            } else {
                ProgressView().controlSize(.small)
            }
        }
        .task {
            do { config = try await client.wipConfig() } catch { self.error = error.localizedDescription }
        }
    }

    private func form(_ config: WipConfig) -> some View {
        VStack(alignment: .leading, spacing: 18) {
            VStack(alignment: .leading, spacing: 8) {
                SettingsSectionHeader(title: "Sources",
                                      blurb: "Which streams feed the \"In progress\" list in the attention bar and on the Tasks page.")
                ForEach(WipConfig.sourceFields, id: \.label) { field in
                    Toggle(isOn: Binding(get: { config.sources[keyPath: field.key] }, set: { on in
                        var next = config
                        next.sources[keyPath: field.key] = on
                        update(next)
                    })) {
                        VStack(alignment: .leading, spacing: 1) {
                            Text(field.label)
                            Text(field.hint).font(.caption).foregroundStyle(.secondary)
                        }
                    }
                }
            }
            VStack(alignment: .leading, spacing: 8) {
                SettingsSectionHeader(title: "GitHub issue labels", blurb: "Surfaces open GitHub issues assigned to you carrying any of these labels, across your issue-tracked repos. Leave empty to disable.")
                WrapLayout(spacing: 8) {
                    if config.issueLabels.isEmpty {
                        Text("No labels configured.").font(.caption).foregroundStyle(.tertiary)
                    }
                    ForEach(config.issueLabels, id: \.self) { label in
                        HStack(spacing: 4) {
                            Text(label).font(.caption)
                            Button { update(config.removing(label: label)) } label: { Image(systemName: "xmark") }
                                .buttonStyle(.borderless).font(.caption2).accessibilityLabel("Remove \(label)")
                        }
                        .padding(.horizontal, 6).padding(.vertical, 2)
                        .background(.quaternary, in: RoundedRectangle(cornerRadius: 4))
                    }
                }
                TextField("Label", text: $labelInput, prompt: Text("Add a label and press Enter (e.g. in-progress)"))
                    .labelsHidden().textFieldStyle(.roundedBorder).frame(maxWidth: 420)
                    .onSubmitOrBlur(labelInput, addLabel)
            }
            HStack {
                Button(saving ? "Saving…" : "Save") { Task { await save() } }
                    .buttonStyle(.borderedProminent).disabled(saving)
                if saved { Text("Saved").font(.caption).foregroundStyle(.green) }
                if let error { Text(error).font(.caption).foregroundStyle(.red) }
            }
        }
    }

    private func update(_ next: WipConfig) {
        saved = false
        config = next
    }

    private func addLabel() {
        guard let config else { return }
        let next = config.adding(label: labelInput)
        if next != config { update(next) }
        labelInput = ""
    }

    private func save() async {
        guard let config else { return }
        saving = true
        error = nil
        defer { saving = false }
        do {
            self.config = try await client.saveWipConfig(config)
            saved = true
            app.attention?.wip.reload()
        } catch {
            self.error = error.localizedDescription
        }
    }
}
