import AppKit
import Observation
import SwiftTerm
import YarvisClient

/// The font size and colours every terminal in the app uses. Both are server
/// settings, so the web UI shares them.
@MainActor @Observable
final class TerminalAppearance {
    static let shared = TerminalAppearance()

    private(set) var size = TerminalFontSize.defaultSize
    private(set) var theme = TerminalTheme.standard
    /// Why the last size change wasn't saved, shown above the terminals and in
    /// Settings → Appearance.
    var saveError: String?
    @ObservationIgnored private let views = NSHashTable<TerminalView>.weakObjects()
    @ObservationIgnored private var loadedFrom: ObjectIdentifier?
    /// A size chosen while the load was in flight, which its answer mustn't undo.
    @ObservationIgnored private var sizePicked = false
    /// Cmd+= held down steps faster than a save lands; chaining the saves
    /// leaves the server on the last size rather than whichever write won.
    @ObservationIgnored private var saving: Task<Void, Never>?

    var font: NSFont { font(size: CGFloat(size)) }

    func font(size: CGFloat) -> NSFont {
        NSFont(name: TerminalFontSize.family, size: size) ?? .monospacedSystemFont(ofSize: size, weight: .regular)
    }

    var background: NSColor { nsColor(theme.background) }

    func attach(_ view: TerminalView) {
        views.add(view)
        if !(view is ServerSizedTerminalView) { view.font = font }
        paint(view)
    }

    /// Reads the saved size and theme once per signed-in client. A failed read
    /// is tried again on the next call.
    func load(client: YarvisClient) {
        let id = ObjectIdentifier(client)
        guard loadedFrom != id else { return }
        loadedFrom = id
        sizePicked = false
        saveError = nil
        Task {
            guard let saved = try? await client.terminalAppearance() else {
                if loadedFrom == id { loadedFrom = nil }
                return
            }
            guard loadedFrom == id else { return }
            if !sizePicked { apply(saved.fontSize) }
            theme = saved.theme
            for view in views.allObjects { paint(view) }
        }
    }

    /// Repaints every terminal in `next`. Saving it is the caller's job.
    func setTheme(_ next: TerminalTheme) {
        theme = next
        for view in views.allObjects { paint(view) }
    }

    /// Steps the size by `delta`, or back to the default for nil, and saves it.
    func step(_ delta: Int?, app: AppModel, client: YarvisClient) {
        set(delta.map { size + $0 } ?? TerminalFontSize.defaultSize, app: app, client: client)
    }

    /// Applies `size`, held to the allowed range, and saves it.
    func set(_ size: Int, app: AppModel, client: YarvisClient) {
        let next = TerminalFontSize.clamp(size)
        guard next != self.size else { return }
        sizePicked = true
        apply(next)
        // Saving needs admin, so don't send a write the server will refuse.
        if let scopes = app.device?.scopes, !scopes.contains(.admin) {
            saveError = "The text size isn't saved: this device doesn't have admin access."
            return
        }
        let previous = saving
        let stored = TerminalFontSize.stored(next)
        saving = Task {
            await previous?.value
            do {
                try await client.setTerminalFontSize(stored)
                saveError = nil
            } catch {
                saveError = "Couldn't save the text size: \(error.localizedDescription)"
            }
        }
    }

    private func paint(_ view: TerminalView) {
        view.nativeBackgroundColor = nsColor(theme.background)
        view.nativeForegroundColor = nsColor(theme.foreground)
        view.caretColor = nsColor(theme.cursor)
        // The character under a block cursor, as the web's cursorAccent draws it.
        view.caretTextColor = nsColor(theme.background)
        view.selectedTextBackgroundColor = nsColor(theme.selection)
        view.installColors(theme.ansi.map(terminalColor))
    }

    private func apply(_ next: Int) {
        size = next
        let font = self.font
        // A server-sized view scales its own text, with this size as its limit.
        for view in views.allObjects where !(view is ServerSizedTerminalView) { view.font = font }
    }
}

private func nsColor(_ hex: String) -> NSColor {
    guard let c = parseHexColor(hex) else { return .textColor }
    return NSColor(srgbRed: c.red, green: c.green, blue: c.blue, alpha: c.alpha)
}

/// SwiftTerm's palette colours take 16-bit channels.
private func terminalColor(_ hex: String) -> SwiftTerm.Color {
    let c = parseHexColor(hex) ?? (0, 0, 0, 1)
    return SwiftTerm.Color(red: UInt16(c.red * 65535), green: UInt16(c.green * 65535), blue: UInt16(c.blue * 65535))
}
