import SwiftUI
import YarvisClient

/// How long an answer sheet ignores clicks and keys after it shows a prompt,
/// so a click or a Return meant for whatever was under it can't answer it.
/// The sheet can open, or move to the next set, without the user clicking it.
private let answerSheetArmingDelay: Duration = .seconds(1)

/// How often a card re-reads its session's prompts, so one answered in the terminal drops out.
private let cardRefreshInterval: Duration = .seconds(2)

/// What an answer view tells the page when it is a card on one that holds
/// several, instead of a sheet.
struct AnswerCardActions {
    /// The user put it away.
    let close: () -> Void
    /// It loaded and found nothing left to answer.
    let nothingWaiting: () -> Void
    let answered: () -> Void
    /// True as an answer is sent and false once it is delivered, so the card
    /// stays up to say that one wasn't.
    let sending: (Bool) -> Void
}

/// Answers a question or a permission prompt behind an attention item. A
/// session's `ask_user` questions are walked one set at a time, oldest first,
/// as the web's question dialog does.
struct AnswerSheet: View {
    let model: AttentionModel
    let item: AttentionItem
    /// Nil when shown as a sheet.
    var card: AnswerCardActions?
    @Environment(AppModel.self) private var app
    @State private var questions: [AgentQuestion] = []
    @State private var permission: PermissionRequest?
    /// How many prompts the session has waiting. Only a card, which moves on to the next, counts them.
    @State private var permissionCount = 0
    /// Bumped as an answer is sent, so a read from before it can't bring the answered prompt back.
    @State private var answers = 0
    @State private var loaded = false
    @State private var loadFailed = false
    @State private var busy = false
    @State private var error: String?
    @State private var drafts: [Int: QuestionDraft] = [:]
    @State private var denyMessage = ""

    private var current: AgentQuestion? { questions.first }
    private var askedQuestions: [QuestionItem]? { permission?.askedQuestions }
    /// Changes whenever a different prompt is on screen, which re-arms the sheet.
    private var armingKey: String { current?.id ?? permission?.id ?? "" }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            header.padding()
            Divider()
            FittedScrollView(maxHeight: sheetBodyMaxHeight(), shrinks: card != nil) {
                VStack(alignment: .leading, spacing: 14) { content }
                    .padding(20)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    // The body too, as the web marks it inert: a stray click
                    // shouldn't tick an option the user never read.
                    .armedAfterAppearing(id: armingKey, delay: answerSheetArmingDelay)
            }
            Divider()
            footer.padding()
        }
        .frame(width: card == nil ? 560 : nil)
        .task {
            await load()
            while card != nil, !Task.isCancelled {
                try? await Task.sleep(for: cardRefreshInterval)
                if !Task.isCancelled, !busy { await refreshCard() }
            }
        }
    }

    private var header: some View {
        HStack(alignment: .top) {
            VStack(alignment: .leading, spacing: 2) {
                if permission != nil {
                    Text(askedQuestions != nil ? "QUESTION" : "PERMISSION NEEDED")
                        .font(.caption.weight(.semibold))
                        .foregroundStyle(askedQuestions != nil ? Color.accentColor : .orange)
                }
                Text(permission?.workspaceName ?? item.title).font(.headline).lineLimit(2)
                if let task = current?.context.task {
                    // Capped: the header sits outside the scrolling body, so a
                    // long task would push the buttons off screen.
                    Text(task).font(.callout).foregroundStyle(.secondary).lineLimit(3).help(task)
                }
            }
            Spacer()
            if permissionCount > 1 {
                Text("+\(permissionCount - 1) waiting").font(.caption).foregroundStyle(.secondary)
            }
            if questions.count > 1 {
                Text("\(questions.count) waiting").font(.caption).foregroundStyle(.secondary)
            }
            Button { if let card { card.close() } else { model.answering = nil } } label: { Image(systemName: "xmark") }
                .buttonStyle(.borderless)
                // With several cards up, Escape would close whichever came first.
                .keyboardShortcut(card == nil ? .cancelAction : nil)
                .accessibilityLabel("Close")
                .help(card == nil ? "Close" : "Hide; it stays in the attention bar")
        }
    }

    @ViewBuilder private var content: some View {
        if !loaded {
            ProgressView()
        } else if let permission {
            if let asked = askedQuestions {
                SecretsWarning(asker: "Claude")
                QuestionList(questions: asked, drafts: $drafts)
            } else {
                PermissionDetails(request: permission)
            }
        } else if let current {
            if let reason = current.context.reason {
                Text(reason).font(.callout).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            SecretsWarning(asker: "The agent")
            QuestionList(questions: current.questions, drafts: $drafts)
        } else if item.isHookPermission {
            Text("This session isn't waiting on Yarvis any more. It was answered, or Yarvis handed the prompt back to Claude Code in the terminal. Open the session to see where it is.")
                .foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
        } else {
            Text("This question has already been answered.").foregroundStyle(.secondary)
        }
        if let error { Text(error).foregroundStyle(.red).textSelection(.enabled) }
    }

    @ViewBuilder private var footer: some View {
        VStack(alignment: .leading, spacing: 10) {
            if let permission {
                TextField(askedQuestions != nil ? "Skip, and tell Claude what to do instead…"
                                                : "No, and tell Claude what to do instead…",
                          text: $denyMessage)
                    .accessibilityLabel("Tell Claude what to do instead")
                    .disabled(busy)
                    .armedAfterAppearing(id: armingKey, delay: answerSheetArmingDelay)
            }
            HStack {
                if let permission, askedQuestions == nil {
                    // Deny sits at the left edge, apart from Approve.
                    Button("Deny") { answer(permission, .deny(message: denyMessage)) }
                        .disabled(busy)
                        .armedAfterAppearing(id: armingKey, delay: answerSheetArmingDelay)
                }
                Button("Go to session") { model.goToSession(item) }
                    .help("Open the terminal this session runs in, without answering.")
                Spacer()
                actions
                    .disabled(busy)
                    .armedAfterAppearing(id: armingKey, delay: answerSheetArmingDelay)
            }
        }
    }

    @ViewBuilder private var actions: some View {
        if let permission {
            Button("Answer in terminal") { answer(permission, .terminal) }
                .help("Show this prompt in the terminal instead, with all of Claude Code's options.")
            if let asked = askedQuestions {
                Button("Skip") { answer(permission, .deny(message: denyMessage)) }
                Button("Send answers") {
                    answer(permission, .answer(QuestionDraft.answersByQuestion(asked, drafts)))
                }
                .buttonStyle(.borderedProminent)
                .disabled(!QuestionDraft.allAnswered(drafts, count: asked.count))
            } else {
                Button("Approve") { answer(permission, .allow) }.buttonStyle(.borderedProminent)
            }
        } else if let current {
            Button("Skip") { reply { client in try await client.declineQuestion(id: current.id) } }
                .help("Tell the agent you won't answer, so it carries on without you")
            Button("Send answers") {
                let answers = current.questions.indices.map { (drafts[$0] ?? QuestionDraft()).answer }
                reply { client in try await client.answerQuestion(id: current.id, answers) }
            }
            .buttonStyle(.borderedProminent)
            .disabled(!QuestionDraft.allAnswered(drafts, count: current.questions.count))
        }
    }

    private func finish() {
        model.markAnswered(item)
        card?.answered()
    }

    struct Gone: LocalizedError {
        var errorDescription: String? { "It stopped waiting: answered in the terminal, or timed out." }
    }

    private func load() async {
        guard let client = app.client else { return }
        do {
            if item.isHookPermission, card != nil {
                showNext(try await client.permissionRequests(sessionKey: item.sessionKey))
            } else if item.isHookPermission {
                // Only the prompt this item names: a session can have several
                // waiting, and Approve must answer the one the user opened.
                let requestId = item.payload?["requestId"]?.stringValue
                let all = try await client.permissionRequests(sessionKey: item.sessionKey)
                permission = all.first { $0.id == requestId }
            } else {
                show(try await client.questions(for: item))
            }
        } catch {
            self.error = error.localizedDescription
            loadFailed = true
        }
        loaded = true
        closeCardIfDone()
    }

    /// An error keeps the card, so an answer that came too late isn't mistaken for one that was delivered.
    private func closeCardIfDone() {
        if error == nil, permission == nil, questions.isEmpty { card?.nothingWaiting() }
    }

    /// Follows what the session has waiting, so closing the card never hides a prompt it didn't show.
    private func refreshCard() async {
        guard let client = app.client else { return }
        let sent = answers
        do {
            if item.isHookPermission {
                let waiting = try await client.permissionRequests(sessionKey: item.sessionKey)
                guard sent == answers else { return }
                showNext(waiting)
            } else {
                let waiting = try await client.questions(for: item)
                guard sent == answers else { return }
                show(waiting)
            }
            if loadFailed { (loadFailed, error) = (false, nil) }
            closeCardIfDone()
        } catch {
            // Tried again next time.
        }
    }

    /// Keeps the prompt on screen while it still waits, or moves on to the oldest.
    private func showNext(_ waiting: [PermissionRequest]) {
        permissionCount = waiting.count
        guard !waiting.contains(where: { $0.id == permission?.id }) else { return }
        permission = waiting.first
        drafts = [:]
        denyMessage = ""
    }

    /// Shows what the session has waiting now. Drafts reset only when the set
    /// on screen changes, so a failed send keeps what the user typed.
    private func show(_ waiting: [AgentQuestion]) {
        if waiting.first?.id != questions.first?.id { drafts = [:] }
        questions = waiting
    }

    private func answer(_ request: PermissionRequest, _ decision: PermissionDecision) {
        guard let client = app.client else { return }
        busy = true
        error = nil
        answers += 1
        card?.sending(true)
        Task {
            defer { busy = false }
            do {
                try await app.withFreshCode {
                    if try await !client.answerPermission(id: request.id, decision) { throw Gone() }
                }
                card?.sending(false)
                if card != nil, decision != .terminal,
                   let waiting = try? await client.permissionRequests(sessionKey: item.sessionKey), !waiting.isEmpty {
                    showNext(waiting)
                    return
                }
                finish()
            } catch is Gone where decision == .terminal {
                // Timed out, so the prompt is in the terminal anyway.
            } catch {
                self.error = error.localizedDescription
                return
            }
            // The user asked for the terminal, so take them to it.
            if decision == .terminal { model.goToSession(item) }
        }
    }

    /// Sends a reply to the question set on screen, then reloads the session's
    /// questions: that picks up a set asked while the sheet was open, and the
    /// sheet closes once nothing is left.
    private func reply(_ send: @escaping @Sendable (YarvisClient) async throws -> Void) {
        // Signed out while the sheet was open: there's nothing to answer with.
        guard let client = app.client, let sentId = current?.id else { return }
        busy = true
        error = nil
        answers += 1
        card?.sending(true)
        Task {
            defer { busy = false }
            do {
                try await app.withFreshCode { try await send(client) }
                card?.sending(false)
            } catch {
                self.error = error.localizedDescription
                return
            }
            do {
                let remaining = try await client.questions(for: item)
                if remaining.isEmpty { finish() } else { show(remaining) }
            } catch {
                // The reply went through, so don't leave the answered set up to send again.
                show(questions.filter { $0.id != sentId })
                if questions.isEmpty { finish() }
                self.error = error.localizedDescription
            }
        }
    }
}

private extension PermissionRequest {
    /// Claude Code's AskUserQuestion arrives as a permission prompt whose
    /// input holds the questions.
    var askedQuestions: [QuestionItem]? {
        guard toolName == "AskUserQuestion", let raw = toolInput["questions"],
              let data = try? JSONEncoder().encode(raw) else { return nil }
        return try? JSONDecoder().decode([QuestionItem].self, from: data)
    }
}

/// The web's reminder that answers go back to a model.
private struct SecretsWarning: View {
    /// Who wrote the questions: "Claude" or "The agent".
    let asker: String

    var body: some View {
        Text("\(asker) wrote these questions, and your answers go back to it. Don't type passwords, tokens or other secrets.")
            .font(.caption)
            .fixedSize(horizontal: false, vertical: true)
            .padding(8)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(.orange.opacity(0.12), in: RoundedRectangle(cornerRadius: 6))
            .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(.orange.opacity(0.4)))
    }
}

/// A tool call waiting for approval: the tool, its input and where it runs.
private struct PermissionDetails: View {
    let request: PermissionRequest

    var body: some View {
        Text("\(request.toolName) wants to run:").bold()
        Text(request.toolInput.prettyPrinted).font(.caption.monospaced()).textSelection(.enabled)
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: .infinity, alignment: .leading)
        if let purpose = request.purpose {
            Text("Claude says it's for: \(purpose)").font(.caption).foregroundStyle(.secondary)
        }
        if let cwd = request.cwd { Text("in \(cwd)").font(.caption).foregroundStyle(.secondary) }
    }
}

private struct QuestionList: View {
    let questions: [QuestionItem]
    @Binding var drafts: [Int: QuestionDraft]

    var body: some View {
        // Questions in a set are fixed once asked, so the index is stable.
        ForEach(Array(questions.enumerated()), id: \.offset) { i, q in
            QuestionFields(item: q, draft: Binding(get: { drafts[i] ?? QuestionDraft() }, set: { drafts[i] = $0 }))
        }
    }
}

private struct QuestionFields: View {
    let item: QuestionItem
    @Binding var draft: QuestionDraft

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let header = item.header { Text(header).font(.caption).foregroundStyle(.secondary) }
            Text(item.question).bold().fixedSize(horizontal: false, vertical: true)
            ForEach(item.options ?? [], id: \.label) { option in
                Toggle(isOn: Binding(
                    get: { draft.selected.contains(option.label) },
                    set: { on in
                        if item.multiSelect == true {
                            if on { draft.selected.insert(option.label) } else { draft.selected.remove(option.label) }
                        } else {
                            draft.selected = on ? [option.label] : []
                        }
                    })) {
                    VStack(alignment: .leading) {
                        Text(option.label).fixedSize(horizontal: false, vertical: true)
                        if let d = option.description {
                            Text(d).font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                        }
                    }
                }
                .toggleStyle(.checkbox)
            }
            TextField((item.options ?? []).isEmpty ? "Your answer" : "Add a note (optional)",
                      text: $draft.text, axis: .vertical)
                .lineLimit(1...4)
        }
    }
}
