import SwiftUI
import YarvisClient

/// Says what a rendered page would hide in `text`.
struct HiddenWarning: View {
    let text: String

    var body: some View {
        let hidden = hiddenParts(text)
        if !hidden.isEmpty {
            Text(verbatim: "This has \(showInvisible(hidden.joined(separator: ", "))).")
                .font(.caption).foregroundStyle(.orange).textSelection(.enabled)
        }
    }
}
