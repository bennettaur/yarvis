import SwiftUI
import YarvisClient

/// The attention bar's In progress list: what the user has open, rolled up
/// by the server, each row opening its place.
struct AttentionWipSection: View {
    let model: AttentionModel

    var body: some View {
        let items = model.wip.overview.items
        SwiftUI.Section {
            WipList(model: model.wip, items: items) { model.open($0) }
        } header: {
            HStack {
                Text("In progress")
                Spacer()
                Text("\(items.count)").foregroundStyle(.tertiary)
            }
        }
    }
}
