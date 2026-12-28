import SwiftUI
import YarvisClient

/// What agents are waiting on the user for, as cards over the Agent Field:
/// their questions, permission prompts, heads-down mode's questions and
/// approvals, and tool calls from the Chat page's tabs. Each card is the view
/// that answers it elsewhere, restyled. Hiding one leaves its item in the bell.
struct FieldPromptsView: View {
    /// Gives the keyboard back to the field, so its keys work again.
    let returnFocus: () -> Void
    @Environment(AppModel.self) private var app
    @State private var hidden: Set<String> = []
    /// Items with an answer on its way. A card stays up even if its item is resolved
    /// meanwhile, or an answer that came too late would look accepted.
    @State private var sending: [String: AttentionItem] = [:]
    @State private var slots: [String: FieldPromptSlot] = [:]
    /// Every prompt that has had a place. One that loses it when the window
    /// shrinks keeps its view, so an answer being typed isn't lost.
    @State private var placed: Set<String> = []

    private enum Prompt: Identifiable {
        case chat(tabId: String, ChatThread)
        case item(AttentionItem)

        var id: String {
            switch self {
            case .chat(let tabId, _): return "chat:\(tabId)"
            case .item(let item): return item.id
            }
        }
    }

    private struct LayoutInput: Equatable {
        var keys: [String]
        var size: CGSize
    }

    private var prompts: [Prompt] {
        let chats: [Prompt] = (app.chat?.tabs.tabs ?? []).compactMap { tab in
            guard let thread = app.chat?.thread(tab.id), thread.awaitingApproval else { return nil }
            return .chat(tabId: tab.id, thread)
        }
        let pending = app.attention?.items ?? []
        let held = sending.values.filter { item in !pending.contains { $0.id == item.id } }
        let items = fieldPromptItems(pending + held, hidden: hidden,
                                     answeringId: app.attention?.answering?.id,
                                     headsDownOpen: app.headsDown?.questionFlow != nil)
        return chats + items.map(Prompt.item)
    }

    private var covered: Bool {
        app.attention?.answering != nil || app.headsDown?.popup != nil || app.codeRequest != nil
            || app.alarmTakeoverShowing || app.quickSwitch != nil
    }

    var body: some View {
        let prompts = prompts
        let waiting = prompts.count { slots[$0.id] == nil }
        GeometryReader { geo in
            ZStack(alignment: .topLeading) {
                if waiting > 0 {
                    Text(slots.isEmpty ? "\(waiting) waiting in the attention bar" : "+\(waiting) more waiting on you")
                        .font(.system(size: 11, design: .monospaced))
                        .textCase(.uppercase)
                        .frame(maxWidth: .infinity)
                        .padding(.top, 12)
                        .allowsHitTesting(false)
                }
                ForEach(prompts.filter { slots[$0.id] != nil || placed.contains($0.id) }) { prompt in
                    card(prompt, slot: slots[prompt.id])
                }
            }
            .onChange(of: LayoutInput(keys: prompts.map(\.id), size: geo.size), initial: true) { _, input in
                slots = layoutFieldPrompts(keys: input.keys, previous: slots,
                                           width: input.size.width, height: input.size.height)
                placed = placed.union(slots.keys).intersection(input.keys)
            }
        }
        .environment(\.colorScheme, .dark)
        .fontDesign(.monospaced)
        .tint(Color(fieldHex: 0xc41625))
    }

    /// A nil slot keeps the card's view, and any answer typed in it, out of sight until there is room.
    private func card(_ prompt: Prompt, slot: FieldPromptSlot?) -> some View {
        content(prompt)
            .frame(maxWidth: .infinity, alignment: .leading)
            // Solid, so the text stays readable while the field flashes behind it.
            .background(.black)
            .overlay(Rectangle().strokeBorder(Color(fieldHex: 0xff2a3a), lineWidth: 2).allowsHitTesting(false))
            .padding(4)
            .background(Color(fieldHex: 0x7a0f18))
            // Keyed on the place too, so a card that moves under the pointer waits again.
            .armedAfterAppearing(id: "\(slot?.x ?? -1),\(slot?.y ?? -1),\(covered)", delay: popupArmingDelay)
            .disabled(slot == nil)
            .frame(width: slot?.width ?? 0)
            .frame(maxHeight: slot?.height ?? 0, alignment: .top)
            .offset(x: slot?.x ?? 0, y: slot?.y ?? 0)
            .opacity(slot == nil ? 0 : 1)
            .allowsHitTesting(slot != nil)
            .accessibilityHidden(slot == nil)
    }

    @ViewBuilder private func content(_ prompt: Prompt) -> some View {
        switch prompt {
        case .chat(_, let thread):
            if let front = thread.approvals.first {
                FittedScrollView(maxHeight: .infinity, shrinks: true) {
                    VStack(alignment: .leading, spacing: 0) {
                        Text("Chat is waiting on you").font(.caption).foregroundStyle(.secondary).padding([.top, .horizontal], 12)
                        ToolApprovalBar(request: front, waitingCount: thread.approvals.count - 1, shortcuts: false,
                                        client: thread.client, saving: thread.remembering.contains(front.id),
                                        answer: { thread.answer(front, approved: $0); returnFocus() },
                                        alwaysAllow: { thread.alwaysAllow(front, headsDownToo: $0); returnFocus() })
                    }
                }
            }
        case .item(let item):
            let answerCard = AnswerCardActions(
                close: {
                    sending[item.id] = nil
                    hidden.insert(item.fieldPromptVersion)
                    returnFocus()
                },
                nothingWaiting: { hidden.insert(item.fieldPromptVersion) },
                answered: returnFocus,
                sending: { sending[item.id] = $0 ? item : nil })
            Group {
                if item.isHeadsDown {
                    if let headsDown = app.headsDown {
                        HeadsDownFieldCard(model: headsDown, item: item, card: answerCard)
                    }
                } else if let attention = app.attention {
                    AnswerSheet(model: attention, item: item, card: answerCard)
                }
            }
            .onExitCommand(perform: answerCard.close)
        }
    }
}

/// One heads-down question or approval. Unlike the dialog opened from the bell
/// it stays on its own question, since the others have their own cards.
private struct HeadsDownFieldCard: View {
    let model: HeadsDownModel
    let item: AttentionItem
    let card: AnswerCardActions
    @Environment(AppModel.self) private var app
    @State private var question: HeadsDownQuestion?
    @State private var error: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text("Heads down").font(.headline)
                Spacer()
                Button(action: card.close) { Image(systemName: "xmark") }
                    .buttonStyle(.borderless)
                    .accessibilityLabel("Close")
                    .help("Hide; it stays in the attention bar")
            }
            .padding(12)
            Divider()
            FittedScrollView(maxHeight: .infinity, shrinks: true) {
                VStack(alignment: .leading, spacing: 12) {
                    if let error { Text(error).font(.caption).foregroundStyle(.red) }
                    if let question {
                        ArmedWhileUnchanged(
                            shown: QuestionPromptShown(question: question, error: error, cardError: model.cardDetails[question.id],
                                                       workspaceNames: model.workspaceNames),
                            delay: popupArmingDelay) { armed in
                            HeadsDownQuestionCard(model: model, question: question, armed: armed,
                                                  onSending: { card.sending(true) }) { allowError in
                                if let allowError {
                                    // Still held as sending, so the card stays up to say it until it's closed.
                                    error = allowError.message
                                    self.question = nil
                                } else {
                                    card.sending(false)
                                }
                                app.attention?.markAnswered(item)
                                card.answered()
                            }
                        }
                        // The question can load long after the card itself began to accept clicks.
                        .armedAfterAppearing(id: question.id, delay: popupArmingDelay)
                    } else if error == nil {
                        ProgressView().controlSize(.small)
                    }
                }
                .padding(12)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            Divider()
            Button("Open Heads down") { app.section = .headsDown }.buttonStyle(.link).padding(12)
        }
        .environment(\.workspaceNames, model.workspaceNames)
        .environment(\.openURL, OpenURLAction { url in
            MainActor.assumeIsolated { model.openLink(url) }
            return .handled
        })
        .task {
            let id = headsDownQuestionId(item)
            while question == nil, !Task.isCancelled {
                do {
                    question = try await model.client.headsDownQuestions().first { $0.id == id }
                    error = nil
                    if question == nil { return card.nothingWaiting() }
                } catch {
                    self.error = error.localizedDescription
                    try? await Task.sleep(for: .seconds(2))
                }
            }
        }
    }
}
