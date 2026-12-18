import SwiftUI
import YarvisClient

/// Help › Keyboard Shortcuts: the Mac app's version of the web UI's Cmd-/
/// cheat sheet.
struct KeyboardShortcutsView: View {
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                ForEach(macShortcutGroups, id: \.title) { group in
                    VStack(alignment: .leading, spacing: 6) {
                        Text(group.title).font(.headline)
                        Grid(alignment: .leading, horizontalSpacing: 16, verticalSpacing: 4) {
                            ForEach(group.shortcuts, id: \.keys) { shortcut in
                                GridRow {
                                    Text(shortcut.keys)
                                        .font(.system(.body, design: .monospaced))
                                        .gridColumnAlignment(.trailing)
                                    Text(shortcut.description)
                                }
                                .accessibilityElement(children: .combine)
                            }
                        }
                    }
                }
            }
            .padding(20)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .frame(minWidth: 420, idealWidth: 460, minHeight: 360, idealHeight: 560)
        .onExitCommand { dismiss() }
    }
}

/// The Help menu, which opens windows and so needs `openWindow`.
struct HelpCommands: Commands {
    let app: AppModel
    @Environment(\.openWindow) private var openWindow

    var body: some Commands {
        CommandGroup(replacing: .help) {
            Button("Keyboard Shortcuts") { openWindow(id: "shortcuts") }
                .keyboardShortcut("/", modifiers: .command)
            Button("Show Web UI") { openWindow(id: "web") }
                .disabled(app.server == nil)
        }
    }
}
