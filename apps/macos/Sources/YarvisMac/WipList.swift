import SwiftUI
import YarvisClient

/// The In progress rows, one per piece of work with its ticket, task and
/// workspace under it, as the web's `WipList`. What couldn't be read is said,
/// so a short list is never taken for a complete one.
struct WipList: View {
    let model: WipModel
    let items: [WipItem]
    let open: (WipItem) -> Void

    var body: some View {
        let gaps = wipGaps(unavailable: model.overview.unavailable, error: model.error)
        ForEach(gaps, id: \.self) { gap in
            Text(gap).font(.caption).foregroundStyle(.orange).textSelection(.enabled)
        }
        ForEach(items) { WipRow(item: $0, open: open) }
        if items.isEmpty && gaps.isEmpty && !model.loading {
            Text("No work in progress.").foregroundStyle(.secondary)
        }
        Button(model.loading ? "Refreshing…" : "Refresh") { model.reload(refresh: true) }
            .buttonStyle(.borderless)
            .font(.caption)
            .disabled(model.loading)
    }
}

private struct WipRow: View {
    let item: WipItem
    let open: (WipItem) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            Button { open(item) } label: { main }
                .buttonStyle(.plain)
            if let related = item.related, !related.isEmpty {
                WrapLayout(spacing: 6) {
                    ForEach(related) { part in
                        Button { open(part) } label: {
                            Text("\(part.sourceLabel): \(part.title)")
                                .lineLimit(1)
                                .truncationMode(.tail)
                                .font(.caption)
                                .foregroundStyle(.secondary)
                                // `WrapLayout` gives each piece its own width, so a long title is cut here.
                                .frame(maxWidth: 260, alignment: .leading)
                                .fixedSize(horizontal: false, vertical: true)
                                .padding(.horizontal, 5)
                                .padding(.vertical, 1)
                                .background(.quaternary, in: RoundedRectangle(cornerRadius: 4))
                                .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .help(part.title)
                    }
                }
            }
        }
        .padding(.vertical, 2)
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var main: some View {
        HStack(alignment: .top) {
            Text(item.sourceLabel.uppercased())
                .font(.caption2.weight(.medium))
                .padding(.horizontal, 5)
                .padding(.vertical, 1)
                .background(.quaternary, in: RoundedRectangle(cornerRadius: 4))
                .help(item.sourceHint ?? "")
            VStack(alignment: .leading, spacing: 2) {
                Text(item.title).lineLimit(1)
                if let subtitle = item.subtitle {
                    Text(subtitle).font(.caption).foregroundStyle(.secondary).lineLimit(1)
                }
            }
            Spacer()
        }
        .contentShape(Rectangle())
    }
}
