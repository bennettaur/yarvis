import AppKit
import SwiftUI

/// The menu bar item: how many things wait in the attention panel, and
/// ways back into the app from anywhere.
struct MenuBarMenu: View {
    @Environment(AppModel.self) private var app
    @Environment(\.openWindow) private var openWindow
    @Bindable var quickChat: QuickChatController

    var body: some View {
        let count = attentionCount(app)
        Button("Open Yarvis") { openMain() }
        Button("Omni Chat") { quickChat.show() }
            .disabled(app.client == nil)
        Button(count > 0 ? "Attention (\(count))" : "Attention") {
            openMain()
            app.attentionOpen = true
        }
        .disabled(app.client == nil)
        Divider()
        Toggle("\(quickChat.combo?.display ?? "") opens Omni Chat", isOn: $quickChat.hotKeyEnabled)
        if quickChat.hotKeyRefused {
            Text("Another app is using \(quickChat.combo?.display ?? "the shortcut").")
        }
        Divider()
        Button("Quit Yarvis") { NSApplication.shared.terminate(nil) }
            .keyboardShortcut("q")
    }

    private func openMain() {
        if !showMainWindow() {
            openWindow(id: mainWindowId)
            NSApplication.shared.activate(ignoringOtherApps: true)
        }
    }
}

/// The status bar icon, with the count beside it while anything waits.
struct MenuBarLabel: View {
    @Environment(AppModel.self) private var app

    var body: some View {
        let count = attentionCount(app)
        Image(systemName: count > 0 ? "bell.badge.fill" : "bell")
        if count > 0 { Text("\(count)") }
    }
}

/// What the toolbar bell counts: attention items and ringing alarms.
@MainActor
func attentionCount(_ app: AppModel) -> Int {
    (app.attention?.count ?? 0) + (app.alarms?.ringing.count ?? 0)
}
