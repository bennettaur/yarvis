import SwiftUI
import YarvisClient

/// Omni's Settings widget: read-only system status, read every 5 seconds
/// while it shows. Configuration lives on the Settings page.
struct SystemStatusView: View {
    let client: YarvisClient
    @State private var system = SystemStatus()
    /// False until the first read answers, so the widget doesn't show a row of
    /// grey dots and "unknown" as if they were the answer.
    @State private var loaded = false

    var body: some View {
        Group {
            if loaded {
                form
            } else {
                ProgressView("Checking the server…")
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .task {
            while !Task.isCancelled {
                system = await client.systemStatus()
                loaded = true
                try? await Task.sleep(for: .seconds(5))
            }
        }
    }

    private var form: some View {
        Form {
            SwiftUI.Section("System") {
                row("Server") {
                    StatusDot(state: system.health == .checking ? nil : system.health == .ok)
                    Text(system.health.rawValue)
                }
                row("Database") {
                    if let db = system.db, db.configured {
                        StatusDot(state: db.reachable)
                        Text(system.databaseText)
                    } else {
                        Text(system.databaseText).foregroundStyle(.secondary)
                    }
                }
                keyRow("Anthropic key", system.status?.providers.anthropic)
                keyRow("Gemini key", system.status?.providers.gemini)
                keyRow("Cerebras key", system.status?.providers.cerebras)
                keyRow("Hugging Face key", system.status?.providers.huggingface)
            }
        }
        .formStyle(.grouped)
    }

    private func row(_ label: String, @ViewBuilder _ value: () -> some View) -> some View {
        LabeledContent(label) {
            HStack(spacing: 8) { value() }
        }
    }

    private func keyRow(_ label: String, _ present: Bool?) -> some View {
        row(label) {
            StatusDot(state: present).help(providerKeyLabel(present)).accessibilityLabel(providerKeyLabel(present))
        }
    }
}

/// Green when set, red when not, grey while unknown.
struct StatusDot: View {
    let state: Bool?

    var body: some View {
        Circle()
            .fill(state == nil ? Color.secondary : state == true ? .green : .red)
            .frame(width: 8, height: 8)
    }
}
