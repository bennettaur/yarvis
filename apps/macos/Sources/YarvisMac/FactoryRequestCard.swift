import SwiftUI
import YarvisClient

/// The open requests: a session's question, an escalation, or gate A's
/// criteria to approve.
struct FactoryRequestList: View {
    let requests: [FactoryRequest]
    let factory: FactoryModel
    let onAnswered: () async -> Void

    var body: some View {
        if !requests.isEmpty {
            let armingKey = FactoryRequest.armingKey(requests)
            VStack(alignment: .leading, spacing: 8) {
                Text("Waiting on you (\(requests.count))").font(.headline)
                ForEach(requests) { request in
                    FactoryRequestCard(request: request, armingKey: armingKey, factory: factory, onAnswered: onAnswered)
                }
            }
        }
    }
}

/// One request. The title is the app's; a body a session wrote is labelled as
/// that session's words, and shown as plain text.
private struct FactoryRequestCard: View {
    let request: FactoryRequest
    /// Every card's buttons go inert for a moment when any card changes, so
    /// one that moved under the pointer can't take a click meant for another.
    let armingKey: String
    let factory: FactoryModel
    let onAnswered: () async -> Void

    @State private var text = ""
    @State private var busy = false
    @State private var error: String?
    @State private var needsSignature = false

    private var answer: String? {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            VStack(alignment: .leading, spacing: 2) {
                Text(request.title).fontWeight(.medium)
                Text(verbatim: showInvisible(request.sourceTitle)).font(.caption).foregroundStyle(.secondary)
                HiddenWarning(text: request.sourceTitle)
            }
            words(request.body, label: request.bodyLabel)
            words(request.checkerNotes, label: request.notesSpeaker)
            if request.endsOneRepo {
                Text(FactoryRequest.endsOneRepoText).font(.caption).foregroundStyle(.secondary)
            }
            HiddenWarning(text: request.options.map(\.label).joined(separator: "\n"))
            if !request.options.isEmpty {
                FlowLayout(spacing: 8) {
                    ForEach(request.options, id: \.label) { option in
                        Button(showInvisible(option.label) + (option.recommended ? " (recommended)" : "")) { send(option.label) }
                            .tint(option.recommended ? .accentColor : nil)
                            .disabled(busy || (request.needsText(option.label) && answer == nil))
                    }
                }
                .armedAfterAppearing(id: armingKey)
            }
            HStack {
                TextField(request.notePlaceholder, text: $text)
                    .textFieldStyle(.roundedBorder)
                    .accessibilityLabel(request.isQuestion ? "Your answer" : "A note for the session")
                    // An escalation is answered by picking an option; the
                    // server refuses a note with no choice.
                    .onSubmit { if request.isQuestion, answer != nil { send(nil) } }
                if request.isQuestion {
                    Button("Send") { send(nil) }
                        .buttonStyle(.borderedProminent)
                        .disabled(busy || answer == nil)
                        .armedAfterAppearing(id: armingKey)
                }
            }
            if needsSignature {
                Text(FactoryRequest.needsSignatureText).font(.callout)
                Button("Open in Browser") { factory.app.openInBrowser() }
            }
            if let error { Text(error).font(.caption).foregroundStyle(.red).textSelection(.enabled) }
        }
        .headsDownCard(tint: .orange)
    }

    @ViewBuilder private func words(_ text: String?, label: String?) -> some View {
        if let text, !text.isEmpty {
            VStack(alignment: .leading, spacing: 2) {
                if let label { Text(label).font(.caption).foregroundStyle(.secondary) }
                HiddenWarning(text: text)
                Text(verbatim: showInvisible(text)).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    private func send(_ choice: String?) {
        guard !busy else { return }
        busy = true
        error = nil
        needsSignature = false
        Task {
            defer { busy = false }
            do {
                // Read when the user approves, since the setting covers
                // requests that were already waiting.
                if request.approvesPr(choice), request.needsSignature(try await factory.client.repos()) {
                    needsSignature = true
                    return
                }
                try await factory.client.answerFactoryRequest(id: request.id, choice: choice, answer: answer)
                text = ""
                await onAnswered()
            } catch {
                self.error = error.localizedDescription
            }
        }
    }
}
