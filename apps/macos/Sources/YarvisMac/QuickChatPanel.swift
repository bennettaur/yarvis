import AppKit
import Carbon.HIToolbox
import Observation
import SwiftUI
import YarvisClient

/// Omni Chat on the Mac: a floating panel summoned with Control-Shift-Space
/// from any app, as the web's overlay is. It keeps one thread while the app
/// runs, so a reply streams on while it's hidden and summoning it again
/// returns to the same conversation. Each turn carries the page the main
/// window is on, as screen context.
@MainActor @Observable
final class QuickChatController {
    @ObservationIgnored private unowned let app: AppModel
    /// The panel's thread, from the signed-in `ChatModel`.
    private(set) var thread: ChatThread?
    @ObservationIgnored private weak var threadOwner: ChatModel?
    @ObservationIgnored private var panel: QuickChatWindow?

    /// Whether Control-Shift-Space summons the panel. Kept on this Mac only,
    /// since another Mac, or the Tauri app beside this one, may want the key.
    var hotKeyEnabled: Bool {
        didSet {
            UserDefaults.standard.set(hotKeyEnabled, forKey: Self.hotKeyKey)
            registerHotKey()
        }
    }
    /// Set when macOS refused the shortcut.
    private(set) var hotKeyRefused = false
    @ObservationIgnored private var hotKey: GlobalHotKey?

    // A constant the tests parse, so it can't be nil.
    let combo = parseHotKey(omniChatHotKey)!
    private static let hotKeyKey = "yarvis.omniChat.hotKey"

    init(app: AppModel) {
        self.app = app
        hotKeyEnabled = UserDefaults.standard.object(forKey: Self.hotKeyKey) as? Bool ?? true
        // didSet doesn't run for the assignment in init.
        registerHotKey()
        followSection()
    }

    func toggle() {
        if panel?.isVisible == true { hide() } else { show() }
    }

    /// Brings the panel up over whatever app is in front. Signed out, it
    /// shows the main window instead, which holds the sign-in screen.
    func show() {
        guard let chat = app.chat else {
            showMainWindow()
            return
        }
        if threadOwner !== chat || thread == nil {
            // A new sign-in: the old thread went with the old ChatModel,
            // whose stop() ended its turn.
            thread = makeThread(chat)
            threadOwner = chat
        }
        let panel = self.panel ?? makePanel()
        self.panel = panel
        if !panel.isVisible { panel.center() }
        panel.makeKeyAndOrderFront(nil)
    }

    func hide() {
        panel?.orderOut(nil)
    }

    /// **New chat**: a fresh session. The old thread's turn is stopped, as
    /// leaving it running would stream into a chat nobody can see.
    func newChat() {
        guard let chat = app.chat, let thread, threadOwner === chat else { return }
        chat.releaseDetached(thread)
        self.thread = makeThread(chat)
    }

    private func makeThread(_ chat: ChatModel) -> ChatThread {
        let thread = chat.detachedThread()
        thread.screenContext = { [weak self] in self?.screenContext }
        return thread
    }

    /// Follows a link in a reply. One to a place in Yarvis hides the panel
    /// so the page it opens can be seen.
    func follow(_ url: URL) {
        guard let chat = app.chat else { return }
        chat.follow(url)
        switch chatLinkAction(url) {
        case .openPlace, .openArtifact:
            // The panel has no artifact pane, so an artifact opens in the
            // Chat page's.
            if case .openArtifact = chatLinkAction(url) { app.section = .chat }
            hide()
            showMainWindow()
        case .openInBrowser, .ignore:
            break
        }
    }

    private var screenContext: String? {
        omniChatTabContext(pageTitle: app.section.title)
    }

    private func makePanel() -> QuickChatWindow {
        let panel = QuickChatWindow(contentRect: NSRect(x: 0, y: 0, width: 720, height: 560),
                                    styleMask: [.titled, .closable, .resizable, .fullSizeContentView,
                                                .nonactivatingPanel],
                                    backing: .buffered, defer: false)
        panel.title = "Omni Chat"
        panel.titleVisibility = .hidden
        panel.titlebarAppearsTransparent = true
        panel.isMovableByWindowBackground = true
        panel.level = .floating
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        panel.hidesOnDeactivate = false
        panel.isReleasedWhenClosed = false
        panel.minSize = NSSize(width: 480, height: 360)
        panel.onResignKey = { [weak self] in self?.hide() }
        panel.contentView = NSHostingView(rootView: QuickChatView(controller: self).environment(app))
        return panel
    }

    private func registerHotKey() {
        hotKey?.unregister()
        hotKey = nil
        hotKeyRefused = false
        guard hotKeyEnabled else { return }
        hotKey = GlobalHotKey(combo) { [weak self] in self?.toggle() }
        hotKeyRefused = hotKey == nil
    }

    /// Hides the panel when the app moves to another page, as a link does
    /// from anywhere, so the panel isn't left covering the page asked for.
    private func followSection() {
        // Tracking fires once, so each change re-arms it.
        _ = withObservationTracking { app.section } onChange: { [weak self] in
            Task { @MainActor in
                self?.hide()
                self?.followSection()
            }
        }
    }
}

/// A panel that takes typing without bringing the rest of Yarvis forward,
/// hides on Esc, and tells its controller when another window takes focus,
/// which the web overlay treats as a click outside.
private final class QuickChatWindow: NSPanel {
    var onResignKey: (() -> Void)?

    override var canBecomeKey: Bool { true }

    /// Esc is caught here rather than in `cancelOperation`, since the
    /// composer's text view takes Esc for word completion first. Text an
    /// input method is still composing gets the Esc instead.
    override func sendEvent(_ event: NSEvent) {
        if event.type == .keyDown, event.keyCode == UInt16(kVK_Escape),
           event.modifierFlags.intersection([.command, .control, .option, .shift]).isEmpty,
           (firstResponder as? NSTextView)?.hasMarkedText() != true {
            orderOut(nil)
            return
        }
        super.sendEvent(event)
    }

    override func resignKey() {
        super.resignKey()
        onResignKey?()
    }
}

private struct QuickChatView: View {
    let controller: QuickChatController
    @Environment(AppModel.self) private var app

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Text("Omni Chat").font(.headline)
                Button("New chat") { controller.newChat() }
                    .controlSize(.small)
                    .disabled(controller.thread == nil)
                Spacer()
            }
            .padding(.horizontal, 16)
            .padding(.top, 14)
            .padding(.bottom, 6)
            if let chat = app.chat, let thread = controller.thread {
                ChatPanel(thread: thread, chat: chat)
                    .overlay {
                        if thread.messages.isEmpty && !thread.showsLive {
                            Text("Ask about whatever you're looking at — it's sent along as context.")
                                .foregroundStyle(.secondary)
                                .allowsHitTesting(false)
                        }
                    }
                    .environment(\.chatLinkRouter, ChatLinkRouter { controller.follow($0) })
                    .environment(\.workspaceNames, chat.workspaceNames)
                    .id(thread.id)
            } else {
                Spacer()
            }
            Text("Esc to hide · keeps running in the background")
                .font(.caption).foregroundStyle(.tertiary)
                .padding(.bottom, 8)
        }
        .frame(minWidth: 480, minHeight: 360)
    }
}
