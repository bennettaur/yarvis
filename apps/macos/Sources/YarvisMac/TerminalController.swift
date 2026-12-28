import AppKit
import Foundation
import SwiftTerm
import SwiftUI
import YarvisClient

/// One SwiftTerm view wired to one `PtyConnection`.
@MainActor
final class TerminalController: NSObject, TerminalViewDelegate, NSMenuDelegate {
    let sessionId: String
    let view: TerminalView
    private let pty: PtyConnection
    private var pump: Task<Void, Never>?
    private var pendingResize: Task<Void, Never>?
    private unowned let app: AppModel
    private let client: YarvisClient
    /// Set for a teammate's terminal, whose size tmux decides.
    let serverSized: ServerSizedTerminalState?
    /// Set by `.reset`: the next output is a snapshot being replayed.
    private var snapshotNext = false
    /// True while SwiftTerm's replies to a replayed snapshot are still queued.
    private var replaying = false
    /// True once the connection has stopped for good (exit, a refusal, or a
    /// server-started session that ended). It never attaches again.
    private(set) var ended = false
    /// Called when the program changes its title or folder.
    var onShellTitle: ((TerminalShellTitle) -> Void)?
    private var shellTitle = TerminalShellTitle() {
        didSet { if shellTitle != oldValue { onShellTitle?(shellTitle) } }
    }
    /// The pane's own entries in the context menu, below Copy and Paste.
    var menuEntries: (() -> [TerminalMenuEntry])?
    /// Long enough that a window drag sends one resize, not dozens.
    private static let resizeDebounce = Duration.milliseconds(80)

    /// Why the server refused a teammate's terminal, sent just before it closes it.
    private var refusal: String?

    /// Typed once the shell first prints, then cleared.
    private var initialCommand: String?

    /// `cwd` is where the shell starts if this attach spawns one.
    /// `initialCommand` runs once the shell is up; pass it only for an
    /// attach known to spawn the shell, so a reattach doesn't run it again.
    init(app: AppModel, client: YarvisClient, sessionId: String, cwd: String? = nil, initialCommand: String? = nil) {
        self.app = app
        self.client = client
        self.sessionId = sessionId
        self.initialCommand = initialCommand
        if isTeammateSession(sessionId) {
            let state = ServerSizedTerminalState()
            serverSized = state
            view = ServerSizedTerminalView(state: state)
        } else {
            serverSized = nil
            view = TerminalView(frame: NSRect(x: 0, y: 0, width: 800, height: 500))
        }
        TerminalAppearance.shared.attach(view)
        let terminal = view.terminalDimensions
        var mayReconnect: (@Sendable () async -> Bool)?
        // `pty` needs the check before `super.init`, when `self` can't be captured
        // yet, so the check reaches the controller through this box, set below.
        let owner = WeakController()
        if isServerStartedSession(sessionId) {
            mayReconnect = {
                await checkSessionStillRuns(
                    exists: { try await client.ptyExists(sessionId) },
                    onFailure: { message in await owner.note("couldn't check the session, retrying: \(message)") })
            }
        }
        pty = PtyConnection(baseURL: client.baseURL, token: client.token, sessionId: sessionId,
                            cols: UInt16(clamping: terminal.cols), rows: UInt16(clamping: terminal.rows),
                            cwd: cwd, mayReconnect: mayReconnect)
        super.init()
        owner.controller = self
        view.terminalDelegate = self
        let menu = NSMenu()
        menu.delegate = self
        view.menu = menu
        let pty = self.pty
        pump = Task { [weak self] in
            await pty.start()
            for await update in pty.updates {
                guard let self else { return }
                await self.apply(update)
            }
            self?.ended = true
        }
    }

    /// A line of the app's own among the program's output.
    fileprivate func note(_ message: String) {
        view.feed(text: "\r\n[\(message)]\r\n")
    }

    func stop() {
        pump?.cancel()
        pendingResize?.cancel()
        let pty = self.pty
        Task { await pty.stop() }
    }

    /// Bytes for the PTY that skip SwiftTerm's key encoding.
    func sendRaw(_ text: String) {
        guard mayType else { return }
        let pty = self.pty
        let bytes = Data(text.utf8)
        Task { await pty.send(input: bytes) }
    }

    /// SwiftTerm turns scrolling and mouse movement into input for some programs,
    /// and a teammate's terminal sits in a page the user scrolls past. So one may
    /// only be sent input while it has the keyboard.
    private var mayType: Bool { serverSized == nil || hasKeyboard }

    private var hasKeyboard: Bool {
        guard let window = view.window else { return false }
        return window.isKeyWindow && window.firstResponder === view
    }

    func makeFirstResponder() {
        view.window?.makeFirstResponder(view)
    }

    /// Types the dropped files' paths, bracketed like any paste when the
    /// program asked for that.
    func paste(files: [URL]) {
        guard !ended, mayType, !files.isEmpty else { return }
        view.pasteText(droppedFilesText(files.map(\.path)))
    }

    // MARK: NSMenuDelegate

    /// Built as it opens, so it matches the tab's state then.
    func menuNeedsUpdate(_ menu: NSMenu) {
        menu.removeAllItems()
        let view = self.view
        var entries: [TerminalMenuEntry] = mayType ? [.action("Paste") { view.paste(view) }] : []
        // SwiftTerm's copy empties the clipboard when nothing is selected.
        if view.selectionActive { entries.insert(.action("Copy") { view.copy(view) }, at: 0) }
        if let own = menuEntries?(), !own.isEmpty { entries += [.separator] + own }
        for entry in entries { menu.addItem(entry.item()) }
    }

    private func apply(_ update: PtyConnection.Update) async {
        if let serverSized, let view = view as? ServerSizedTerminalView {
            switch update {
            case .size(let cols, let rows, _):
                serverSized.problem = nil
                // At once, so the output after this is drawn at its own size.
                view.show(cols: Int(cols), rows: Int(rows))
                return
            case .error(let message):
                refusal = message
                return
            case .refused:
                serverSized.problem = refusal ?? "the terminal connection closed"
                return
            case .reconnecting:
                refusal = nil
                serverSized.problem = "Can't reach this terminal. Trying again…"
                return
            case .reset, .output, .exit, .signedOut:
                break
            }
        }
        switch update {
        case .reset:
            // RIS, so a snapshot replays onto a clean screen.
            view.feed(text: "\u{1b}c")
            snapshotNext = true
        case .output(let bytes):
            let snapshot = snapshotNext
            snapshotNext = false
            await feed(bytes, snapshot: snapshot)
            if let command = initialCommand {
                initialCommand = nil
                sendRaw("\(command)\r")
            }
        case .exit(let code):
            view.feed(text: "\r\n[process exited\(code.map { " with code \($0)" } ?? "")]\r\n")
        case .error(let message):
            note(message)
        case .refused(let code):
            view.feed(text: "\r\n[the server closed the terminal (\(code))]\r\n")
        case .signedOut:
            app.serverSignedOut(client: client)
        case .reconnecting, .size:
            break
        }
    }

    /// Feeds output a slice at a time, letting the app handle typing and draw
    /// between slices, so the catch-up after a reconnect doesn't freeze it.
    private func feed(_ data: Data, snapshot: Bool) async {
        let bytes = [UInt8](data)
        for (i, range) in terminalFeedSlices(count: bytes.count).enumerated() {
            if i > 0 {
                await nextRunLoopTurn()
                if Task.isCancelled { return }
            }
            guard snapshot else {
                view.feed(byteArray: bytes[range])
                continue
            }
            // The snapshot holds the program's old queries (DA, DECRQM, OSC
            // colour), and SwiftTerm answers them again. Those answers are
            // stale and would reach the program as typed input. SwiftTerm
            // queues them on the main queue while parsing, so they have all
            // run, and been dropped, before this flag is cleared.
            replaying = true
            view.feed(byteArray: bytes[range])
            await afterQueuedMainWork()
            replaying = false
        }
    }

    // MARK: TerminalViewDelegate

    nonisolated func send(source: TerminalView, data: ArraySlice<UInt8>) {
        let bytes = Data(data)
        MainActor.assumeIsolated {
            guard !replaying, mayType else { return }
            let pty = self.pty
            Task { await pty.send(input: bytes) }
        }
    }

    nonisolated func sizeChanged(source: TerminalView, newCols: Int, newRows: Int) {
        let cols = UInt16(clamping: newCols)
        let rows = UInt16(clamping: newRows)
        MainActor.assumeIsolated {
            guard serverSized == nil else { return }
            pendingResize?.cancel()
            let pty = self.pty
            pendingResize = Task {
                do { try await Task.sleep(for: Self.resizeDebounce) } catch { return }
                await pty.resize(cols: cols, rows: rows)
            }
        }
    }

    // SwiftTerm calls both of these on the main thread.
    nonisolated func setTerminalTitle(source: TerminalView, title: String) {
        MainActor.assumeIsolated { shellTitle.setTitle(title) }
    }

    nonisolated func hostCurrentDirectoryUpdate(source: TerminalView, directory: String?) {
        MainActor.assumeIsolated { shellTitle.setDirectory(directory) }
    }

    nonisolated func scrolled(source: TerminalView, position: Double) {}
    nonisolated func rangeChanged(source: TerminalView, startY: Int, endY: Int) {}
    nonisolated func bell(source: TerminalView) {
        Task { @MainActor in NSSound.beep() }
    }

    /// OSC 52 writes are ignored: any program in the session, or a file it
    /// prints, could put a command on the clipboard for the next paste.
    nonisolated func clipboardCopy(source: TerminalView, content: Data) {}

    /// Terminal output can come from anywhere, so only web links open.
    nonisolated func requestOpenLink(source: TerminalView, link: String, params: [String: String]) {
        guard let url = URL(string: link) else { return }
        Task { @MainActor in openWebLink(url) }
    }

    /// Takes over the PTY size when the user clicks into this terminal.
    func focused() {
        let pty = self.pty
        Task { await pty.focus() }
    }
}

@MainActor
private final class WeakController {
    weak var controller: TerminalController?

    func note(_ message: String) {
        controller?.note(message)
    }
}

/// One entry of a pane's context menu.
enum TerminalMenuEntry {
    case action(String, () -> Void)
    case separator

    @MainActor func item() -> NSMenuItem {
        switch self {
        case .separator: return .separator()
        case .action(let title, let run): return ClosureMenuItem(title: title, run: run)
        }
    }
}

private final class ClosureMenuItem: NSMenuItem {
    private let run: () -> Void

    init(title: String, run: @escaping () -> Void) {
        self.run = run
        super.init(title: title, action: #selector(fire), keyEquivalent: "")
        target = self
    }

    @available(*, unavailable)
    required init(coder: NSCoder) { fatalError("not used from a nib") }

    @objc private func fire() { run() }
}

extension EnvironmentValues {
    /// False on the side of a split the keyboard isn't on, so what's there
    /// doesn't take the keyboard or answer shortcuts.
    @Entry var sideInUse = true
}

/// Hosts a controller's long-lived `TerminalView`.
struct TerminalHost: NSViewRepresentable {
    @Environment(\.sideInUse) private var sideInUse
    let controller: TerminalController
    /// Moves keyboard focus into the terminal when it appears.
    var takesFocus = true
    /// Called on a click into the terminal.
    var onClick: (() -> Void)?

    func makeNSView(context: Context) -> NSView {
        let container = FocusReportingView()
        container.registerForDraggedTypes([.fileURL])
        wire(container)
        let view = controller.view
        view.removeFromSuperview()
        view.translatesAutoresizingMaskIntoConstraints = false
        container.addSubview(view)
        NSLayoutConstraint.activate([
            view.leadingAnchor.constraint(equalTo: container.leadingAnchor),
            view.trailingAnchor.constraint(equalTo: container.trailingAnchor),
            view.topAnchor.constraint(equalTo: container.topAnchor),
            view.bottomAnchor.constraint(equalTo: container.bottomAnchor),
        ])
        container.sideInUse = sideInUse
        if takesFocus && sideInUse {
            DispatchQueue.main.async { view.window?.makeFirstResponder(view) }
        }
        return container
    }

    func updateNSView(_ nsView: NSView, context: Context) {
        guard let container = nsView as? FocusReportingView else { return }
        wire(container)
        guard container.sideInUse != sideInUse else { return }
        container.sideInUse = sideInUse
        // Selecting a tab that already shows doesn't mount it again, so the
        // keyboard has to follow the side here.
        let (view, takes) = (controller.view, sideInUse && takesFocus)
        DispatchQueue.main.async {
            if takes {
                view.window?.makeFirstResponder(view)
            } else if view.window?.firstResponder === view {
                view.window?.makeFirstResponder(nil)
            }
        }
    }

    private func wire(_ container: FocusReportingView) {
        container.onFocus = { [controller, onClick] in
            controller.focused()
            onClick?()
        }
        container.onDrop = { [controller, onClick] files in
            controller.focused()
            onClick?()
            controller.makeFirstResponder()
            controller.paste(files: files)
        }
    }
}

/// Reports a click into the terminal, which takes over the PTY size, and takes
/// files dropped onto it.
final class FocusReportingView: NSView {
    var onFocus: (() -> Void)?
    var onDrop: (([URL]) -> Void)?
    var sideInUse = true

    private func files(_ info: any NSDraggingInfo) -> [URL] {
        info.draggingPasteboard.readObjects(forClasses: [NSURL.self],
                                            options: [.urlReadingFileURLsOnly: true]) as? [URL] ?? []
    }

    override func draggingEntered(_ sender: any NSDraggingInfo) -> NSDragOperation {
        files(sender).isEmpty ? [] : .copy
    }

    override func performDragOperation(_ sender: any NSDraggingInfo) -> Bool {
        let dropped = files(sender)
        guard !dropped.isEmpty else { return false }
        onDrop?(dropped)
        return true
    }

    override func hitTest(_ point: NSPoint) -> NSView? {
        let hit = super.hitTest(point)
        if hit != nil, let event = NSApp.currentEvent, event.type == .leftMouseDown { onFocus?() }
        return hit
    }
}

/// Leaves the main thread idle briefly, so the run loop reaches its wait
/// phase, where AppKit draws. A block queued on the main queue or run loop
/// can run before the loop gets that far.
@MainActor
private func nextRunLoopTurn() async {
    try? await Task.sleep(for: .milliseconds(1))
}

/// Returns once the blocks already on the main queue have run.
@MainActor
private func afterQueuedMainWork() async {
    await withCheckedContinuation { (c: CheckedContinuation<Void, Never>) in
        DispatchQueue.main.async { c.resume() }
    }
}
