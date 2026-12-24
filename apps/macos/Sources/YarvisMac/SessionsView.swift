import SwiftUI
import YarvisClient

/// The Sessions page: the live sessions, then Claude Code sessions by
/// project, with their transcripts, and the saved plans.
struct SessionsView: View {
    @Bindable var model: SessionsModel
    @State private var sessionQuery = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Picker("View", selection: $model.view) {
                ForEach(SessionsModel.View.allCases) { Text($0.title).tag($0) }
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .fixedSize()
            switch model.view {
            case .live:
                LiveSessionsList(model: model)
            case .sessions:
                sessions
                errorText(model.projectsError)
                errorText(model.sessionsError)
            case .plans:
                plans
                errorText(model.plansError)
            }
        }
        .padding(16)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .onAppear { model.appeared() }
    }

    @ViewBuilder private func errorText(_ error: String?) -> some View {
        if let error { Text(error).foregroundStyle(.red).font(.callout) }
    }

    private var projectBinding: Binding<String> {
        Binding(get: { model.projectDir }, set: { dir in Task { await model.selectProject(dir) } })
    }

    @ViewBuilder private var sessions: some View {
        // Hidden with no projects, since an empty selection would match no tag.
        if !model.projects.isEmpty {
            Picker("Project", selection: projectBinding) {
                ForEach(model.projects) { Text($0.label).tag($0.dir) }
            }
            .labelsHidden()
            .frame(maxWidth: .infinity)
        }
        if model.initialLoading || model.sessionsLoading || model.transcriptLoading {
            SessionsLoading(label: model.transcriptLoading ? "Loading transcript…" : "Loading sessions…")
        } else if let transcript = model.transcript {
            Button("← back to sessions") { model.transcript = nil }
                .buttonStyle(.link)
                .foregroundStyle(.secondary)
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 12) {
                    ForEach(Array(transcript.enumerated()), id: \.offset) { _, entry in
                        VStack(alignment: .leading, spacing: 4) {
                            Text(entry.role.uppercased())
                                .font(.caption)
                                .tracking(0.5)
                                .foregroundStyle(.secondary)
                            Text(entry.text).textSelection(.enabled)
                        }
                    }
                }
                .padding(16)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .sessionsPanel()
        } else if model.projects.isEmpty {
            // Only once the read answered without error, or it would claim none.
            if model.projectsError == nil { SessionsEmpty(text: "No Claude Code projects found.") }
        } else {
            TextField("Search sessions", text: $sessionQuery)
                .textFieldStyle(.roundedBorder)
                .accessibilityLabel("Search sessions")
            let rows = ccSessionRows(model.sessions, query: sessionQuery)
            if model.sessions.isEmpty {
                // Only once the read answered without error, or it would claim none.
                if model.sessionsError == nil { SessionsEmpty(text: "No sessions in this project.") }
            } else if rows.isEmpty {
                SessionsEmpty(text: "No sessions match your search.")
            } else {
                List(rows) { row in
                    Button { Task { await model.openTranscript(row.session) } } label: {
                        SessionsRow(title: row.session.displayTitle, meta: row.session.metaLine)
                    }
                    .buttonStyle(.plain)
                    // No id, no transcript to open.
                    .disabled(row.session.id == nil)
                }
                .sessionsPanel()
            }
        }
    }

    @ViewBuilder private var plans: some View {
        if model.plansLoading || model.planLoading {
            SessionsLoading(label: model.planLoading ? "Loading plan…" : "Loading plans…")
        } else if let content = model.planContent {
            Button("← back to plans") { model.planContent = nil }
                .buttonStyle(.link)
                .foregroundStyle(.secondary)
            ScrollView {
                Text(content)
                    .font(.system(.caption, design: .monospaced))
                    .textSelection(.enabled)
                    .padding(16)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            .sessionsPanel()
        } else if model.plans.isEmpty {
            if model.plansError == nil { SessionsEmpty(text: "No saved plans.") }
        } else {
            List(model.plans) { plan in
                Button { Task { await model.openPlan(plan) } } label: {
                    SessionsRow(title: plan.title ?? plan.name, meta: String(plan.updatedAt.prefix(10)))
                }
                .buttonStyle(.plain)
            }
            .sessionsPanel()
        }
    }
}

private struct SessionsRow: View {
    let title: String
    let meta: String

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(title).lineLimit(1).help(title)
            Text(meta).font(.caption).foregroundStyle(.secondary)
        }
        .padding(.vertical, 4)
        .frame(maxWidth: .infinity, alignment: .leading)
        .contentShape(Rectangle())
    }
}

private struct SessionsEmpty: View {
    let text: String

    var body: some View {
        Text(text).foregroundStyle(.secondary).frame(maxWidth: .infinity, alignment: .leading)
    }
}

private struct SessionsLoading: View {
    let label: String

    var body: some View {
        HStack(spacing: 8) {
            ProgressView().controlSize(.small)
            Text(label).foregroundStyle(.secondary)
        }
    }
}

private extension View {
    func sessionsPanel() -> some View {
        clipShape(RoundedRectangle(cornerRadius: 12))
            .overlay(RoundedRectangle(cornerRadius: 12).strokeBorder(.quaternary))
    }
}
