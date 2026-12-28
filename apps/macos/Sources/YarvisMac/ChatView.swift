import AppKit
import SwiftUI
import YarvisClient

/// The Chat page: the "Chats" history, a strip of tabs, the front tab's
/// thread and an optional artifact pane.
struct ChatView: View {
    @Bindable var chat: ChatModel
    @State private var shortcuts = ChatShortcuts()

    var body: some View {
        HSplitView {
            if chat.historyOpen {
                ChatHistory(chat: chat).frame(minWidth: 180, idealWidth: 256, maxWidth: 480)
            }
            VStack(spacing: 0) {
                ChatTabStrip(chat: chat)
                Divider()
                if let thread = chat.activeThread {
                    ChatPanel(thread: thread, chat: chat).id(thread.id)
                } else {
                    Spacer()
                }
            }
            .frame(minWidth: 420)
            if let pane = chat.artifact {
                ChatArtifactPane(pane: pane, chat: chat)
            }
        }
        .environment(\.chatLinkRouter, ChatLinkRouter { chat.follow($0) })
        .environment(\.workspaceNames, chat.workspaceNames)
        .background(WindowReader { shortcuts.window = $0 })
        .onAppear {
            chat.becameVisible()
            chat.mcp.startPolling()
            shortcuts.install(chat)
        }
        .onDisappear {
            chat.mcp.stopPolling()
            shortcuts.remove()
        }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            chat.becameVisible()
        }
    }
}

/// The Chat page's keys, live only while the page is on screen and only in
/// its own window: Cmd-T new tab, Cmd-W close tab, Ctrl-Tab and
/// Ctrl-Shift-Tab to switch tabs, Cmd-L to jump to the composer.
@MainActor
private final class ChatShortcuts {
    weak var window: NSWindow?
    private var monitor: Any?

    func install(_ chat: ChatModel) {
        guard monitor == nil else { return }
        monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self, weak chat] event in
            MainActor.assumeIsolated {
                guard let self, let chat else { return false }
                return self.handle(event, chat)
            } ? nil : event
        }
    }

    func remove() {
        if let monitor { NSEvent.removeMonitor(monitor) }
        monitor = nil
    }

    /// True when the key was one of the page's.
    private func handle(_ event: NSEvent, _ chat: ChatModel) -> Bool {
        // A sheet over the window gets its own keys. An open menu takes key
        // events before any local monitor sees them, so it needs no check.
        guard let window, event.window === window, window.attachedSheet == nil else { return false }
        let mods = event.modifierFlags.intersection([.command, .control, .option, .shift])
        // The Tab key's virtual key code (`kVK_Tab`); with Shift its characters change, so the code is matched.
        let tabKey: UInt16 = 48
        if event.keyCode == tabKey, mods == .control || mods == [.control, .shift] {
            chat.cycleTab(by: mods.contains(.shift) ? -1 : 1)
            return true
        }
        guard mods == .command else { return false }
        switch event.charactersIgnoringModifiers?.lowercased() {
        case "t": chat.newTab()
        // Closes the tab, never the window: closing the last tab leaves an empty one, as on the web.
        case "w": chat.close(chat.tabs.activeId)
        case "l": chat.focusComposer()
        default: return false
        }
        return true
    }
}

/// Every chat, newest first, with a search over their titles. Ones open in
/// a tab read brighter, and the front tab's is highlighted.
private struct ChatHistory: View {
    @Bindable var chat: ChatModel
    @State private var query = ""
    @State private var olderOpen = false
    @State private var deleting: ChatSession?

    var body: some View {
        let shown = filterChatSessions(chat.sessions, query: query)
        // A search lists every match, since one hidden in a closed section reads as no match.
        let searching = !query.trimmingCharacters(in: .whitespaces).isEmpty
        let (recent, older) = searching ? (shown, []) : splitChatSessionsByAge(shown)
        VStack(alignment: .leading, spacing: 0) {
            HStack {
                Text("Chats").font(.headline)
                Spacer()
                Button { chat.historyOpen = false } label: { Image(systemName: "sidebar.left") }
                    .buttonStyle(.borderless).help("Hide chat history")
            }
            .padding(10)
            TextField("Search chats", text: $query)
                .textFieldStyle(.roundedBorder)
                .padding(.horizontal, 10).padding(.bottom, 6)
            if let error = chat.sessionsError {
                Text(error).font(.caption).foregroundStyle(.red).textSelection(.enabled).padding(.horizontal, 10)
            }
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 1) {
                    ForEach(recent) { row($0) }
                    if !older.isEmpty {
                        olderHeader(count: older.count)
                        if olderOpen { ForEach(older) { row($0) } }
                    }
                }
                .padding(.horizontal, 6)
                if shown.isEmpty, !chat.sessions.isEmpty {
                    Text("No chats match.").font(.callout).foregroundStyle(.secondary).padding(10)
                }
            }
        }
        .confirmationDialog(
            "Delete “\(deleting?.title ?? "Untitled chat")”?",
            isPresented: Binding(get: { deleting != nil }, set: { if !$0 { deleting = nil } }),
            presenting: deleting
        ) { session in
            Button("Delete", role: .destructive) { chat.delete(session) }
            Button("Cancel", role: .cancel) { deleting = nil }
        } message: { _ in
            Text("Deletes the chat and its messages for good. Anything Yarvis scheduled to do in this chat "
                + "is cancelled. Tasks, artifacts and memories made in it are kept.")
        }
        .alert("Couldn't delete the chat",
               isPresented: Binding(get: { chat.deleteError != nil }, set: { if !$0 { chat.deleteError = nil } })) {
            Button("OK") { chat.deleteError = nil }
        } message: {
            Text(chat.deleteError ?? "")
        }
    }

    private func olderHeader(count: Int) -> some View {
        Button { olderOpen.toggle() } label: {
            HStack(spacing: 4) {
                Image(systemName: olderOpen ? "chevron.down" : "chevron.right").font(.caption2)
                Text("Older (\(count))").font(.caption)
            }
            .foregroundStyle(.secondary)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 8).padding(.vertical, 5)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help("Chats with no activity for two weeks")
        .accessibilityValue(olderOpen ? "Expanded" : "Collapsed")
    }

    private func row(_ s: ChatSession) -> some View {
        let title = s.title ?? "Untitled chat"
        let active = chat.activeThread?.sessionId == s.id
        let openTab = chat.tabId(showing: s.id)
        return Button { chat.openSession(s.id) } label: {
            Text(title).lineLimit(1).truncationMode(.tail)
                .foregroundStyle(active || openTab != nil ? .primary : .secondary)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 8).padding(.vertical, 5)
                .background(active ? Color.accentColor.opacity(0.18) : .clear, in: RoundedRectangle(cornerRadius: 5))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .help(title)
        .contextMenu {
            Button("Open") { chat.openSession(s.id) }
            if let openTab {
                Button("Close Tab") { chat.close(openTab) }
            }
            Divider()
            Button("Copy Title") { copyToPasteboard(title) }
            Divider()
            Button("Delete…", role: .destructive) { deleting = s }
        }
    }
}

/// Marks a drag as one of this strip's tabs. The drop target accepts any
/// string, so text dragged in from elsewhere is told apart by it.
private let chatTabDragPrefix = "yarvis-chat-tab:"

private struct ChatTabStrip: View {
    @Bindable var chat: ChatModel

    var body: some View {
        HStack(spacing: 4) {
            if !chat.historyOpen {
                Button { chat.historyOpen = true } label: { Image(systemName: "sidebar.left") }
                    .buttonStyle(.borderless).help("Show chat history")
            }
            ScrollViewReader { proxy in
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 2) {
                        ForEach(chat.tabs.tabs) { ChatTabButton(chat: chat, tab: $0).id($0.id) }
                    }
                }
                .onAppear { proxy.scrollTo(chat.tabs.activeId) }
                .onChange(of: chat.tabs.activeId) { _, id in
                    withAnimation { proxy.scrollTo(id) }
                }
            }
            Button { chat.newTab() } label: { Image(systemName: "plus") }
                .buttonStyle(.borderless).help("New chat (⌘T)")
        }
        .padding(.horizontal, 8).padding(.vertical, 4)
    }
}

/// One tab: a button that brings it to the front, its close button, a menu
/// with Close and Close Others, and dragging to reorder.
private struct ChatTabButton: View {
    let chat: ChatModel
    let tab: ChatTabsState.Tab
    @State private var hovering = false
    @State private var width: CGFloat = 0

    var body: some View {
        let label = chat.label(tab)
        let thread = chat.thread(tab.id)
        let active = chat.tabs.activeId == tab.id
        let waiting = thread?.awaitingApproval == true
        HStack(spacing: 2) {
            Button { chat.select(tab.id) } label: {
                HStack(spacing: 5) {
                    if waiting {
                        Circle().fill(.orange).frame(width: 7, height: 7)
                    } else if thread?.busy == true {
                        BusyDot()
                    }
                    Text(label).lineLimit(1).frame(maxWidth: 160, alignment: .leading)
                }
                .padding(.leading, 8).padding(.vertical, 4)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .help(waiting ? "\(label) — needs your approval" : label)
            .accessibilityAddTraits(active ? .isSelected : [])
            Button { chat.close(tab.id) } label: { Image(systemName: "xmark").font(.caption2) }
                .buttonStyle(.borderless)
                .opacity(active || hovering ? 1 : 0.3)
                .help("Close tab (⌘W)")
                .accessibilityLabel("Close \(label)")
                .padding(.trailing, 6)
        }
        .background(active ? Color.accentColor.opacity(0.15) : (hovering ? Color.secondary.opacity(0.1) : .clear),
                    in: RoundedRectangle(cornerRadius: 6))
        .background(GeometryReader { geo in
            Color.clear
                .onAppear { width = geo.size.width }
                .onChange(of: geo.size.width) { _, new in width = new }
        })
        .onHover { hovering = $0 }
        .contextMenu {
            Button("Close") { chat.close(tab.id) }
            Button("Close Others") { chat.closeOthers(tab.id) }
                .disabled(chat.tabs.tabs.count < 2)
        }
        .draggable(chatTabDragPrefix + tab.id)
        .dropDestination(for: String.self) { items, location in
            guard let dragged = items.first, dragged.hasPrefix(chatTabDragPrefix) else { return false }
            let id = String(dragged.dropFirst(chatTabDragPrefix.count))
            guard id != tab.id else { return false }
            chat.move(id, onto: tab.id, after: location.x > width / 2)
            return true
        }
    }
}

private struct BusyDot: View {
    @State private var dim = false

    var body: some View {
        Circle().fill(.green).frame(width: 7, height: 7).opacity(dim ? 0.3 : 1)
            .onAppear {
                withAnimation(.easeInOut(duration: 0.8).repeatForever()) { dim = true }
            }
    }
}

/// One tab's thread: the conversation, then the approval bar, errors, MCP
/// issues, the queue and the composer.
struct ChatPanel: View {
    @Bindable var thread: ChatThread
    let chat: ChatModel
    @State private var reporting: TurnFailure?

    var body: some View {
        VStack(spacing: 0) {
            ChatConversation(thread: thread)
            if let front = thread.approvals.first {
                ToolApprovalBar(request: front, waitingCount: thread.approvals.count - 1,
                                client: thread.client, saving: thread.remembering.contains(front.id),
                                answer: { thread.answer(front, approved: $0) },
                                alwaysAllow: { thread.alwaysAllow(front, headsDownToo: $0) })
            }
            if let notice = thread.notice {
                HStack {
                    Text(notice).font(.callout).foregroundStyle(.secondary)
                    Spacer()
                    Button { thread.notice = nil } label: { Image(systemName: "xmark") }.buttonStyle(.borderless)
                }
                .padding(.horizontal, 16).padding(.vertical, 4)
            }
            if let error = thread.error {
                ErrorNotice(error: error, canRetry: !thread.busy && thread.messages.contains { $0.role == "user" },
                            retry: { thread.retry() }, report: { reporting = error }, dismiss: { thread.error = nil })
            }
            McpConnectionBar(model: chat.mcp)
            QueuedMessages(thread: thread)
            ChatComposer(thread: thread, chat: chat)
        }
        .sheet(isPresented: Binding(get: { reporting != nil }, set: { if !$0 { reporting = nil } })) {
            if let reporting {
                ReportErrorSheet(client: chat.client, view: "Chat", failure: reporting)
            }
        }
    }
}

/// The messages, sticking to the newest until the user scrolls away from it
/// by any means (wheel, trackpad, scroller or keyboard).
private struct ChatConversation: View {
    let thread: ChatThread
    @State private var pinned = true

    var body: some View {
        let shown = thread.messages.filter { $0.role == "user" || $0.role == "assistant" }
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 14) {
                    ForEach(shown) {
                        MessageRow(message: $0, thread: thread)
                    }
                    if thread.showsLive { liveTurn }
                    Color.clear.frame(height: 1).id("end")
                }
                .padding(16)
                .background(ScrollEndWatcher { atEnd in if pinned != atEnd { pinned = atEnd } })
            }
            .overlay {
                if shown.isEmpty && !thread.showsLive {
                    if thread.loading {
                        HStack(spacing: 6) {
                            ProgressView().controlSize(.small)
                            Text("Loading…").foregroundStyle(.secondary)
                        }
                    } else if thread.error == nil {
                        VStack(spacing: 8) {
                            Image(systemName: "bubble.left.and.bubble.right").font(.title2)
                            Text("Start a conversation. Set a provider key in Settings if the picker shows \"(no key)\".")
                                .multilineTextAlignment(.center)
                        }
                        .foregroundStyle(.secondary).padding(32)
                    }
                }
            }
            .onAppear { proxy.scrollTo("end", anchor: .bottom) }
            .onChange(of: thread.live) { if pinned { proxy.scrollTo("end", anchor: .bottom) } }
            .onChange(of: thread.messages) { if pinned { proxy.scrollTo("end", anchor: .bottom) } }
            .overlay(alignment: .bottomTrailing) {
                if !pinned {
                    Button {
                        pinned = true
                        withAnimation { proxy.scrollTo("end", anchor: .bottom) }
                    } label: {
                        Image(systemName: "arrow.down").padding(8).background(.regularMaterial, in: Circle())
                    }
                    .buttonStyle(.plain).help("Scroll to newest").padding(12)
                }
            }
        }
    }

    @ViewBuilder private var liveTurn: some View {
        let live = thread.live
        VStack(alignment: .leading, spacing: 6) {
            Text("Yarvis").font(.caption.bold()).foregroundStyle(.secondary)
            if !live.tools.isEmpty || !live.reasoning.isEmpty {
                TurnActivity(tools: live.tools, reasoning: live.reasoning, reasoningLive: live.isReasoning,
                             reasoningSeconds: live.reasoningSeconds,
                             folded: !live.reply.isEmpty || !thread.busy)
            }
            if !live.reply.isEmpty {
                MarkdownText(blocks: thread.liveBlocks)
            } else if thread.busy && live.isEmpty {
                HStack(spacing: 6) {
                    ProgressView().controlSize(.small)
                    Text("Thinking…").font(.callout).foregroundStyle(.secondary)
                }
            }
        }
    }
}

/// Reports whether the enclosing scroll view sits at its bottom each time
/// its scroll position moves. Only a scroll moves the position, never
/// content growing below it, so streaming can't unpin the view and an
/// item appearing can't re-pin it.
private struct ScrollEndWatcher: NSViewRepresentable {
    let atBottom: (Bool) -> Void

    @MainActor final class Coordinator {
        var atBottom: (Bool) -> Void
        weak var observed: NSClipView?
        /// Only touched on the main actor, and by `deinit` once nothing else holds the coordinator.
        nonisolated(unsafe) var token: NSObjectProtocol?

        init(_ atBottom: @escaping (Bool) -> Void) { self.atBottom = atBottom }

        deinit { token.map(NotificationCenter.default.removeObserver) }

        func attach(to view: NSView) {
            guard let scroll = view.enclosingScrollView, observed !== scroll.contentView else { return }
            token.map(NotificationCenter.default.removeObserver)
            let clip = scroll.contentView
            observed = clip
            clip.postsBoundsChangedNotifications = true
            token = NotificationCenter.default.addObserver(
                forName: NSView.boundsDidChangeNotification, object: clip, queue: .main
            ) { [weak self, weak clip] _ in
                MainActor.assumeIsolated {
                    guard let clip, let doc = clip.documentView else { return }
                    // Close enough to count as the end, so a pixel of rounding doesn't unpin.
                    let slack: CGFloat = 24
                    let distance = doc.frame.height - clip.bounds.maxY
                    self?.atBottom(distance <= slack)
                }
            }
        }
    }

    func makeCoordinator() -> Coordinator { Coordinator(atBottom) }

    func makeNSView(context: Context) -> NSView {
        let view = NSView()
        DispatchQueue.main.async { [weak view] in if let view { context.coordinator.attach(to: view) } }
        return view
    }

    func updateNSView(_ view: NSView, context: Context) {
        context.coordinator.atBottom = atBottom
        DispatchQueue.main.async { [weak view] in if let view { context.coordinator.attach(to: view) } }
    }
}

/// A turn's failure: one line, the detail on demand, Retry and dismiss.
private struct ErrorNotice: View {
    let error: TurnFailure
    let canRetry: Bool
    let retry: () -> Void
    let report: () -> Void
    let dismiss: () -> Void
    @State private var showDetail = false

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 8) {
                Image(systemName: "exclamationmark.triangle").foregroundStyle(.red)
                Text(error.message).font(.callout).foregroundStyle(.red).textSelection(.enabled).lineLimit(2)
                Spacer()
                if error.detail != nil {
                    Button(showDetail ? "Hide details" : "Details") { showDetail.toggle() }
                }
                if canRetry { Button("Retry", action: retry) }
                Button("Report this error", action: report)
                Button(action: dismiss) { Image(systemName: "xmark") }.help("Dismiss")
            }
            .buttonStyle(.borderless)
            if showDetail, let detail = error.detail {
                HStack(alignment: .top) {
                    ScrollView {
                        Text(detail).font(.caption.monospaced()).textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .frame(maxHeight: 140)
                    Button {
                        copyToPasteboard("\(error.message)\n\(detail)")
                    } label: { Image(systemName: "doc.on.doc") }
                        .buttonStyle(.borderless).help("Copy")
                }
            }
        }
        .padding(.horizontal, 16).padding(.vertical, 6)
        .background(.red.opacity(0.06))
    }
}

private struct QueuedMessages: View {
    let thread: ChatThread

    var body: some View {
        if !thread.queue.items.isEmpty {
            VStack(alignment: .leading, spacing: 4) {
                HStack {
                    Text(thread.queueHeld ? "Queued — waiting until you send them" : "Queued — sends when the reply finishes")
                        .font(.caption).foregroundStyle(.secondary)
                    Spacer()
                    if thread.queueHeld {
                        Button("Send next") { thread.sendNextQueued() }.controlSize(.small)
                    }
                }
                ForEach(Array(thread.queue.items.enumerated()), id: \.offset) { i, text in
                    HStack {
                        Text(text).lineLimit(2).font(.callout)
                        Spacer()
                        Button { thread.removeQueued(at: i) } label: { Image(systemName: "xmark") }
                            .buttonStyle(.borderless).help("Remove")
                    }
                    .padding(6)
                    .background(.quaternary.opacity(0.3), in: RoundedRectangle(cornerRadius: 5))
                }
            }
            .padding(.horizontal, 16).padding(.top, 6)
        }
    }
}

/// The text box and its footer. Enter sends (or queues while a turn runs),
/// Shift+Enter starts a new line.
private struct ChatComposer: View {
    @Bindable var thread: ChatThread
    @Bindable var chat: ChatModel
    @FocusState private var focused: Bool

    private var hasText: Bool { !thread.draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }

    var body: some View {
        VStack(spacing: 6) {
            ZStack(alignment: .topLeading) {
                // Sizes the box to its text, up to the frame's cap.
                Text(thread.draft.isEmpty ? " " : thread.draft + " ")
                    .font(.body).padding(.horizontal, 5).padding(.vertical, 8)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .hidden()
                if thread.draft.isEmpty {
                    Text("Message...").foregroundStyle(.tertiary).padding(.horizontal, 5).padding(.vertical, 8)
                        .allowsHitTesting(false)
                }
                TextEditor(text: $thread.draft)
                    .font(.body)
                    .scrollContentBackground(.hidden)
                    .padding(.vertical, 8)
                    .focused($focused)
                    .onKeyPress(.return, phases: .down) { press in
                        if press.modifiers.contains(.shift) { return .ignored }
                        thread.submit()
                        return .handled
                    }
            }
            .frame(minHeight: 36, maxHeight: 180)
            .fixedSize(horizontal: false, vertical: true)
            .background(RoundedRectangle(cornerRadius: 8).fill(.background))
            .overlay(RoundedRectangle(cornerRadius: 8).stroke(.quaternary))
            HStack(spacing: 10) {
                Toggle("Thinking", isOn: $chat.reasoningOn).toggleStyle(.checkbox).font(.caption)
                    .help("Ask the model to show its reasoning, when it can")
                ModelPicker(thread: thread, providers: chat.providers)
                if modelTakesEffort(chat.providers, provider: thread.provider, model: thread.model) {
                    Picker("Effort", selection: $chat.effort) {
                        Text("Default effort").tag(ReasoningEffort?.none)
                        ForEach(ReasoningEffort.allCases, id: \.self) {
                            Text("\($0.label) effort").tag(Optional($0))
                        }
                    }
                    .labelsHidden().pickerStyle(.menu).fixedSize().font(.caption)
                    .help(ReasoningEffort.hint)
                }
                if let error = chat.providersError {
                    Label("Couldn't load models", systemImage: "exclamationmark.triangle")
                        .font(.caption).foregroundStyle(.red).help(error)
                }
                Spacer()
                if thread.busy {
                    Button("Queue") { thread.enqueueDraft() }.disabled(!hasText)
                    Button("Stop", role: .destructive) { thread.stop() }
                        .keyboardShortcut(".", modifiers: .command)
                } else {
                    Button("Send") { thread.submit() }
                        .buttonStyle(.borderedProminent)
                        .disabled(!hasText)
                }
            }
        }
        .padding(12)
        .onAppear { focused = true }
        .onChange(of: chat.composerFocusRequest) { focused = true }
    }
}

private struct ModelPicker: View {
    let thread: ChatThread
    let providers: [ProviderInfo]

    var body: some View {
        Menu {
            ForEach(providers) { p in
                Menu(p.available ? p.label : "\(p.label) (no key)") {
                    ForEach(p.models, id: \.id) { m in
                        Button {
                            thread.choose(provider: p.id, model: m.id)
                        } label: {
                            if p.id == thread.provider && m.id == thread.model {
                                Label(m.id, systemImage: "checkmark")
                            } else {
                                Text(m.id)
                            }
                        }
                    }
                }
                .disabled(!p.available)
            }
        } label: {
            Text(label).font(.caption)
        }
        .menuStyle(.borderlessButton)
        .fixedSize()
    }

    private var label: String {
        guard let model = thread.model else { return "No model" }
        let provider = providers.first { $0.id == thread.provider }?.label
        return provider.map { "\($0) · \(model)" } ?? model
    }
}
