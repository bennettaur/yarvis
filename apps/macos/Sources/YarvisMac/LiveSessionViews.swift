import AppKit
import SwiftUI
import YarvisClient

/// One session's kind of work, last action, model, context use and running subagents.
struct LiveSessionDetails: View {
    let session: LiveSession

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            FlowLayout(spacing: 10) {
                Text(session.status).foregroundStyle(session.blocked ? .orange : .primary)
                Text(session.terminalLabel)
                if let action = session.lastAction { Text(action).monospaced().help("Last action") }
                if let model = session.model { Text(model).help("Model") }
                if let label = session.contextLabel {
                    HStack(spacing: 5) {
                        if let percent = session.contextPercent {
                            ProgressView(value: Double(percent), total: 100)
                                .tint(percent >= 80 ? .orange : .accentColor)
                                .frame(width: 64)
                                .accessibilityHidden(true)
                        }
                        Text(label)
                    }
                    .help("Context used at the session's last reply")
                }
            }
            ForEach(session.subagents) { subagent in
                FlowLayout(spacing: 10) {
                    Text(subagent.agentType ?? "subagent").foregroundStyle(.primary)
                    if let work = subagent.work { Text(work.label) }
                    if let action = subagent.lastAction { Text(action).monospaced() }
                    if let model = subagent.model { Text(model) }
                }
                .padding(.leading, 12)
            }
        }
        .font(.caption)
        .foregroundStyle(.secondary)
    }
}

/// What the workspace's running sessions are doing: a line for each that
/// opens into the details.
struct WorkspaceSessions: View {
    let sessions: [LiveSession]
    @AppStorage("workspaces.sessionsExpanded") private var expanded = false

    var body: some View {
        if !sessions.isEmpty {
            VStack(alignment: .leading, spacing: 6) {
                Button { expanded.toggle() } label: {
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        Image(systemName: expanded ? "chevron.down" : "chevron.right").frame(width: 12)
                        if expanded {
                            Text("Sessions")
                        } else {
                            VStack(alignment: .leading, spacing: 2) {
                                ForEach(sessions) { Text($0.summary).lineLimit(1) }
                            }
                        }
                    }
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityHint(expanded ? "Hides session details" : "Shows session details")
                if expanded {
                    ForEach(sessions) { LiveSessionDetails(session: $0).padding(.leading, 18) }
                }
            }
        }
    }
}

/// Every live session across the workspaces. Clicking one opens its terminal.
struct LiveSessionsList: View {
    let model: SessionsModel

    var body: some View {
        content.task {
            while !Task.isCancelled {
                if NSApp.isActive || model.live == nil { await model.refreshLive() }
                try? await Task.sleep(for: .seconds(5))
            }
        }
        // The loop skips ticks in the background, so coming back reads at once.
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            Task { await model.refreshLive() }
        }
    }

    @ViewBuilder private var content: some View {
        if let sessions = model.live {
            if sessions.isEmpty {
                Text("No Claude Code sessions are running in a workspace.").foregroundStyle(.secondary)
            } else {
                List(sessions) { session in
                    VStack(alignment: .leading, spacing: 4) {
                        Button(session.workspaceName) { model.open(session) }.buttonStyle(.link)
                        LiveSessionDetails(session: session)
                    }
                    .padding(.vertical, 4)
                }
                .clipShape(RoundedRectangle(cornerRadius: 12))
                .overlay(RoundedRectangle(cornerRadius: 12).strokeBorder(.quaternary))
            }
        } else if let error = model.liveError {
            Text(error).foregroundStyle(.red).font(.callout)
        } else {
            HStack(spacing: 8) {
                ProgressView().controlSize(.small)
                Text("Loading live sessions…").foregroundStyle(.secondary)
            }
        }
    }
}
