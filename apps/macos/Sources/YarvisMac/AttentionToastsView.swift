import SwiftUI
import YarvisClient

/// Long enough to read a short note and reach for its button, as on the web.
private let toastDuration: Duration = .seconds(10)

/// As long as the web's pop-ups that open on their own ignore clicks.
private let toastArmingDelay: Duration = .milliseconds(1200)

extension View {
    /// Shows new attention items over the page while the attention bar is
    /// collapsed, and the answer sheet, which opens from a toast or the bar.
    func attentionPopups() -> some View { modifier(AttentionPopups()) }
}

private struct AttentionPopups: ViewModifier {
    @Environment(AppModel.self) private var app

    func body(content: Content) -> some View {
        content
            .overlay(alignment: .bottomTrailing) {
                if let model = app.attention, !app.attentionOpen {
                    VStack(spacing: 8) {
                        ForEach(model.visibleToasts) { toast in
                            AttentionToastView(model: model, toast: toast)
                                // Every toast ignores clicks again when one comes or goes, since
                                // the others move: a double click must not land on the next one.
                                .armedAfterAppearing(id: model.visibleToasts.map(\.id).joined(separator: " "),
                                                     delay: toastArmingDelay)
                        }
                    }
                    .frame(width: 360)
                    .padding(16)
                }
            }
            .sheet(item: Binding(get: { app.alarmTakeoverShowing ? nil : app.attention?.answering },
                                 set: { if !app.alarmTakeoverShowing { app.attention?.answering = $0 } })) { item in
                if let model = app.attention { AnswerSheet(model: model, item: item) }
            }
    }
}

/// One new item. Timing out or hiding it leaves the item in the bar.
private struct AttentionToastView: View {
    let model: AttentionModel
    let toast: AttentionToast
    @Environment(\.controlActiveState) private var activeState
    @State private var hovering = false

    var body: some View {
        // The countdown only runs while the user could be reading.
        let counting = activeState != .inactive && !hovering
        HStack(alignment: .top) {
            AttentionKindIcon(kind: kind)
            Button { model.open(toast) } label: {
                VStack(alignment: .leading, spacing: 2) {
                    Text(toast.title).bold().lineLimit(1)
                    if let body = toast.body {
                        Text(body).font(.caption).foregroundStyle(.secondary).lineLimit(3)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            if case .item(let item) = toast.subject, item.kind == "message" {
                Button("Mark read") { model.markRead(item) }
            }
            Button { model.hideToast(id: toast.id) } label: { Image(systemName: "xmark") }
                .buttonStyle(.borderless)
                .accessibilityLabel("Hide notification")
                .help("Hide; it stays in the attention bar")
        }
        .padding(12)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 10))
        .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(.separator))
        .shadow(radius: 6)
        .onHover { hovering = $0 }
        .task(id: counting) {
            guard counting else { return }
            do { try await Task.sleep(for: toastDuration) } catch { return }
            model.hideToast(id: toast.id)
        }
    }

    private var kind: String {
        switch toast.subject {
        case .item(let item): return item.kind
        case .approval: return "permission"
        }
    }
}
