import SwiftUI
import YarvisClient

/// What the New ticket tab holds. The sheet owns it, so an edited draft, or a
/// ticket still to be linked, survives a look at another tab.
struct NewTicketForm {
    var targets: [TicketTarget]?
    var repo = ""
    var type = ""
    var title = ""
    var text = ""
    var working: Work?
    var error: String?
    /// A ticket that was filed but not linked.
    var unlinked: IssueSummary?
    /// Kept across retries, so one whose answer was lost doesn't file a second ticket.
    let requestId = UUID().uuidString.lowercased()

    enum Work { case drafting, filing }

    var target: TicketTarget? { targets?.first { $0.id == repo } }
}

/// Writes a ticket for work that started without one. A model drafts it from
/// the workspace, the user edits it, and only File ticket files it. The web's
/// `NewTicketTab`, with its wording.
struct NewTicketTab: View {
    let model: WorkspaceDetailModel
    @Binding var form: NewTicketForm
    let disabled: Bool
    let onLink: (LinkIssueInput) -> Void
    let onFiled: () -> Void

    private var busy: Bool { disabled || form.working != nil }

    var body: some View {
        Group {
            if let issue = form.unlinked {
                unlinked(issue)
            } else if form.targets == nil {
                Text("Loading…").font(.caption).foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                fields
            }
        }
        .task { await load() }
    }

    private func unlinked(_ issue: IssueSummary) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 4) {
                Text("Filed")
                if let url = URL(string: issue.url) {
                    Link(issue.displayId, destination: url)
                } else {
                    Text(issue.displayId)
                }
            }
            Text("Couldn’t link it to this workspace.").foregroundStyle(.secondary)
            Button("Try linking again") { onLink(LinkIssueInput(filed: issue)) }
                .disabled(disabled)
            Spacer(minLength: 0)
        }
        .font(.callout)
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var fields: some View {
        VStack(alignment: .leading, spacing: 8) {
            if let error = form.error { Text(error).font(.caption).foregroundStyle(.red) }
            if let target = form.target {
                Picker("Repo", selection: $form.repo) {
                    ForEach(form.targets ?? []) { Text($0.label).tag($0.id) }
                }
                .disabled(busy)
                .onChange(of: form.repo) { form.type = form.target?.defaultType ?? "" }
                if let note = target.problem ?? target.visibilityWarning {
                    Text(note).font(.caption).foregroundStyle(.orange)
                        .fixedSize(horizontal: false, vertical: true)
                }
                HStack {
                    Text("Drafts from this workspace’s brief, commits, changed files and session. Check it before you file it.")
                        .font(.caption).foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                    Spacer()
                    Button(draftLabel) { draft(target) }.disabled(busy)
                }
                if target.needsType {
                    if target.types.isEmpty {
                        TextField("Type", text: $form.type).textFieldStyle(.roundedBorder).disabled(busy)
                    } else {
                        Picker("Type", selection: $form.type) {
                            ForEach(target.types, id: \.self) { Text($0).tag($0) }
                        }
                        .disabled(busy)
                    }
                }
                Text("Title").font(.caption.weight(.medium))
                TextField("Short title", text: $form.title).textFieldStyle(.roundedBorder).disabled(busy)
                Text("Description").font(.caption.weight(.medium))
                TextEditor(text: $form.text)
                    .font(.callout)
                    .frame(minHeight: 140)
                    .overlay(RoundedRectangle(cornerRadius: 5).stroke(.quaternary))
                    .disabled(busy)
                    .accessibilityLabel("Description")
                HStack {
                    Spacer()
                    Button(form.working == .filing ? "Filing…" : "File ticket") { file(target) }
                        .disabled(busy || !target.canFile(title: form.title, type: form.type))
                }
            } else if form.error == nil {
                Text("This workspace has no repos.").font(.caption).foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
            Spacer(minLength: 0)
        }
    }

    private var draftLabel: String {
        if form.working == .drafting { return "Drafting…" }
        return form.title.isEmpty && form.text.isEmpty ? "Draft ticket" : "Draft again"
    }

    private func load() async {
        guard form.targets == nil else { return }
        do {
            let targets = try await model.client.workspaceTicketTargets(id: model.id)
            let first = targets.first { $0.problem == nil } ?? targets.first
            form.repo = first?.id ?? ""
            form.type = first?.defaultType ?? ""
            form.targets = targets
        } catch is CancellationError {
            // The tab was left before the answer came. It loads again when shown.
        } catch let error as URLError where error.code == .cancelled {
        } catch {
            form.error = error.localizedDescription
            form.targets = []
        }
    }

    private func draft(_ target: TicketTarget) {
        run(.drafting) {
            let draft = try await model.client.draftWorkspaceTicket(id: model.id, repo: target.id)
            form.title = draft.title
            form.text = draft.body
        }
    }

    private func file(_ target: TicketTarget) {
        run(.filing) {
            let filed = try await model.client.fileWorkspaceTicket(
                id: model.id, requestId: form.requestId, target: target, type: form.type,
                title: form.title, body: form.text)
            if filed.linkError != nil {
                form.unlinked = filed.issue
            } else {
                await model.ticketLinked()
                onFiled()
            }
        }
    }

    private func run(_ work: NewTicketForm.Work, _ action: @escaping () async throws -> Void) {
        form.working = work
        form.error = nil
        Task {
            do { try await action() } catch { form.error = error.localizedDescription }
            form.working = nil
        }
    }
}
