import AppKit
import SwiftUI
import YarvisClient

/// A user or assistant message. A saved user message can be resent or
/// edited and resent, which drops every reply after it.
struct MessageRow: View {
    let message: ChatMessage
    let thread: ChatThread
    @State private var hovering = false
    @State private var editing: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                Text(chatMessageLabel(role: message.role == "user" ? "You" : "Yarvis", metadata: message.metadata))
                    .font(.caption.bold()).foregroundStyle(.secondary)
                if editing == nil {
                    // Always there for the keyboard and VoiceOver; brighter under the pointer.
                    HStack(spacing: 8) {
                        Button { copyToPasteboard(message.content) } label: { Image(systemName: "doc.on.doc") }
                            .help("Copy")
                        if canRewind {
                            Button("Edit") { editing = message.content }
                            Button("Resend") { thread.rewind(to: message.id, text: message.content) }
                        }
                    }
                    .opacity(hovering ? 1 : 0.35)
                }
            }
            .buttonStyle(.borderless).font(.caption)
            if message.role == "assistant" {
                let tools = message.toolCalls ?? []
                let reasoning = thread.reasoning[message.id]
                if !tools.isEmpty || reasoning != nil {
                    TurnActivity(tools: tools, reasoning: reasoning?.text ?? "", reasoningLive: false,
                                 reasoningSeconds: reasoning?.seconds, folded: true)
                }
                MarkdownText(message.content)
            } else if let text = editing {
                editor(text)
            } else if message.metadata?.isScheduledTask == true {
                ScheduledTaskPrompt(prompt: message.content)
            } else {
                Text(message.content).textSelection(.enabled)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .onHover { hovering = $0 }
        .contextMenu {
            Button("Copy") { copyToPasteboard(message.content) }
            // While editing, Edit would throw the draft away.
            if canRewind, editing == nil {
                Button("Edit") { editing = message.content }
                Button("Resend") { thread.rewind(to: message.id, text: message.content) }
            }
        }
    }

    private var canRewind: Bool { message.role == "user" && isSavedMessage(message) && !thread.busy }

    private func editor(_ text: String) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            TextEditor(text: Binding(get: { editing ?? text }, set: { editing = $0 }))
                .font(.body).frame(minHeight: 60, maxHeight: 200)
                .overlay(RoundedRectangle(cornerRadius: 6).stroke(.quaternary))
            HStack {
                Text("Replies after this message are discarded.").font(.caption).foregroundStyle(.secondary)
                Spacer()
                Button("Cancel") { editing = nil }
                Button("Save & resend") {
                    let edited = editing ?? text
                    editing = nil
                    thread.rewind(to: message.id, text: edited)
                }
                .buttonStyle(.borderedProminent)
                .disabled((editing ?? "").trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || thread.busy)
            }
        }
    }
}

/// A scheduled task's prompt, folded like a tool call. The assistant wrote it
/// for itself, so it never looks like something the user typed.
private struct ScheduledTaskPrompt: View {
    let prompt: String
    @State private var open = false

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Button { open.toggle() } label: {
                HStack(spacing: 6) {
                    Image(systemName: "calendar.badge.clock").foregroundStyle(.secondary)
                    Text(open ? "Hide prompt" : "Show prompt").font(.caption).foregroundStyle(.secondary)
                    Spacer()
                    Image(systemName: open ? "chevron.down" : "chevron.right").font(.caption2).foregroundStyle(.secondary)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            if open {
                ScrollView {
                    Text(verbatim: showInvisible(prompt)).font(.caption.monospaced()).textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                .frame(maxHeight: 256)
            }
        }
        .padding(8)
        .background(.quaternary.opacity(0.3), in: RoundedRectangle(cornerRadius: 6))
    }
}

/// A turn's reasoning and tool calls. A finished turn folds them under one
/// summary line; the live one stays open until its reply starts.
struct TurnActivity: View {
    let tools: [ToolActivity]
    let reasoning: String
    let reasoningLive: Bool
    let reasoningSeconds: Int?
    let folded: Bool
    /// The user's own choice, which wins over `folded` once made.
    @State private var expanded: Bool?

    var body: some View {
        let open = expanded ?? !folded
        VStack(alignment: .leading, spacing: 6) {
            if folded || expanded != nil {
                Button {
                    expanded = !open
                } label: {
                    HStack(spacing: 4) {
                        Image(systemName: open ? "chevron.down" : "chevron.right").font(.caption2)
                        Text(toolActivitySummary(tools, thought: !reasoning.isEmpty)).font(.caption)
                    }
                    .foregroundStyle(.secondary)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }
            if open {
                if !reasoning.isEmpty {
                    ReasoningView(text: reasoning, streaming: reasoningLive, seconds: reasoningSeconds)
                }
                ForEach(tools) { ToolCard(tool: $0) }
            }
        }
    }
}

/// The model's reasoning: open while it streams, folded a second after it
/// stops, then labelled with how long it took.
struct ReasoningView: View {
    let text: String
    let streaming: Bool
    let seconds: Int?
    @State private var open: Bool

    init(text: String, streaming: Bool, seconds: Int?) {
        self.text = text
        self.streaming = streaming
        self.seconds = seconds
        _open = State(initialValue: streaming)
    }

    private var title: String {
        if streaming { return "Thinking…" }
        return seconds.map { "Thought for \($0) second\($0 == 1 ? "" : "s")" } ?? "Thought about it"
    }

    var body: some View {
        DisclosureGroup(isExpanded: $open) {
            ScrollView {
                Text(text).font(.caption.monospaced()).foregroundStyle(.secondary).textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
            .frame(maxHeight: 256)
        } label: {
            HStack(spacing: 6) {
                Image(systemName: "brain").foregroundStyle(.secondary)
                Text(title).font(.caption)
                if streaming { ProgressView().controlSize(.mini) }
            }
        }
        .task(id: streaming) {
            if streaming {
                open = true
            } else {
                try? await Task.sleep(for: .seconds(1))
                if !Task.isCancelled { open = false }
            }
        }
    }
}

/// One tool call: name, server, status, duration, and its arguments and
/// result on demand.
struct ToolCard: View {
    let tool: ToolActivity
    @State private var open = false

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Button { open.toggle() } label: {
                HStack(spacing: 6) {
                    Image(systemName: "wrench.and.screwdriver").foregroundStyle(.secondary)
                    Text(tool.name).font(.caption.monospaced())
                    if let server = tool.server, !server.isEmpty {
                        Text("on \(server)").font(.caption).foregroundStyle(.secondary)
                    }
                    Spacer()
                    if let ms = tool.durationMs {
                        Text(formatToolDuration(ms)).font(.caption2).foregroundStyle(.secondary)
                    }
                    if let flag = pageFlag(tool) { statusLabel(flag, .orange) }
                    badge
                    Image(systemName: open ? "chevron.down" : "chevron.right").font(.caption2).foregroundStyle(.secondary)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            if open {
                Text("Arguments").font(.caption2.bold()).foregroundStyle(.secondary)
                ScrollView {
                    Text(tool.args?.prettyPrinted ?? "{}").font(.caption.monospaced()).textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                .frame(maxHeight: 160)
                if let result = tool.result, !result.isEmpty {
                    Text(tool.status == "error" ? "Error" : "Result").font(.caption2.bold()).foregroundStyle(.secondary)
                    ScrollView {
                        Text(result).font(.caption.monospaced()).textSelection(.enabled)
                            .foregroundStyle(tool.status == "error" ? .red : .primary)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .frame(maxHeight: 160)
                }
            }
        }
        .padding(8)
        .background(.quaternary.opacity(0.3), in: RoundedRectangle(cornerRadius: 6))
    }

    @ViewBuilder private var badge: some View {
        switch tool.status {
        case "ok": statusLabel("Completed", .green)
        case "error": statusLabel("Error", .red)
        case "denied": statusLabel("Denied", .orange)
        default:
            HStack(spacing: 4) {
                ProgressView().controlSize(.mini)
                Text("Running").font(.caption2)
            }
        }
    }

    private func statusLabel(_ text: String, _ color: Color) -> some View {
        Text(text).font(.caption2.bold()).foregroundStyle(color)
            .padding(.horizontal, 5).padding(.vertical, 1)
            .background(color.opacity(0.15), in: Capsule())
    }
}

/// How long a new approval request ignores clicks and keys.
let approvalArmingDelay: Duration = .milliseconds(400)

/// As long as the web's pop-ups that open on their own ignore clicks.
let popupArmingDelay: Duration = .milliseconds(1200)

/// The decision model's verdict on a call waiting for the user.
struct DecisionReviewNote: View {
    let review: DecisionReview

    var body: some View {
        // Verbatim, since the reason is the model's own text.
        Text(verbatim: review.label).font(.callout).foregroundStyle(.secondary)
            .fixedSize(horizontal: false, vertical: true)
    }
}

/// The front of the approval queue. A and D answer it from the keyboard while no text field has focus; the bar is
/// only on screen for the visible tab, so the keys can't answer a hidden one.
struct ToolApprovalBar: View {
    let request: ToolApprovalRequest
    let waitingCount: Int
    /// False for a copy over another page, where A and D mean something else.
    /// Such a copy doesn't offer heads-down consent either, with no chat around
    /// it to judge the tool by.
    var shortcuts = true
    let client: YarvisClient
    /// "Always allow" is being saved, so nothing else can answer the call.
    let saving: Bool
    let answer: (Bool) -> Void
    /// Given whether to allow the tool in heads-down mode too.
    let alwaysAllow: (Bool) -> Void
    @State private var promptTool = PromptToolModel()
    @State private var showArgs = false
    @State private var keys = ApprovalKeys()

    private var hasReason: Bool { !(request.reason ?? "").isEmpty }
    private var armingDelay: Duration { shortcuts ? approvalArmingDelay : popupArmingDelay }

    var body: some View {
        let tool = promptTool.state(for: request.mcpTool, request.contentHash)
        // The tool's details load after the bar and can move or replace what is under the pointer.
        let shown = "\(request.id)\n\(tool.shownDetail)"
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("Approve?").bold()
                ServerText(text: request.name).font(.body.monospaced())
                if let server = request.server, !server.isEmpty {
                    (Text("on ") + ServerText.isolated(server)).foregroundStyle(.secondary)
                }
                if waitingCount > 0 { Text("+\(waitingCount) waiting").font(.caption).foregroundStyle(.secondary) }
            }
            // Deny sits across the bar from the approving buttons, so neither is hit by mistake.
            HStack {
                Button("Deny") { answer(false) }.help(shortcuts ? "Deny (D)" : "Deny")
                Spacer()
                Group {
                    if request.mcpTool != nil, tool.canAllowInChat {
                        Button("Always allow in chat") { alwaysAllow(false) }
                            .help("Approve this call and skip the prompt for this tool on future typed turns (not spoken ones). Heads-down mode still asks.")
                        if shortcuts, tool.canAllowInHeadsDown {
                            Button("Always allow in chat and heads-down") { alwaysAllow(true) }
                                .help("Approve this call, and let both your typed chat turns and heads-down mode call this tool without asking.")
                        }
                    }
                    Button("Approve") { answer(true) }.buttonStyle(.borderedProminent).help(shortcuts ? "Approve (A)" : "Approve")
                }
            }
            .disabled(saving)
            .armedAfterAppearing(id: shown, delay: armingDelay)
            if request.mcpTool != nil {
                PromptToolTags(model: promptTool, state: tool, client: client, armed: !saving)
                    .armedAfterAppearing(id: shown, delay: armingDelay)
            }
            if let workspace = request.workspace {
                (Text("Workspace: ").foregroundStyle(.secondary) + ServerText.isolated(workspace)).font(.callout)
            }
            if request.toolId == "create_specialist" { specialistPreview }
            // A URL is shown in full, since where a call goes is what matters most.
            if let url = request.args?["url"]?.stringValue {
                Text(url).font(.caption.monospaced()).textSelection(.enabled)
            }
            if request.readsBrowser {
                Text("This run may read the pages open in your signed-in Chrome.").font(.callout)
            }
            if hasReason, let reason = request.reason {
                Text("The assistant says: \(reason)").font(.callout).foregroundStyle(.secondary)
            }
            if let review = request.decisionReview { DecisionReviewNote(review: review) }
            // A stated reason is the model's claim, so the arguments it
            // describes stay in view to check it against.
            DisclosureGroup("Arguments", isExpanded: Binding(get: { showArgs || hasReason },
                                                             set: { showArgs = $0 })) {
                ScrollView {
                    Text(request.args?.prettyPrinted ?? "{}").font(.caption.monospaced()).textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                .frame(maxHeight: 160)
            }
        }
        .padding(12)
        .background(.yellow.opacity(0.12))
        .id(request.id)
        .background(WindowReader { keys.window = $0 })
        .onAppear { if shortcuts { keys.install() } }
        .onDisappear { keys.remove() }
        .task(id: PromptToolModel.key(request.mcpTool, request.contentHash)) {
            await promptTool.load(PromptToolModel.key(request.mcpTool, request.contentHash), client: client)
        }
        .task(id: request.id) {
            keys.onKey = answer
            keys.armed = false
            try? await Task.sleep(for: approvalArmingDelay)
            keys.armed = !Task.isCancelled
        }
    }

    /// Everything a new specialist's file would hold, laid out to be read before approving.
    @ViewBuilder private var specialistPreview: some View {
        if request.args?["fromOutsideContent"] == .bool(true) {
            Text("This chat has read text other people wrote. Check that this is something you want.")
                .font(.caption).foregroundStyle(.orange)
        }
        Text("\(request.args?["name"]?.stringValue ?? "") · new specialist").font(.caption.monospaced())
        Text(request.args?["description"]?.stringValue ?? "").font(.caption).foregroundStyle(.secondary)
        Text("Tools: \(specialistTools.isEmpty ? "none" : specialistTools.joined(separator: ", "))").font(.caption)
        ScrollView {
            Text(request.args?["prompt"]?.stringValue ?? "").font(.caption).textSelection(.enabled)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .frame(maxHeight: 240)
    }

    private var specialistTools: [String] {
        guard case .array(let tools)? = request.args?["tools"] else { return [] }
        return tools.compactMap(\.stringValue)
    }
}

/// The A / D key monitor behind `ToolApprovalBar`.
@MainActor
private final class ApprovalKeys {
    var onKey: ((Bool) -> Void)?
    var armed = false
    /// The bar's window. Keys typed in any other, such as the web UI's, are left alone.
    weak var window: NSWindow?
    private var monitor: Any?

    func install() {
        guard monitor == nil else { return }
        monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            MainActor.assumeIsolated { self?.handle(event) ?? false } ? nil : event
        }
    }

    func remove() {
        if let monitor { NSEvent.removeMonitor(monitor) }
        monitor = nil
    }

    /// True when the key answered the request.
    private func handle(_ event: NSEvent) -> Bool {
        guard armed, !event.isARepeat, let window, event.window === window, !QuickSwitchKeys.areActive(in: window),
              event.modifierFlags.intersection([.command, .control, .option]).isEmpty,
              !(event.window?.firstResponder is NSText) else { return false }
        switch event.charactersIgnoringModifiers?.lowercased() {
        case "a": onKey?(true)
        case "d": onKey?(false)
        default: return false
        }
        return true
    }
}

/// Hands its view's window to `found` once it's in one.
struct WindowReader: NSViewRepresentable {
    let found: (NSWindow?) -> Void

    func makeNSView(context: Context) -> NSView {
        let view = NSView()
        DispatchQueue.main.async { [weak view] in found(view?.window) }
        return view
    }

    func updateNSView(_ view: NSView, context: Context) {
        DispatchQueue.main.async { [weak view] in found(view?.window) }
    }
}

extension View {
    /// Disables approve and deny buttons for a moment after a new request
    /// takes their place, so a double click or a key press meant for the
    /// last one can't answer one the user never saw.
    func armedAfterAppearing(id: String, delay: Duration = approvalArmingDelay) -> some View {
        modifier(ArmedAfterAppearing(id: id, delay: delay))
    }
}

/// Tells its content whether what it shows has stayed the same for `delay`, so
/// a click aimed at something else can't answer what took its place. The content
/// disables its own buttons, since disabling a whole card would drop the focus
/// from an answer being typed in it.
struct ArmedWhileUnchanged<Shown: Equatable & Sendable, Content: View>: View {
    let shown: Shown
    var delay: Duration = approvalArmingDelay
    @ViewBuilder let content: (Bool) -> Content
    @State private var armedFor: Shown?

    var body: some View {
        // The comparison disarms in the same frame as a change. The reset in the
        // task makes content that changes away and back wait again.
        content(armedFor == shown)
            .task(id: shown) {
                armedFor = nil
                try? await Task.sleep(for: delay)
                if !Task.isCancelled { armedFor = shown }
            }
    }
}

private struct ArmedAfterAppearing: ViewModifier {
    let id: String
    let delay: Duration
    /// The id the wait ended for, so a new one is disabled from its first frame.
    @State private var armedId: String?

    func body(content: Content) -> some View {
        content
            .disabled(armedId != id)
            .task(id: id) {
                armedId = nil
                try? await Task.sleep(for: delay)
                // A cancelled wait belongs to an earlier id.
                if !Task.isCancelled { armedId = id }
            }
    }
}
