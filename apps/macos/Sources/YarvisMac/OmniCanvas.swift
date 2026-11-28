import SwiftUI
import YarvisClient

/// A widget pane's height floor. A pane fills its slot when there's room and
/// keeps this height when a tall stack makes the canvas scroll.
let omniMinPaneHeight: CGFloat = 280
private let omniDefaultGap: CGFloat = 6

/// One element of the layout and, through its children, everything under it.
struct OmniNode: View {
    let key: String
    let spec: JSONValue
    let model: OmniModel
    /// The keys above this one, so a spec whose children loop back renders
    /// the loop once instead of forever.
    var ancestors: Set<String> = []

    var body: some View {
        if !ancestors.contains(key), let element = spec.omniElement(key) {
            content(element)
        }
    }

    private func child(_ key: String) -> OmniNode {
        OmniNode(key: key, spec: spec, model: model, ancestors: ancestors.union([self.key]))
    }

    private func gap(_ element: OmniElement) -> CGFloat {
        element.number("gap").map { CGFloat($0) } ?? omniDefaultGap
    }

    /// Children in spec order. Keys can repeat, so they're told apart by position.
    private func children(_ element: OmniElement) -> [(offset: Int, key: String)] {
        element.children.enumerated().map { ($0.offset, $0.element) }
    }

    @ViewBuilder private func content(_ element: OmniElement) -> some View {
        switch element.type {
        case "Row":
            HStack(alignment: .top, spacing: gap(element)) {
                ForEach(children(element), id: \.offset) { pane($0.key, stacked: false) }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        case "Column":
            VStack(alignment: .leading, spacing: gap(element)) {
                ForEach(children(element), id: \.offset) { pane($0.key, stacked: true) }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        case "Grid":
            let count = min(max(Int(element.number("columns") ?? 2), 1), 6)
            LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: gap(element), alignment: .top),
                                     count: count),
                      spacing: gap(element)) {
                ForEach(children(element), id: \.offset) {
                    child($0.key).frame(maxWidth: .infinity, minHeight: omniMinPaneHeight, alignment: .topLeading)
                }
            }
        case "Panel":
            OmniWidgetFrame(title: element.string("title"), badge: "Panel", height: element.fixedHeight) {
                ScrollView {
                    VStack(alignment: .leading, spacing: omniDefaultGap) {
                        ForEach(children(element), id: \.offset) { child($0.key) }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
            }
        case "Heading":
            Text(element.string("text") ?? "")
                .font(headingFont(element.number("level")))
                .frame(maxWidth: .infinity, alignment: .leading)
        case "Text":
            Text(element.string("text") ?? "")
                .font(.callout)
                .foregroundStyle(element.bool("muted") == true ? .secondary : .primary)
                .frame(maxWidth: .infinity, alignment: .leading)
                .textSelection(.enabled)
        case "Divider":
            Divider()
        default:
            if omniWidgetTitle(element) != nil {
                OmniWidgetFrame(title: omniWidgetTitle(element), badge: omniWidgetBadge(element),
                                height: element.fixedHeight) {
                    OmniWidget(key: key, element: element, model: model)
                }
            }
        }
    }

    /// Text-like elements keep their own height. Everything else shares the
    /// space, except that in a column a widget with a `height` keeps exactly it.
    @ViewBuilder private func pane(_ key: String, stacked: Bool) -> some View {
        let element = spec.omniElement(key)
        if element?.isContentSized == true || (stacked && element?.fixedHeight != nil) {
            child(key).frame(maxWidth: .infinity, alignment: .leading)
        } else {
            child(key).frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        }
    }

    private func headingFont(_ level: Double?) -> Font {
        switch level {
        case 1: return .title2.weight(.semibold)
        case 3: return .callout.weight(.medium)
        default: return .headline
        }
    }
}

/// The bordered, titled box around a widget, with its type as a badge so a
/// generated layout says which block is which.
struct OmniWidgetFrame<Content: View>: View {
    let title: String?
    let badge: String?
    /// Fixed height; without one the frame fills its pane down to `omniMinPaneHeight`.
    let height: Double?
    @ViewBuilder let content: Content

    var body: some View {
        VStack(spacing: 0) {
            if title != nil || badge != nil {
                HStack(spacing: 8) {
                    Text((title ?? "").uppercased())
                        .font(.caption.weight(.medium))
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                    Spacer(minLength: 0)
                    if let badge {
                        Text(badge)
                            .font(.system(size: 10, design: .monospaced))
                            .padding(.horizontal, 5)
                            .padding(.vertical, 2)
                            .background(Color.indigo.opacity(0.2), in: RoundedRectangle(cornerRadius: 3))
                            .foregroundStyle(.indigo)
                    }
                }
                .padding(.horizontal, 8)
                .padding(.vertical, 4)
                Rectangle().fill(Color.indigo.opacity(0.5)).frame(height: 1)
            }
            content
                .padding(6)
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        }
        .frame(maxWidth: .infinity)
        .modifier(OmniPaneHeight(height: height))
        .overlay(Rectangle().stroke(Color.indigo.opacity(0.7), lineWidth: 1))
    }
}

private struct OmniPaneHeight: ViewModifier {
    let height: Double?

    func body(content: Content) -> some View {
        if let height {
            content.frame(height: CGFloat(height))
        } else {
            content.frame(minHeight: omniMinPaneHeight, maxHeight: .infinity)
        }
    }
}

/// A feature widget's body: the native page's view where the app has one,
/// otherwise a pointer to the web UI.
private struct OmniWidget: View {
    @Environment(AppModel.self) private var app
    let key: String
    let element: OmniElement
    let model: OmniModel

    var body: some View {
        switch element.type {
        case "Tasks":
            if let tasks = app.tasks { TasksView(model: tasks) }
        case "Memory":
            if let memory = app.memory { MemoryView(model: memory) }
        case "Sessions":
            if let sessions = app.sessions { SessionsView(model: sessions) }
        // The web's Settings widget is the Dashboard's system status, not the Settings page.
        case "Settings":
            if let client = app.client { DashboardView(client: client) }
        case "Calendar":
            CalendarView(model: model.calendar(key, mode: .agenda), showsModePicker: false)
        case "CalendarWeek":
            CalendarView(model: model.calendar(key, mode: .week), showsModePicker: false)
        case "CalendarMonth":
            CalendarView(model: model.calendar(key, mode: .month), showsModePicker: false)
        case "CalendarDay":
            CalendarView(model: model.calendar(key, mode: .day,
                                               orientation: element.string("orientation") == "horizontal"
                                                   ? .horizontal : .vertical),
                         showsModePicker: false)
        case "Alarms":
            if let alarms = app.alarms { AlarmsView(model: alarms) }
        case "Chat":
            if let chat = app.chat, let thread = model.chatThread(key) {
                ChatPanel(thread: thread, chat: chat)
                    .environment(\.chatLinkRouter, ChatLinkRouter { chat.follow($0) })
                    .environment(\.workspaceNames, chat.workspaceNames)
            }
        case "WorkspaceList":
            OmniWorkspaceList(client: model.widgetClient)
        case "Workspace":
            OmniWorkspace(client: model.widgetClient, workspaceId: element.string("workspaceId") ?? "")
        default:
            OmniWebOnlyWidget(type: element.type)
        }
    }
}

/// Widgets whose page this app doesn't build yet.
private struct OmniWebOnlyWidget: View {
    @Environment(AppModel.self) private var app
    let type: String

    var body: some View {
        VStack(spacing: 8) {
            Text("\(type) is only in the web UI so far.").foregroundStyle(.secondary)
            Button("Show Web UI") { app.showWebUI() }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

/// Every workspace with its repos, PR glyphs and status. Read-only.
private struct OmniWorkspaceList: View {
    @Environment(AppModel.self) private var app
    let client: YarvisClient
    @State private var items: [WorkspaceSummary]?
    @State private var error: String?

    var body: some View {
        Group {
            if let error {
                Text(error).foregroundStyle(.red).font(.callout)
            } else if let items {
                if items.isEmpty {
                    Text("No workspaces.").foregroundStyle(.secondary).font(.callout)
                } else {
                    ScrollView {
                        VStack(spacing: 0) {
                            ForEach(items) { row($0) }
                        }
                    }
                }
            } else {
                ProgressView().controlSize(.small)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .task {
            do {
                items = try await client.workspaceList(badges: false)
            } catch {
                self.error = error.localizedDescription
            }
        }
    }

    private func row(_ ws: WorkspaceSummary) -> some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(ws.name).lineLimit(1)
                    if let repos = ws.repoNames, !repos.isEmpty {
                        Text(repos.joined(separator: ", ")).font(.caption).foregroundStyle(.secondary)
                            .lineLimit(1)
                    }
                }
                Spacer(minLength: 0)
                ForEach(Array((ws.prs ?? []).enumerated()), id: \.offset) { PrGlanceBadge(pr: $0.element) }
                Text(ws.status).font(.caption).foregroundStyle(workspaceStatusColor(ws.status))
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 6)
            Divider()
        }
    }
}

/// One workspace: its status, each repo's branch and main PR, and linked tasks. Read-only.
private struct OmniWorkspace: View {
    let client: YarvisClient
    let workspaceId: String
    @State private var detail: WorkspaceDetail?
    @State private var error: String?

    var body: some View {
        Group {
            if let error {
                Text(error).foregroundStyle(.red).font(.callout)
            } else if let detail {
                ScrollView {
                    VStack(alignment: .leading, spacing: 10) {
                        HStack(spacing: 8) {
                            Text(detail.name).fontWeight(.medium)
                            Text(detail.status).font(.caption).foregroundStyle(.secondary)
                        }
                        VStack(alignment: .leading, spacing: 4) {
                            ForEach(detail.repos) { repo in
                                HStack(spacing: 8) {
                                    Text(repo.repo.name)
                                    Text(repo.branch).font(.caption.monospaced()).foregroundStyle(.secondary)
                                    Spacer(minLength: 8)
                                    Text(omniWorkspaceRepoPrSummary(repo)).foregroundStyle(.secondary)
                                }
                                .font(.caption)
                                .lineLimit(1)
                            }
                        }
                        if !detail.tasks.isEmpty {
                            Divider()
                            VStack(alignment: .leading, spacing: 4) {
                                ForEach(detail.tasks) { task in
                                    Text("\(task.status == "done" ? "✓" : "○") \(task.title)")
                                        .font(.caption)
                                        .foregroundStyle(task.status == "done" ? .green : .primary)
                                }
                            }
                        }
                    }
                    .padding(6)
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
            } else {
                ProgressView().controlSize(.small)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .task(id: workspaceId) {
            do {
                detail = try await client.workspace(id: workspaceId, viewing: false)
                error = nil
            } catch {
                self.error = error.localizedDescription
            }
        }
    }
}
