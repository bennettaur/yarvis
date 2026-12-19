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
        Notifier.requestPermission()
    }

    var body: some Scene {
        WindowGroup("Yarvis", id: mainWindowId) {
            RootView()
                .environment(app)
                .frame(minWidth: 820, minHeight: 520)
                .task { app.restore() }
        }
        .commands {
            CommandGroup(after: .appInfo) {
                Button("Open in Browser") { app.openInBrowser() }
                    .disabled(app.server == nil)
                Button("Show Web UI") { app.showWebUI() }
                    .keyboardShortcut("u", modifiers: [.command, .shift])
                    .disabled(app.server == nil)
                Divider()
                Button("Sign Out") { Task { await app.signOut() } }
                    .disabled(app.server == nil || app.signingOut)
            }
            CommandGroup(replacing: .appSettings) {
                Button("Settings…") { app.openSettings() }
                    .keyboardShortcut(",", modifiers: .command)
                    .disabled(app.client == nil)
            }
            // The web UI's page shortcuts: Cmd-1 to Cmd-9 for `Section.digitPages`,
            // and Cmd-Shift-] / Cmd-Shift-[ to cycle through every page. The rest
            // are listed without a shortcut.
            CommandMenu("Go") {
                ForEach(Section.top, id: \.self) { page in
                    if let index = Section.digitPages.firstIndex(of: page) {
                        Button(page.title) { app.section = page }
                            .keyboardShortcut(KeyEquivalent(Character(String(index + 1))), modifiers: .command)
                    } else {
                        Button(page.title) { app.section = page }
                    }
                }
                Divider()
                Button("Next Page") { app.cycleSection(by: 1) }
                    .keyboardShortcut("]", modifiers: [.command, .shift])
                Button("Previous Page") { app.cycleSection(by: -1) }
                    .keyboardShortcut("[", modifiers: [.command, .shift])
                Divider()
                Button("Attention") { app.attentionOpen.toggle() }
                    .keyboardShortcut("a", modifiers: [.command, .shift])
                Button("Omni Chat") { quickChat.toggle() }
                    .disabled(app.client == nil)
            }
        }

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
            List(selection: Binding($app.section)) {
                ForEach(Section.top, id: \.self) { page in
                    Label(page.title, systemImage: page.symbol)
                }
            }
            .navigationSplitViewColumnWidth(min: 160, ideal: 180)
            .safeAreaInset(edge: .bottom) { sidebarFooter }
        } detail: {
            page
                .navigationTitle(app.section.title)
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
    }

    @ViewBuilder private var page: some View {
        switch app.section {
        case .chat: if let chat = app.chat { ChatView(chat: chat) }
        case .omni: if let omni = app.omni { OmniView(model: omni) }
        case .terminal: if let terminals = app.terminals { TerminalsView(model: terminals) }
        case .workspaces: if let workspaces = app.workspaces { WorkspacesView(model: workspaces) }
        case .prs: if let prs = app.prs { PrsView(model: prs) }
        case .review: if let review = app.review { ReviewView(model: review) }
        case .issues: if let issues = app.issues { IssuesView(model: issues) }
        case .memory: if let memory = app.memory { MemoryView(model: memory) }
        case .calendar: if let calendar = app.calendar { CalendarView(model: calendar) }
        case .alarms: if let alarms = app.alarms { AlarmsView(model: alarms) }
        case .tasks: if let tasks = app.tasks { TasksView(model: tasks) }
        case .sessions: if let sessions = app.sessions { SessionsView(model: sessions) }
        case .jobs: if let jobs = app.jobs { JobsView(model: jobs) }
        case .dashboard: if let client = app.client { DashboardView(client: client) }
        case .settings: if let settings = app.settings { SettingsView(model: settings) }
        case .headsDown: if let headsDown = app.headsDown { HeadsDownView(model: headsDown) }
        case .field: if let field = app.field { AgentFieldView(model: field) }
        case .voice: if let voice = app.voice { VoiceView(model: voice) }
        }
    }

    /// Dashboard and Settings sit at the bottom of the sidebar, as in the web
    /// UI's rail, over who and where this device is signed in.
    private var sidebarFooter: some View {
        VStack(alignment: .leading, spacing: 8) {
            pinnedButton(.dashboard) { app.section = .dashboard }
            pinnedButton(.settings) { app.openSettings() }
            VStack(alignment: .leading, spacing: 2) {
                Text(app.device?.name ?? "").font(.caption)
                Text(app.server?.host ?? "").font(.caption2).foregroundStyle(.secondary)
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(10)
    }

    private func pinnedButton(_ page: Section, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Label(page.title, systemImage: page.symbol)
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .padding(.vertical, 4)
        .padding(.horizontal, 6)
        .background(app.section == page ? Color.accentColor.opacity(0.2) : .clear,
                    in: RoundedRectangle(cornerRadius: 5))
    }
}

/// The toolbar bell: how many things are waiting, and the panel that lists them.
struct AttentionBell: View {
    @Environment(AppModel.self) private var app
    @State private var bounce = 0

    var body: some View {
        let count = attentionCount(app)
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
        }
        .padding(20)
        .frame(width: 320)
    }

    private func submit() {
        let trimmed = code.trimmingCharacters(in: .whitespaces)
        guard !trimmed.isEmpty else { return }
        app.answerCode(trimmed)
    }
}

/// Brings the main window forward, leaving the panel and the web UI window
/// alone. False when it was closed, which only a view can reopen.
@MainActor @discardableResult
func showMainWindow() -> Bool {
    NSApplication.shared.activate(ignoringOtherApps: true)
    let main = NSApplication.shared.windows.first {
        !($0 is NSPanel) && $0.identifier?.rawValue.hasPrefix(mainWindowId) == true
    }
    main?.makeKeyAndOrderFront(nil)
    return main != nil
}

/// The `WindowGroup` id of the main window. SwiftUI gives its windows
/// identifiers that start with it.
let mainWindowId = "main"
