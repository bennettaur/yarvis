import SwiftUI

/// The Terminal menu. It acts on the terminal surface on screen, whether that
/// is the Terminal page's or a workspace's.
struct TerminalCommands: Commands {
    @FocusedValue(\.terminalSurface) private var surface

    var body: some Commands {
        CommandMenu("Terminal") {
            TerminalMenuItems(surface: surface)
        }
    }
}

/// A view, so the items' enabled state follows the surface as it changes.
private struct TerminalMenuItems: View {
    let surface: TerminalSurfaceModel?

    var body: some View {
        // A pinned tab is one session: its owner closes it, and it has no panes.
        let tab = surface?.activePinned == nil ? surface?.activeTab : nil
        Button("New Tab") { surface?.newTab() }
            .keyboardShortcut("t", modifiers: .command)
            .disabled(surface == nil)
        Button("Split Right") { surface?.split(.vertical) }
            .keyboardShortcut("d", modifiers: .command)
            .disabled(tab == nil)
        Button("Split Below") { surface?.split(.horizontal) }
            .keyboardShortcut("d", modifiers: [.command, .shift])
            .disabled(tab == nil)
        // No shortcut here: Cmd+W belongs to File > Close Window. A focused
        // terminal takes it for its tab before the menu sees it.
        Button("Close Tab") { if let tab { surface?.close(tab) } }
            .disabled(tab == nil)
        Divider()
        Button("Bigger Text") { surface?.stepFontSize(1) }
            .keyboardShortcut("=", modifiers: .command)
            .disabled(surface == nil)
        Button("Smaller Text") { surface?.stepFontSize(-1) }
            .keyboardShortcut("-", modifiers: .command)
            .disabled(surface == nil)
        Button("Reset Text Size") { surface?.stepFontSize(nil) }
            .keyboardShortcut("0", modifiers: .command)
            .disabled(surface == nil)
    }
}

private struct TerminalSurfaceKey: FocusedValueKey {
    typealias Value = TerminalSurfaceModel
}

extension FocusedValues {
    var terminalSurface: TerminalSurfaceModel? {
        get { self[TerminalSurfaceKey.self] }
        set { self[TerminalSurfaceKey.self] = newValue }
    }
}
