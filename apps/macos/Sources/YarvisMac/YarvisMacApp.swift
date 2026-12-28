import AppKit
import SwiftUI
import YarvisClient

@main
struct YarvisMacApp: App {
    @State private var app: AppModel
    @State private var quickChat: QuickChatController

    init() {
        let app = AppModel()
        _app = State(initialValue: app)
        _quickChat = State(initialValue: QuickChatController(app: app))
        // Run from `swift run` there is no bundle telling macOS this is a
        // regular app, so it would open with no Dock icon or focus.
        NSApplication.shared.setActivationPolicy(.regular)
        NSApplication.shared.activate(ignoringOtherApps: true)
        Notifier.start()
    }

    var body: some Scene {
        // One main window, not a WindowGroup: every window shares the one
        // connection, so a second one would only duplicate the first.
        Window("Yarvis", id: mainWindowId) {
            RootView()
                .environment(app)
                .frame(minWidth: 820, minHeight: 520)
                .task { app.restore() }
        }
        .commands {
            AppCommands(app: app, quickChat: quickChat)
            TerminalCommands()
        }

        Window("Keyboard Shortcuts", id: "shortcuts") {
            KeyboardShortcutsView()
        }
        .windowResizability(.contentSize)

        MenuBarExtra {
            MenuBarMenu(quickChat: quickChat)
                .environment(app)
        } label: {
            MenuBarLabel()
                .environment(app)
        }

        Window("Yarvis Web", id: "web") {
            if let server = app.server {
                WebUIView(url: server)
                    .frame(minWidth: 900, minHeight: 600)
            } else {
                Text("Sign in first.").padding()
            }
        }
    }
}

struct RootView: View {
    @Environment(AppModel.self) private var app
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        Group {
            if app.client == nil {
                SignInView()
            } else if let settings = app.settings, settings.vaultNeedsUnlock {
                VaultUnlockView(model: settings)
                    .safeAreaInset(edge: .top) {
                        if let alarms = app.alarms, !alarms.ringing.isEmpty { AlarmVaultBanner(model: alarms) }
                    }
            } else {
                MainView()
            }
        }
        .onChange(of: app.webUIRequests) { openWindow(id: "web") }
        .sheet(isPresented: Binding(get: { app.codeRequest != nil && !app.alarmTakeoverShowing },
                                    set: { if !$0 && !app.alarmTakeoverShowing { app.answerCode(nil) } })) {
            CodePromptView()
        }
    }
}

struct MainView: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        @Bindable var app = app
        NavigationSplitView {
            // Dashboard and Settings are rows of the same list, so arrow keys
            // and the selection highlight reach them too.
            List(selection: Binding($app.section)) {
                SwiftUI.Section {
                    let waiting = attentionWaitingByPage(app.attention?.items ?? [])
                    ForEach(Section.top, id: \.self) { page in
                        SidebarRow(page: page, waiting: waiting[page.rawValue] ?? 0)
                    }
                }
                SwiftUI.Section {
                    ForEach(Section.pinned, id: \.self) { page in
                        Label(page.title, systemImage: page.symbol)
                    }
                }
            }
            .navigationSplitViewColumnWidth(min: 160, ideal: 180)
            .safeAreaInset(edge: .bottom) { sidebarFooter }
        } detail: {
            page
                .navigationTitle(app.section.title)
                .attentionPopups()
                .inspector(isPresented: $app.attentionOpen) {
                    if let attention = app.attention {
                        AttentionView(model: attention)
                            .inspectorColumnWidth(min: 300, ideal: 380, max: 520)
                    }
                }
        }
        .toolbar {
            ToolbarItemGroup(placement: .primaryAction) {
                Button { app.showWebUI() } label: { Label("Web UI", systemImage: "globe") }
                    .help("Open the full web UI for pages this app doesn't have")
                AttentionBell()
            }
        }
        .headsDownPopups()
        .overlay {
            if let quickSwitch = app.quickSwitch {
                QuickSwitcherView(model: quickSwitch).id(ObjectIdentifier(quickSwitch))
            }
        }
        .onChange(of: app.placeOnScreen, initial: true) { _, place in
            if let place { app.visit(place) }
        }
    }

    @ViewBuilder private var page: some View {
        switch app.section {
        case .chat: if let chat = app.chat { ChatView(chat: chat) }
        case .omni: if let omni = app.omni { OmniView(model: omni) }
        case .terminal: if let terminals = app.terminals { TerminalsView(model: terminals) }
        case .workspaces: if let workspaces = app.workspaces { WorkspacesView(model: workspaces) }
        case .prs: if let prs = app.prs { PrsView(model: prs) }
        case .review: if let review = app.review { ReviewView(model: review) }
        case .reflect: if let reflect = app.reflect { ReflectView(model: reflect) }
        case .issues: if let issues = app.issues { IssuesView(model: issues) }
        case .memory: if let memory = app.memory { MemoryView(model: memory) }
        case .calendar: if let calendar = app.calendar { CalendarView(model: calendar) }
        case .alarms: if let alarms = app.alarms { AlarmsView(model: alarms) }
        case .tasks: if let tasks = app.tasks { TasksView(model: tasks) }
        case .sessions: if let sessions = app.sessions { SessionsView(model: sessions) }
        case .jobs: if let automations = app.automations { AutomationsView(model: automations) }
        case .dashboard: if let client = app.client { DashboardView(client: client) }
        case .settings: if let settings = app.settings { SettingsView(model: settings) }
        case .headsDown: if let headsDown = app.headsDown { HeadsDownView(model: headsDown) }
        case .factory: if let factory = app.factory { FactoryView(model: factory) }
        case .field: if let field = app.field { AgentFieldView(model: field) }
        case .voice: if let voice = app.voice { VoiceView(model: voice) }
        }
    }

    /// Who and where this device is signed in.
    private var sidebarFooter: some View {
        VStack(alignment: .leading, spacing: 8) {
            if let client = app.client { KeepAwakeToggle(client: client) }
            VStack(alignment: .leading, spacing: 2) {
                Text(app.device?.name ?? "").font(.caption)
                Text(app.server?.host ?? "").font(.caption2).foregroundStyle(.secondary)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(10)
    }
}

/// A page in the sidebar, with a dot while something waiting opens there.
private struct SidebarRow: View {
    let page: Section
    let waiting: Int

    var body: some View {
        if waiting > 0 {
            HStack {
                label
                Spacer()
                Circle().fill(.orange).frame(width: 7, height: 7)
            }
            .help(attentionWaitingHint(waiting))
            .accessibilityElement(children: .ignore)
            .accessibilityLabel("\(page.title): \(attentionWaitingHint(waiting))")
        } else {
            label
        }
    }

    private var label: some View { Label(page.title, systemImage: page.symbol) }
}

/// The toolbar bell: how many things are waiting, and the panel that lists them.
struct AttentionBell: View {
    @Environment(AppModel.self) private var app
    @State private var bounce = 0

    var body: some View {
        let count = app.waitingCount
        Button { app.attentionOpen.toggle() } label: {
            Label("Attention", systemImage: count > 0 ? "bell.badge.fill" : "bell")
                .foregroundStyle(count > 0 ? .orange : .primary)
                .symbolEffect(.bounce, value: bounce)
                .overlay(alignment: .topTrailing) {
                    if count > 0 {
                        Text("\(count)")
                            .font(.system(size: 9, weight: .bold))
                            .padding(.horizontal, 4)
                            .background(.orange, in: Capsule())
                            .foregroundStyle(.white)
                            .offset(x: 8, y: -6)
                    }
                }
        }
        .help(count > 0 ? "\(count) waiting for you" : "Nothing is waiting")
        // As the web bell's aria-label; the badge alone would be read as a bare number.
        .accessibilityLabel(count > 0 ? "Attention: \(count) pending" : "Attention")
        // Settings → Appearance can turn this off; the count shows either way.
        .task(id: count > 0 && AppearancePrefs.shared.attentionAnimation) {
            guard count > 0, AppearancePrefs.shared.attentionAnimation else { return }
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(4))
                bounce += 1
            }
        }
        .task(id: app.client.map(ObjectIdentifier.init)) {
            if let client = app.client { AppearancePrefs.shared.load(client: client) }
        }
    }
}

/// The authenticator-code prompt for an action that needs a fresh check.
struct CodePromptView: View {
    @Environment(AppModel.self) private var app
    @State private var code = ""
    @State private var appeared = ContinuousClock.now
    /// Long enough that a click or Return meant for whatever was in front
    /// when the prompt opened can't confirm or cancel it.
    private static let armingDelay: Duration = .seconds(1)

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Confirm it's you").font(.headline)
            Text("Enter the code from your authenticator app.").foregroundStyle(.secondary)
            if let refusal = app.codeRefusal {
                Text(refusal).foregroundStyle(.red)
            }
            TextField("123456", text: $code)
                .textFieldStyle(.roundedBorder)
                .onSubmit(submit)
            HStack {
                Spacer()
                Button("Cancel", role: .cancel) { app.answerCode(nil) }
                Button("Confirm", action: submit)
                    .keyboardShortcut(.defaultAction)
                    .disabled(code.trimmingCharacters(in: .whitespaces).isEmpty)
            }
            .armedAfterAppearing(id: "code-prompt", delay: Self.armingDelay)
        }
        .padding(20)
        .frame(width: 320)
        .onAppear { appeared = .now }
    }

    private func submit() {
        let trimmed = code.trimmingCharacters(in: .whitespaces)
        // The field's Return isn't covered by the buttons being disabled.
        guard !trimmed.isEmpty, ContinuousClock.now - appeared >= Self.armingDelay else { return }
        app.answerCode(trimmed)
    }
}

/// Brings the main window forward, leaving the panel and the web UI window
/// alone. False when it was closed, which only a view can reopen.
@MainActor @discardableResult
func showMainWindow() -> Bool {
    NSApplication.shared.activate(ignoringOtherApps: true)
    let main = mainWindow()
    main?.makeKeyAndOrderFront(nil)
    return main != nil
}

/// Yarvis's main window, whichever window is in front.
@MainActor
func mainWindow() -> NSWindow? {
    NSApplication.shared.windows.first {
        !($0 is NSPanel) && $0.identifier?.rawValue.hasPrefix(mainWindowId) == true
    }
}

/// The id of the main window; its AppKit identifier starts with it.
let mainWindowId = "main"

/// The menu bar. Items that show something in the main window open it
/// first, since closing it leaves the app signed in with nothing on screen.
struct AppCommands: Commands {
    let app: AppModel
    let quickChat: QuickChatController
    @Environment(\.openWindow) private var openWindow

    var body: some Commands {
        CommandGroup(after: .appInfo) {
            Button("Open in Browser") { app.openInBrowser() }
                .disabled(app.server == nil)
            Button("Show Web UI") { openWindow(id: "web") }
                .keyboardShortcut("u", modifiers: [.command, .shift])
                .disabled(app.server == nil)
            Divider()
            Button("Sign Out") { Task { await app.signOut() } }
                .disabled(app.server == nil || app.signingOut)
        }
        CommandGroup(replacing: .appSettings) {
            Button("Settings…") { inMainWindow { app.openSettings() } }
                .keyboardShortcut(",", modifiers: .command)
                .disabled(app.client == nil)
        }
        // The web UI's page shortcuts: Cmd-1 to Cmd-9 for `Section.digitPages`,
        // and Cmd-Shift-] / Cmd-Shift-[ to cycle through every page. The rest
        // are listed without a shortcut.
        CommandMenu("Go") {
            ForEach(Section.top, id: \.self) { page in
                if let index = Section.digitPages.firstIndex(of: page) {
                    Button(page.title) { inMainWindow { app.section = page } }
                        .keyboardShortcut(KeyEquivalent(Character(String(index + 1))), modifiers: .command)
                } else {
                    Button(page.title) { inMainWindow { app.section = page } }
                }
            }
            Button(Section.dashboard.title) { inMainWindow { app.section = .dashboard } }
            Divider()
            Button("Next Page") { inMainWindow { app.cycleSection(by: 1) } }
                .keyboardShortcut("]", modifiers: [.command, .shift])
            Button("Previous Page") { inMainWindow { app.cycleSection(by: -1) } }
                .keyboardShortcut("[", modifiers: [.command, .shift])
            Divider()
            Button("Quick Switcher") {
                // Holding the keys would otherwise flicker it open and shut.
                if let event = NSApp.currentEvent, event.type == .keyDown, event.isARepeat { return }
                // Read before the main window is brought forward.
                let inFront = mainWindow()?.isKeyWindow == true
                inMainWindow {
                    // Takes the keyboard from the Omni Chat panel at once, or a
                    // quick A or D could answer an approval waiting there.
                    showMainWindow()
                    app.toggleQuickSwitch(inFront: inFront)
                }
            }
            .keyboardShortcut("k", modifiers: .command)
            .disabled(app.client == nil || app.settings?.vaultNeedsUnlock == true)
            Button("Attention") { inMainWindow { app.attentionOpen.toggle() } }
                .keyboardShortcut("a", modifiers: [.command, .shift])
            Button("Omni Chat") { quickChat.toggle() }
                .disabled(app.client == nil)
        }
        CommandGroup(replacing: .help) {
            Button("Keyboard Shortcuts") { openWindow(id: "shortcuts") }
                .keyboardShortcut("/", modifiers: .command)
            Button("Show Web UI") { openWindow(id: "web") }
                .disabled(app.server == nil)
        }
    }

    /// Brings the main window forward (reopening it if closed), then acts.
    private func inMainWindow(_ action: () -> Void) {
        openWindow(id: mainWindowId)
        action()
    }
}
