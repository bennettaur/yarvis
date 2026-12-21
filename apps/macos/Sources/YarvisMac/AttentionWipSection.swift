import SwiftUI
import YarvisClient

/// The attention panel's In progress list: what the user has open, rolled up
/// by the server, each row opening its place, as the web's `WipRow`.
struct AttentionWipSection: View {
    let model: AttentionModel

    var body: some View {
        SwiftUI.Section {
            if let error = model.wipError {
                HStack(alignment: .firstTextBaseline) {
                    Text(error).foregroundStyle(.red).textSelection(.enabled)
                    Spacer()
                    Button("Retry") { model.reloadWip() }
                }
            } else if model.wip.isEmpty {
                if model.wipLoading {
                    ProgressView().controlSize(.small)
                } else {
                    Text("No work in progress.").foregroundStyle(.secondary)
                }
            }
            ForEach(model.wip) { item in
                Button { model.open(item) } label: { row(item) }
                    .buttonStyle(.plain)
            }
        } header: {
            HStack {
                Text("In progress")
                Spacer()
                Text("\(model.wip.count)").foregroundStyle(.tertiary)
            }
        }
    }

    private func row(_ item: WipItem) -> some View {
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
        .padding(.vertical, 2)
    }
}
