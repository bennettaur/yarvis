import SwiftUI
import YarvisClient

/// One server approval with its answers. A signature can also be approved for
/// a while, as on the web's approvals list.
struct ApprovalRow: View {
    let approval: Approval
    /// Every approval listed with this one. When one goes, the rows below move
    /// up, so all of them ignore clicks again.
    let listed: [Approval]
    let answer: (_ approve: Bool, _ allowForSecs: Int?) -> Void
    @State private var typedMinutes = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            VStack(alignment: .leading) {
                Text(approval.summary)
                Text(approval.kind).font(.caption).foregroundStyle(.secondary)
            }
            HStack {
                Button("Deny") { answer(false, nil) }
                Spacer()
                Button("Approve") { answer(true, nil) }.buttonStyle(.borderedProminent)
            }
            .armedAfterAppearing(id: listed.map(\.id).joined(separator: " "))
            let maxMinutes = SigningGrant.maxMinutes(for: approval)
            if maxMinutes >= 1 {
                let customSecs = SigningGrant.customSecs(typedMinutes, for: approval)
                let allowCustom = { if let customSecs { answer(true, customSecs) } }
                HStack(spacing: 6) {
                    Text("Approve and stop asking for")
                    ForEach(SigningGrant.offered(for: approval)) { duration in
                        Button(duration.label) { answer(true, duration.secs) }
                    }
                    Text("or")
                    TextField("1–\(maxMinutes)", text: $typedMinutes)
                        .frame(width: 56)
                        .accessibilityLabel("Custom minutes")
                        .onSubmit(allowCustom)
                    Text("min")
                    Button("Allow", action: allowCustom)
                        .disabled(customSecs == nil)
                }
                .font(.caption)
                .foregroundStyle(.secondary)
                .armedAfterAppearing(id: listed.map(\.id).joined(separator: " "))
            }
        }
    }
}
