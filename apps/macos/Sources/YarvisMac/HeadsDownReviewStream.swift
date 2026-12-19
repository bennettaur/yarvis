import SwiftUI
import YarvisClient

/// The PRs review prep has ready or is preparing, and the backlog behind them.
/// Follows the web's `ReviewStream.tsx`.
struct HeadsDownReviewStream: View {
    let stream: ReviewStream
    @State private var showBacklog = false

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(stream.summary).font(.callout)
            ForEach(stream.slots, id: \.pr) { slot in
                HStack(spacing: 8) {
                    Text(slot.pr).font(.caption.monospaced()).textSelection(.enabled)
                    Text(slot.stateLabel).foregroundStyle(.secondary)
                    if let risk = slot.riskLabel { ReviewRiskBadge(risk: slot.risk ?? "", label: risk) }
                }
                .font(.caption)
            }
            if !stream.backlog.isEmpty {
                DisclosureGroup("Backlog, next first", isExpanded: $showBacklog) {
                    VStack(alignment: .leading, spacing: 4) {
                        ForEach(Array(stream.backlog.enumerated()), id: \.element.pr) { index, item in
                            HStack(spacing: 8) {
                                Text("\(index + 1).").foregroundStyle(.tertiary)
                                Text(item.pr).font(.caption.monospaced()).textSelection(.enabled)
                                if let at = item.backloggedAt.flatMap(parseISODate) {
                                    Text("added \(at.formatted(.relative(presentation: .named)))")
                                        .foregroundStyle(.secondary)
                                }
                            }
                            .font(.caption)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
                .font(.caption)
            }
        }
    }
}

/// A verification report's risk level, in words as well as colour.
private struct ReviewRiskBadge: View {
    let risk: String
    let label: String

    private var tint: Color {
        switch risk {
        case "high": return .red
        case "medium": return .orange
        default: return .green
        }
    }

    var body: some View {
        Text(label)
            .font(.caption2.weight(.medium))
            .foregroundStyle(tint)
            .padding(.horizontal, 5).padding(.vertical, 1)
            .background(tint.opacity(0.12), in: RoundedRectangle(cornerRadius: 4))
            .overlay(RoundedRectangle(cornerRadius: 4).strokeBorder(tint.opacity(0.5)))
            .help("The risk the PR's verification report assessed")
    }
}
