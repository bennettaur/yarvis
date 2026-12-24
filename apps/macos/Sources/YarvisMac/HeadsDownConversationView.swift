import SwiftUI
import YarvisClient

/// What the user and Yarvis said across the run's passes, with a box to message.
struct HeadsDownConversationView: View {
    let model: HeadsDownModel

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            if let error = model.conversationError { Text(error).font(.caption).foregroundStyle(.red) }
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    if model.conversation?.truncated == true {
                        Text("Only the run's latest passes are shown. Its start is left out.")
                            .font(.caption).foregroundStyle(.secondary)
                    }
                    let entries = model.conversation?.entries(besideLivePass: model.livePassId) ?? []
                    ForEach(entries) { HeadsDownConversationRow(model: model, entry: $0) }
                    if model.working {
                        HeadsDownLivePassView(model: model)
                    } else if entries.isEmpty, model.conversationError == nil {
                        Text(model.conversation == nil ? "Loading…" : "Nothing said yet. Yarvis answers here as it works.")
                            .foregroundStyle(.secondary)
                    }
                }
                .padding(12)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .defaultScrollAnchor(.bottom)
            .frame(height: 480)
            .overlay(RoundedRectangle(cornerRadius: 8).strokeBorder(.quaternary))
            HeadsDownMessageBox(model: model, placeholder: "Reply, or ask it to find something out", showsSent: false)
            Text(headsDownReplyHint(model.conversation)).font(.caption).foregroundStyle(.secondary)
        }
        .task { await model.loadConversation() }
    }
}

private struct HeadsDownConversationRow: View {
    let model: HeadsDownModel
    let entry: HeadsDownConversationEntry

    var body: some View {
        switch entry {
        case .userMessage(let message): userMessage(message)
        case .yarvisMessage(let message): HeadsDownYarvisMessageRow(model: model, message: message)
        case .question(let question): self.question(question)
        case .passEnd(let pass): HeadsDownPassEndRow(pass: pass)
        case .unknown: EmptyView()
        }
    }

    private func userMessage(_ message: HeadsDownMessage) -> some View {
        HStack {
            Spacer(minLength: 80)
            VStack(alignment: .leading, spacing: 2) {
                Text("\(messageAuthor(message)) · \(headsDownDateTime(message.createdAt)) · \(message.seenAt == nil ? "not read yet" : "read")")
                    .font(.caption).foregroundStyle(.secondary)
                Text(message.body).textSelection(.enabled)
            }
            .padding(10)
            .background(Color.indigo.opacity(0.15), in: RoundedRectangle(cornerRadius: 8))
        }
    }

    /// Read-only: a question is answered under Needs you.
    private func question(_ question: HeadsDownQuestion) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text("\(question.kind == "approval" ? "Yarvis asked for approval" : "Yarvis asked") · \(headsDownDateTime(question.createdAt))")
                .font(.caption).foregroundStyle(.secondary)
            MarkdownText(question.question).textSelection(.enabled)
            Text(describeQuestionAnswer(question)).font(.caption)
                .foregroundStyle(question.status == "open" ? Color.orange : Color.secondary)
        }
        .headsDownCard()
    }
}

/// What Yarvis said in a pass, with its tool calls folded to a count and read
/// from the pass when opened.
private struct HeadsDownYarvisMessageRow: View {
    let model: HeadsDownModel
    let message: HeadsDownYarvisMessage
    @State private var open = false
    @State private var calls: [ToolActivity]?
    @State private var error: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("Yarvis · \(headsDownDateTime(message.createdAt))").font(.caption).foregroundStyle(.secondary)
            if message.callCount > 0 {
                Button(action: toggle) {
                    HStack(spacing: 6) {
                        Image(systemName: open ? "chevron.down" : "chevron.right").font(.caption2)
                        Text(describeCalls(message))
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .font(.caption)
                .foregroundStyle(.secondary)
                if open {
                    if let error {
                        Text(error).font(.caption).foregroundStyle(.red)
                    } else if let calls {
                        ForEach(calls) { ToolCard(tool: $0) }
                    } else {
                        Text("Loading…").font(.caption).foregroundStyle(.secondary)
                    }
                }
            }
            if !message.content.isEmpty { MarkdownText(message.content).textSelection(.enabled) }
        }
    }

    private func toggle() {
        open.toggle()
        guard open, calls == nil else { return }
        error = nil
        Task {
            do {
                calls = try await model.passMessages(message.passId).first { $0.id == message.id }?.toolCalls ?? []
            } catch {
                self.error = error.localizedDescription
            }
        }
    }
}

/// Where a pass ended: how long it slept, why it failed, and its notes, folded.
private struct HeadsDownPassEndRow: View {
    let pass: HeadsDownPass

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            if let notes = pass.notes, !notes.isEmpty {
                DisclosureGroup("Notes for the next pass") {
                    MarkdownText(notes).frame(maxWidth: .infinity, alignment: .leading)
                }
            }
            if let error = pass.error { Text("Pass failed: \(error)").foregroundStyle(.red.opacity(0.8)) }
            Text((["Pass ended \(headsDownDateTime(pass.finishedAt ?? pass.startedAt))", describeSleep(pass)])
                .compactMap { $0 }.joined(separator: " · "))
            Divider()
        }
        .font(.caption)
        .foregroundStyle(.secondary)
    }
}
