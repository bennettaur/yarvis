import AppKit
import Observation
import SwiftTerm
import SwiftUI
import YarvisClient

/// What a card shows about a terminal whose size the server decides.
@MainActor @Observable
final class ServerSizedTerminalState {
    /// Nil until the server first says how big the terminal is.
    fileprivate(set) var grid: TerminalGrid?
    /// Why the terminal isn't connected, or nil while it is.
    var problem: String?
    /// True while it has the keyboard, so typing goes to it.
    fileprivate(set) var focused = false
}

struct TerminalGrid: Equatable {
    var cols: Int
    var rows: Int
}

/// A terminal that keeps the columns and rows it was told, whatever space it
/// is in. SwiftTerm works both out from its frame and font, so the frame is
/// always the one that gives the right count.
final class ServerSizedTerminalView: TerminalView {
    private let state: ServerSizedTerminalState

    init(state: ServerSizedTerminalState) {
        self.state = state
        super.init(frame: .zero, font: TerminalAppearance.shared.font)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("not used from a nib") }

    override var hasFocus: Bool {
        didSet {
            // Read after the change: a view giving up the keyboard is still first
            // responder here, and SwiftUI may be updating views.
            Task { [weak self, state] in state.focused = self.map { $0.window?.firstResponder === $0 } ?? false }
        }
    }

    func show(cols: Int, rows: Int) {
        let grid = TerminalGrid(cols: cols, rows: rows)
        guard cols > 0, rows > 0 else { return }
        if state.grid != grid { state.grid = grid }
        fitFrame()
    }

    func scaleText(to size: CGFloat) {
        guard font.pointSize != size else { return }
        // With a frame, SwiftTerm would first re-wrap the screen to the columns
        // the new font leaves room for.
        setFrameSize(.zero)
        font = TerminalAppearance.shared.font(size: size)
        fitFrame()
    }

    func fitFrame() {
        guard let grid = state.grid else { return }
        let now = terminalDimensions
        let drawn = getOptimalFrameSize().size
        guard now.cols > 0, now.rows > 0 else { return }
        // Half a point over, so rounding never loses the last column or row.
        let size = NSSize(width: drawn.width / CGFloat(now.cols) * CGFloat(grid.cols) + 0.5,
                          height: drawn.height / CGFloat(now.rows) * CGFloat(grid.rows) + 0.5)
        if frame.size != size || now.cols != grid.cols || now.rows != grid.rows { setFrameSize(size) }
    }
}

/// Hosts a server-sized terminal: as wide as its space, with the text scaled to
/// fit, and as tall as its rows.
struct ServerSizedTerminalHost: NSViewRepresentable {
    @Environment(\.sideInUse) private var sideInUse
    let controller: TerminalController
    let terminal: ServerSizedTerminalView
    let grid: TerminalGrid
    /// The text size the user reads at, which scaled text never passes.
    let largestFontSize: Int
    let onFontStep: (Int?) -> Void

    func makeNSView(context: Context) -> ServerSizedTerminalContainer {
        ServerSizedTerminalContainer(terminal: terminal)
    }

    func updateNSView(_ container: ServerSizedTerminalContainer, context: Context) {
        container.onSend = { [controller] in controller.sendRaw($0) }
        container.onFontStep = onFontStep
        container.grid = grid
        container.largestFontSize = largestFontSize
        container.needsLayout = true
        guard container.sideInUse != sideInUse else { return }
        container.sideInUse = sideInUse
        if !sideInUse {
            DispatchQueue.main.async { [terminal] in
                if terminal.window?.firstResponder === terminal { terminal.window?.makeFirstResponder(nil) }
            }
        }
    }

    func sizeThatFits(_ proposal: ProposedViewSize, nsView: ServerSizedTerminalContainer,
                      context: Context) -> CGSize? {
        guard let width = proposal.width, width.isFinite, width > 0 else { return nil }
        return CGSize(width: width, height: nsView.fit(width: width).height)
    }
}

final class ServerSizedTerminalContainer: NSView {
    var onSend: ((String) -> Void)?
    var onFontStep: ((Int?) -> Void)?
    var grid = TerminalGrid(cols: 80, rows: 24)
    var largestFontSize = TerminalFontSize.defaultSize
    var sideInUse = true
    private let terminal: ServerSizedTerminalView
    private let scroller = NSScrollView()
    // Removed in `deinit`, which isn't on the main actor.
    nonisolated(unsafe) private var keyMonitor: Any?

    init(terminal: ServerSizedTerminalView) {
        self.terminal = terminal
        super.init(frame: .zero)
        scroller.hasHorizontalScroller = true
        scroller.autohidesScrollers = true
        scroller.scrollerStyle = .overlay
        scroller.drawsBackground = false
        scroller.verticalScrollElasticity = .none
        terminal.removeFromSuperview()
        scroller.documentView = terminal
        addSubview(scroller)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) { fatalError("not used from a nib") }

    deinit {
        if let keyMonitor { NSEvent.removeMonitor(keyMonitor) }
    }

    /// The text size for `width`, and how tall the rows are at it.
    func fit(width: CGFloat) -> (fontSize: CGFloat, height: CGFloat) {
        let scale = window?.backingScaleFactor ?? NSScreen.main?.backingScaleFactor ?? 2
        let size = terminalFontSizeToFit(width: width, cols: grid.cols, largest: Double(largestFontSize)) { size in
            // As SwiftTerm draws a cell: a W's advance, on whole pixels.
            let font = TerminalAppearance.shared.font(size: size)
            let advance = ("W" as NSString).size(withAttributes: [.font: font]).width
            return (advance * scale).rounded() / scale
        }
        let font = TerminalAppearance.shared.font(size: size) as CTFont
        let line = (CTFontGetAscent(font) + CTFontGetDescent(font) + CTFontGetLeading(font)).rounded(.up)
        return (size, line * CGFloat(grid.rows) + 1)
    }

    override func layout() {
        super.layout()
        scroller.frame = bounds
        guard bounds.width > 0 else { return }
        terminal.scaleText(to: fit(width: bounds.width).fontSize)
        terminal.fitFrame()
    }

    override func viewDidChangeBackingProperties() {
        super.viewDidChangeBackingProperties()
        // Cells are measured in the screen's pixels.
        needsLayout = true
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        needsLayout = true
        if let keyMonitor { NSEvent.removeMonitor(keyMonitor) }
        keyMonitor = nil
        guard window != nil else { return }
        keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            // AppKit calls local monitors on the main thread.
            nonisolated(unsafe) let key = event
            let handled = MainActor.assumeIsolated { self?.handleKey(key) == true }
            return handled ? nil : event
        }
    }

    /// The terminal keys every pane shares. Tabs and splits aren't a card's.
    private func handleKey(_ event: NSEvent) -> Bool {
        guard event.window === window, window?.firstResponder === terminal else { return false }
        switch terminalKeyAction(for: event, pinnedActive: true) {
        case .send(let text): onSend?(text)
        case .fontSize(let step): onFontStep?(step)
        case .newTab, .closeTab, .split, .ignore, nil: return false
        }
        return true
    }

    // MARK: Scrolling

    /// Takes the wheel ahead of the terminal, which would turn it into input
    /// for a program that reads the mouse.
    override func hitTest(_ point: NSPoint) -> NSView? {
        let hit = super.hitTest(point)
        return hit != nil && NSApp.currentEvent?.type == .scrollWheel ? self : hit
    }

    override func scrollWheel(with event: NSEvent) {
        let sideways = abs(event.scrollingDeltaX) > abs(event.scrollingDeltaY)
        if sideways, terminal.frame.width > bounds.width + 1 {
            scroller.scrollWheel(with: event)
        } else if window?.isKeyWindow == true, window?.firstResponder === terminal {
            terminal.scrollWheel(with: event)
        } else {
            super.scrollWheel(with: event)
        }
    }
}
