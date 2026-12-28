import SwiftUI
import YarvisClient

/// The open requests: a session's question, an escalation, or a gate where the
/// user approves the plan or the merged work.
struct FactoryRequestList: View {
    let requests: [FactoryRequest]
    let factory: FactoryModel
    /// False for a moment after anything the page's cards show or sit under
    /// changes, so none can take a click meant for what was there before.
    let armed: Bool
    /// By request id, and kept by the page, since an outcome moves the cards below it.
    @Binding var outcomes: [String: FactoryCardOutcome]
    /// Set where the user can go through the requests one at a time, with
    /// `requests` then holding only the one they have come to.
    var walk: Binding<FactoryRequestWalk?>?
    /// How many requests are open, when `requests` holds only one of them.
    var total: Int?
    let onAnswered: () async -> Void

    var body: some View {
        if !requests.isEmpty {
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 10) {
                    Text("Waiting on you (\(total ?? requests.count))").font(.headline)
                    if let walk { walkButtons(walk) }
                }
                ForEach(requests) { request in
                    FactoryRequestCard(request: request, factory: factory, armed: armed, outcome: $outcomes[request.id],
                                       onAnswered: onAnswered)
                }
            }
        }
    }

    @ViewBuilder private func walkButtons(_ walk: Binding<FactoryRequestWalk?>) -> some View {
        Group {
            if let now = walk.wrappedValue, let current = now.current(in: factory.requests) {
                Button("Skip") { walk.wrappedValue = now.skipping(current, in: factory.requests) }
                Button("Show all") { walk.wrappedValue = nil }
            } else if factory.requests.count > 1 {
                Button("Work through what's on me") {
                    walk.wrappedValue = FactoryRequestWalk().following(factory.requests)
                }
            }
        }
        .controlSize(.small)
    }
}

/// One request. The title is the app's; a body a session wrote is labelled as
/// that session's words, and shown as plain text.
private struct FactoryRequestCard: View {
    let request: FactoryRequest
    let factory: FactoryModel
    let armed: Bool
    @Binding var outcome: FactoryCardOutcome?
    let onAnswered: () async -> Void

    @State private var text = ""
    @State private var busy = false

    private var waiting: Bool { !armed || busy }

    private var answer: String? {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            VStack(alignment: .leading, spacing: 2) {
                Text(request.title).fontWeight(.medium)
                Text(verbatim: showInvisible(request.sourceTitle)).font(.caption).foregroundStyle(.secondary)
                HiddenWarning(subject: "The ticket's title", text: request.sourceTitle)
                if let holdsUp = request.holdsUpText { Text(holdsUp).font(.caption).foregroundStyle(.orange) }
            }
            words(request.body, label: request.bodyLabel)
            words(request.checkerNotes, label: request.notesSpeaker)
            if request.endsOneTicket {
                Text(FactoryRequest.endsOneTicketText).font(.caption).foregroundStyle(.secondary)
            }
            HiddenWarning(subject: "The text on the buttons below",
                          text: request.options.map(\.label).joined(separator: "\n"))
            if !request.options.isEmpty {
                FlowLayout(spacing: 8) {
                    ForEach(request.options, id: \.label) { option in
                        Button(showInvisible(option.label) + (option.recommended ? " (recommended)" : "")) { send(option.label) }
                            .tint(option.recommended ? .accentColor : nil)
                            .disabled(waiting || (request.needsText(option.label) && answer == nil))
                    }
                }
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
                        .disabled(waiting || answer == nil)
                }
            }
            switch outcome {
            case .needsSignature:
                Text(FactoryRequest.needsSignatureText).font(.callout)
                Button("Open in Browser") { factory.app.openInBrowser() }
            case .failed(let error):
                Text(error).font(.caption).foregroundStyle(.red).textSelection(.enabled)
            case nil:
                EmptyView()
            }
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
        // Return in the answer field comes here without passing a disabled button.
        guard !waiting else { return }
        busy = true
        outcome = nil
        let answer = answer
        Task {
            defer { busy = false }
            do {
                outcome = try await factory.client.answer(request, choice: choice, text: answer)
                guard outcome == nil else { return }
                text = ""
                await onAnswered()
            } catch {
                outcome = .failed(error.localizedDescription)
            }
        }
    }
}
