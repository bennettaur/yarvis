import SwiftUI
import YarvisClient

struct WorkspacesView: View {
    @Bindable var model: WorkspacesModel

    var body: some View {
        HSplitView {
            WorkspaceListColumn(model: model)
                .frame(minWidth: 220, idealWidth: 280, maxWidth: 420)
            Group {
                if let form = model.newWorkspace {
                    NewWorkspaceView(model: form, onCancel: model.cancelNewWorkspace)
                } else if let detail = model.detail {
                    WorkspaceDetailView(model: detail).id(detail.id)
                } else {
                    Text("Select a workspace or create a new one.")
                        .foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
            }
            .frame(minWidth: 500, maxWidth: .infinity, maxHeight: .infinity)
        }
        .onAppear { model.appeared() }
    }
}

private struct WorkspaceListColumn: View {
    @Bindable var model: WorkspacesModel

    var body: some View {
        let groups = model.shownGroups
        let attention = model.attentionIds
        VStack(spacing: 0) {
            HStack {
                Text("Workspaces").font(.headline)
                if model.refreshing { ProgressView().controlSize(.mini) }
                Spacer()
                Button("New") { model.startNewWorkspace() }
                    .controlSize(.small)
            }
            .padding(8)
            if let error = model.error {
                Text(error)
                    .font(.caption)
                    .foregroundStyle(.red)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 8)
            }
            if model.canGroupByRun {
                Picker("Group by", selection: $model.groupBy) {
                    ForEach(WorkspaceGrouping.allCases) { Text($0.label).tag($0) }
                }
                .controlSize(.small)
                .font(.caption)
                .fixedSize()
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 8)
                .padding(.bottom, 4)
            }
            if groups.isEmpty {
                Text(model.showArchived || model.archivedCount == 0 ? "No workspaces yet." : "No active workspaces.")
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                List(selection: $model.selectedId) {
                    ForEach(groups) { group in
                        SwiftUI.Section {
                            ForEach(group.workspaces) { ws in
                                WorkspaceRow(ws: ws, needsYou: attention.contains(ws.id),
                                             selected: model.selectedId == ws.id,
                                             activity: model.agentActivity[ws.id])
                                    .tag(ws.id)
                                    .contextMenu { WorkspaceRowMenu(model: model, ws: ws) }
                            }
                        } header: {
                            if let run = group.run {
                                Button { model.openFactoryRun(run) } label: { Text(verbatim: showInvisible(group.label)).lineLimit(1) }
                                    .buttonStyle(.plain)
                                    .help(Text(verbatim: "Open the factory run: \(showInvisible(group.label))"))
                            } else {
                                Text(group.label.uppercased())
                            }
                        }
                    }
                }
                .listStyle(.sidebar)
            }
            if model.archivedCount > 0 {
                Button(model.showArchived ? "Hide archived" : "Show archived (\(model.archivedCount))") {
                    model.showArchived.toggle()
                }
                .buttonStyle(.borderless)
                .font(.caption)
                .padding(6)
            }
        }
    }
}

private struct WorkspaceRow: View {
    let ws: WorkspaceSummary
    let needsYou: Bool
    let selected: Bool
    let activity: WorkspaceAgentActivity?

    var body: some View {
        let idle = idleDays(ws)
        HStack(spacing: 6) {
            if needsYou {
                Circle().fill(.orange).frame(width: 6, height: 6)
            }
            Text(ws.name)
                .lineLimit(1)
                .truncationMode(.tail)
                .opacity(idle == nil ? 1 : 0.6)
                .foregroundStyle(needsYou && !selected ? AnyShapeStyle(.orange) : AnyShapeStyle(.primary))
            if let number = ws.mainPrNumber {
                // `verbatim` keeps a four-digit number from reading as "1,234".
                Text(verbatim: "#\(number)")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .fixedSize()
            }
            Spacer(minLength: 4)
            if let idle {
                Text("idle \(idle)d")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .help("Not opened and no agent activity for \(idle) days — archive it if the work is done")
            }
            AgentActivityIndicator(activity: activity)
            PrGlanceBadges(prs: ws.prs ?? [])
            if ws.codeInContainer == true { InContainerChip() }
            WorkspaceStatusChip(status: ws.status)
        }
        .help(needsYou ? "\(ws.name) — needs you" : ws.name)
    }
}

/// A row's right-click menu.
private struct WorkspaceRowMenu: View {
    let model: WorkspacesModel
    let ws: WorkspaceSummary

    var body: some View {
        Button("Open") { model.open(id: ws.id, focusSessionKey: nil) }
        let prs = ws.prs ?? []
        if !prs.isEmpty {
            let repos = Set(prs.map(\.repoName))
            ForEach(Array(prs.enumerated()), id: \.offset) { _, pr in
                Button(repos.count > 1 ? "Open \(pr.repoName) #\(pr.prNumber) ↗" : "Open PR #\(pr.prNumber) ↗") {
                    model.openPr(workspaceId: ws.id, pr)
                }
            }
        }
        Button("Copy path") { model.copyPath(ws) }
        if !ws.isArchived {
            Divider()
            Button("Archive…") { model.archive(id: ws.id) }
                .disabled(ws.isTearingDown)
        }
    }
}
