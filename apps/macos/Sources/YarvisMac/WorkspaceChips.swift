import AppKit
import SwiftUI
import YarvisClient

/// A small rounded label, such as a status.
struct Chip: View {
    let text: String
    var color: Color = .secondary
    var help: String?

    var body: some View {
        Text(text)
            .font(.caption2.weight(.medium))
            .padding(.horizontal, 5)
            .padding(.vertical, 1)
            .foregroundStyle(color)
            .background(color.opacity(0.15), in: RoundedRectangle(cornerRadius: 4))
            .help(help ?? "")
    }
}

func workspaceStatusColor(_ status: String) -> Color {
    switch status {
    case "creating", "archiving", "provisioning": return .orange
    case "active", "ready": return .green
    case "error": return .red
    default: return .secondary
    }
}

struct WorkspaceStatusChip: View {
    let status: String

    var body: some View {
        Chip(text: status, color: workspaceStatusColor(status), help: workspaceStatusHelp(status))
    }
}

/// A small spinner while a workspace's agent works, or an orange ring while it
/// waits on a permission prompt. Nothing when it is idle.
struct AgentActivityIndicator: View {
    let activity: WorkspaceAgentActivity?

    var body: some View {
        switch activity {
        case .working:
            ProgressView()
                .controlSize(.mini)
                .help(WorkspaceAgentActivity.working.label)
                .accessibilityLabel(WorkspaceAgentActivity.working.label)
        case .blocked:
            Circle()
                .strokeBorder(.orange, lineWidth: 1.5)
                .frame(width: 9, height: 9)
                .help(WorkspaceAgentActivity.blocked.label)
                .accessibilityLabel(WorkspaceAgentActivity.blocked.label)
        case nil:
            EmptyView()
        }
    }
}

/// Marks a build whose code lives in its container, with no checkout here.
struct InContainerChip: View {
    var body: some View {
        Chip(text: "In container", color: .blue,
             help: "This build's code lives in its container. There is no checkout on this Mac.")
    }
}

struct RepoStatusChip: View {
    let status: String

    var body: some View {
        Chip(text: status, color: workspaceStatusColor(status), help: repoStatusHelp(status))
    }
}

func prGlanceColor(_ glance: PrGlance) -> Color {
    switch glance {
    case .merged, .queued: return .purple
    case .closed, .draft, .noPr, .unknown: return .secondary
    case .conflicts, .checksFailing: return .red
    case .changesRequested, .checksRunning: return .orange
    case .readyToMerge, .approved: return .green
    case .open: return .cyan
    }
}

struct PrGlanceBadge: View {
    let pr: WorkspaceSummaryPr

    var body: some View {
        let glance = prGlance(pr)
        Text(glance.icon)
            .font(.caption)
            .foregroundStyle(prGlanceColor(glance))
            .help(prGlanceTooltip(pr))
    }
}

/// A list row's PR badges, or a count per state once there are too many to show.
struct PrGlanceBadges: View {
    let prs: [WorkspaceSummaryPr]

    var body: some View {
        if prs.count <= maxPrBadges {
            ForEach(Array(prs.enumerated()), id: \.offset) { PrGlanceBadge(pr: $0.element) }
        } else {
            ForEach(prGlanceCounts(prs), id: \.glance) { state in
                Text("\(state.glance.icon) \(state.count)")
                    .font(.caption)
                    .foregroundStyle(prGlanceColor(state.glance))
                    .fixedSize()
                    .help("\(state.glance.label): \(state.count)")
                    .accessibilityLabel("\(state.glance.label): \(state.count)")
            }
        }
    }
}

func prStateColor(_ state: String?) -> Color {
    switch (state ?? "open").lowercased() {
    case "merged": return .purple
    case "closed": return .secondary
    default: return .green
    }
}

func checksColor(_ rollup: String?) -> Color {
    switch rollup {
    case "success": return .green
    case "failure": return .red
    case "pending": return .orange
    default: return .secondary
    }
}

/// A small copy button that says "Copied" for a moment.
struct CopyButton: View {
    /// Read only when clicked, so a long list's joined paths aren't built on every render.
    let text: () -> String
    var help: String
    @State private var copied = false

    init(text: @autoclosure @escaping () -> String, help: String = "Copy") {
        self.text = text
        self.help = help
    }

    var body: some View {
        Button {
            copyToPasteboard(clipboardSafeText(text()))
            copied = true
            Task {
                try? await Task.sleep(for: .seconds(1.5))
                copied = false
            }
        } label: {
            Image(systemName: copied ? "checkmark" : "doc.on.doc")
        }
        .buttonStyle(.borderless)
        .controlSize(.small)
        .help(help)
    }
}

/// Lays its children out left to right, starting a new row when the next
/// one doesn't fit, so a narrow window wraps a header rather than cutting it.
struct FlowLayout: Layout {
    var spacing: CGFloat = 6
    var lineSpacing: CGFloat = 4

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        arrange(width: proposal.width ?? .infinity, subviews).size
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        let frames = arrange(width: bounds.width, subviews).frames
        for (subview, frame) in zip(subviews, frames) {
            subview.place(at: CGPoint(x: bounds.minX + frame.minX, y: bounds.minY + frame.minY),
                          proposal: ProposedViewSize(frame.size))
        }
    }

    /// Each child gets its ideal width, capped at the row's, and rows are as
    /// tall as their tallest child, with children centred in them.
    private func arrange(width: CGFloat, _ subviews: Subviews) -> (frames: [CGRect], size: CGSize) {
        var frames: [CGRect] = []
        var rowStart = 0
        var x: CGFloat = 0
        var y: CGFloat = 0
        var rowHeight: CGFloat = 0
        var widest: CGFloat = 0

        func finishRow() {
            for i in rowStart..<frames.count {
                frames[i].origin.y = y + (rowHeight - frames[i].height) / 2
            }
            y += rowHeight
        }

        for subview in subviews {
            let ideal = subview.sizeThatFits(.unspecified)
            let size = ideal.width > width
                ? subview.sizeThatFits(ProposedViewSize(width: width, height: nil))
                : ideal
            if x > 0, x + size.width > width {
                finishRow()
                y += lineSpacing
                rowStart = frames.count
                x = 0
                rowHeight = 0
            }
            frames.append(CGRect(origin: CGPoint(x: x, y: 0), size: size))
            x += size.width + spacing
            rowHeight = max(rowHeight, size.height)
            widest = max(widest, x - spacing)
        }
        if !frames.isEmpty { finishRow() }
        return (frames, CGSize(width: width.isFinite ? min(widest, width) : widest, height: y))
    }
}

/// A small icon button for removing something, labelled for VoiceOver.
struct RemoveButton: View {
    let label: String
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Image(systemName: "xmark").font(.caption2)
        }
        .buttonStyle(.borderless)
        .help(label)
        .accessibilityLabel(label)
    }
}
