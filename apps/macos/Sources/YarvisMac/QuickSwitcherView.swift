import AppKit
import Carbon.HIToolbox
import Observation
import SwiftUI
import YarvisClient

/// One summon of the quick switcher (Cmd-K). Made when it opens and dropped
/// when it closes, so each summon starts with an empty query.
@MainActor @Observable
final class QuickSwitchModel {
    private unowned let app: AppModel
    var state: QuickSwitchState
    @ObservationIgnored let keys = QuickSwitchKeys()
    /// What had the keyboard when the switcher opened.
    @ObservationIgnored private weak var previousFocus: NSView?
    /// The selected text in `previousFocus`, when it was a text field being edited.
    @ObservationIgnored private var previousSelection: NSRange?
    /// True when a row led somewhere else, whose page decides what gets the keyboard.
    @ObservationIgnored private var movedOn = false
    /// Where the pointer last was, so a row that opens or scrolls under a
    /// still pointer doesn't take the selection from the arrow keys.
    @ObservationIgnored private var pointer = NSEvent.mouseLocation

    init(app: AppModel, client: YarvisClient, window: NSWindow?) {
        self.app = app
        previousFocus = focusedView(in: window)
        if let field = previousFocus as? NSTextField { previousSelection = field.currentEditor()?.selectedRange }
        let read = app.quickSwitchLists
        let workspaces = app.workspaces?.workspaces ?? []
        let reviews = app.review?.workspaces ?? []
        // A page's empty list may only mean it hasn't been read yet.
        state = QuickSwitchState(pages: Section.allCases.map { ($0.rawValue, $0.title) },
                                 recent: app.recentPlaces.places, onScreen: app.placeOnScreen,
                                 workspaces: workspaces.isEmpty ? read.workspaces : workspaces,
                                 reviews: reviews.isEmpty ? read.reviews : reviews)
        keys.window = window
        keys.install(self)
        Task { await load(client) }
    }

    private func load(_ client: YarvisClient) async {
        async let workspaceRead = result { try await client.workspaceList(badges: false) }
        async let reviewRead = result { try await client.reviewWorkspaces() }
        let (workspaces, reviews) = await (workspaceRead, reviewRead)
        state.finishLoading(workspaces: workspaces, reviews: reviews)
        app.keepQuickSwitchLists(workspaces: try? workspaces.get(), reviews: try? reviews.get(), from: client)
    }

    /// Gives the keyboard back to whatever had it, unless a row led somewhere
    /// else or that view is gone or hidden.
    func restoreFocus() {
        guard !movedOn, let previousFocus, !previousFocus.isHiddenOrHasHiddenAncestor,
              let window = previousFocus.window else { return }
        window.makeFirstResponder(previousFocus)
        // Focusing a text field selects all of it, so the next key would replace a draft.
        if let previousSelection { (previousFocus as? NSTextField)?.currentEditor()?.selectedRange = previousSelection }
    }

    /// `view` tried to take the keyboard while the switcher was open. It gets
    /// it on closing if the view that had it is gone, as when a page changed.
    func tookFocus(_ view: NSView?) {
        guard previousFocus?.window == nil else { return }
        previousFocus = view
        previousSelection = nil
    }

    var isClosed: Bool { app.quickSwitch !== self }

    func close() {
        app.closeQuickSwitch(self)
    }

    func choose(_ item: SwitchItem) {
        movedOn = !isOnScreen(item.target)
        close()
        switch item.target {
        case .workspace(let id): app.openWorkspace(id: id)
        case .review(let id, let prId): app.openReview(OpenReviewRequest(workspaceId: id, prId: prId))
        case .tab(let id): if let page = Section(rawValue: id) { app.section = page }
        }
    }

    private func isOnScreen(_ target: SwitchTarget) -> Bool {
        switch target {
        case .workspace(let id): app.placeOnScreen == RecentPlace(.workspace, id: id)
        case .review(let id, let prId): prId == nil && app.placeOnScreen == RecentPlace(.review, id: id)
        case .tab(let id): app.section.rawValue == id
        }
    }

    func pointerMoved(over index: Int) {
        let now = NSEvent.mouseLocation
        guard now != pointer else { return }
        pointer = now
        state.select(index)
    }

    /// True when the key was one of the switcher's.
    func handle(keyCode: UInt16) -> Bool {
        switch Int(keyCode) {
        case kVK_Escape: close()
        case kVK_DownArrow: state.move(by: 1)
        case kVK_UpArrow: state.move(by: -1)
        case kVK_Return, kVK_ANSI_KeypadEnter: if let row = state.activeRow { choose(row) }
        // Tab would move the keyboard to the page behind.
        case kVK_Tab: break
        default: return false
        }
        return true
    }
}

private func result<T: Sendable>(_ read: @Sendable () async throws -> T) async -> Result<T, Error> {
    do { return .success(try await read()) } catch { return .failure(error) }
}

/// The view holding `window`'s keyboard focus. A text field being edited lends
/// focus to the window's shared field editor, so the field itself is returned.
@MainActor
private func focusedView(in window: NSWindow?) -> NSView? {
    if let editor = window?.firstResponder as? NSTextView, editor.isFieldEditor { return editor.delegate as? NSView }
    return window?.firstResponder as? NSView
}

/// The search panel over the main window: type a few words of a workspace's
/// name or a PR's title, and Return goes there.
struct QuickSwitcherView: View {
    @Bindable var model: QuickSwitchModel

    var body: some View {
        GeometryReader { geo in
            ZStack(alignment: .top) {
                Color.black.opacity(0.4)
                    .contentShape(Rectangle())
                    .onTapGesture { model.close() }
                    .accessibilityLabel("Close quick switcher")
                    .accessibilityAddTraits(.isButton)
                panel(listHeight: max(80, geo.size.height * 0.7 - Self.chromeAllowance))
                    .frame(width: min(640, geo.size.width * 0.92))
                    .padding(.top, geo.size.height * 0.15)
            }
        }
        .background(WindowReader { window in if let window { model.keys.window = window } })
        .onDisappear {
            model.keys.remove()
            model.close()
            // After SwiftUI has finished removing the search field, which clears the focus.
            DispatchQueue.main.async { [model] in model.restoreFocus() }
        }
    }

    /// Room for the search field, an error, the hint and the padding around the list.
    private static let chromeAllowance: CGFloat = 130

    private func panel(listHeight: CGFloat) -> some View {
        let rows = model.state.rows
        let active = model.state.activeIndex(count: rows.count)
        return VStack(alignment: .leading, spacing: 12) {
            QuickSwitchField(text: $model.state.query, prompt: "Search workspaces, reviews, PRs and views…",
                             keys: model.keys)
            if let error = model.state.error {
                Text("Some workspaces couldn't be loaded: \(error)").font(.caption).foregroundStyle(.orange)
            }
            if rows.isEmpty {
                Text(model.state.loading ? "Loading…" : "Nothing matches that.")
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 24)
            } else {
                ScrollViewReader { scroll in
                    FittedScrollView(maxHeight: listHeight) {
                        VStack(spacing: 2) {
                            ForEach(Array(rows.enumerated()), id: \.element.id) { index, row in
                                QuickSwitchRow(row: row, active: index == active) { model.choose(row) }
                                    .onContinuousHover { phase in
                                        if case .active = phase { model.pointerMoved(over: index) }
                                    }
                            }
                        }
                    }
                    .onChange(of: rows[active].id) { _, id in scroll.scrollTo(id) }
                    // Typing can move the selected row without changing which one it is.
                    .onChange(of: active) { _, index in scroll.scrollTo(rows[index].id) }
                }
            }
            Text("↑↓ to move · Enter to open · Esc to close").font(.caption).foregroundStyle(.tertiary)
        }
        .padding(16)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 12))
        .overlay(RoundedRectangle(cornerRadius: 12).strokeBorder(.quaternary))
        .shadow(radius: 20)
        .accessibilityElement(children: .contain)
        .accessibilityLabel("Quick switcher")
    }
}

private struct QuickSwitchRow: View {
    let row: SwitchItem
    let active: Bool
    let choose: () -> Void

    var body: some View {
        Button(action: choose) {
            HStack(spacing: 12) {
                Text(row.label).font(.caption).foregroundStyle(.secondary).frame(width: 72, alignment: .leading)
                VStack(alignment: .leading, spacing: 1) {
                    Text(row.title).lineLimit(1)
                    if !row.subtitle.isEmpty {
                        Text(row.subtitle).font(.caption).foregroundStyle(.secondary).lineLimit(1)
                    }
                }
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 5)
            .background(active ? AnyShapeStyle(Color.accentColor.opacity(0.2)) : AnyShapeStyle(.clear),
                        in: RoundedRectangle(cornerRadius: 6))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(active ? .isSelected : [])
    }
}

/// The search field. An AppKit one, so `QuickSwitchKeys` can tell it from a
/// field on the page behind.
private struct QuickSwitchField: NSViewRepresentable {
    @Binding var text: String
    let prompt: String
    let keys: QuickSwitchKeys

    func makeNSView(context: Context) -> NSTextField {
        let field = NSTextField(string: text)
        field.placeholderString = prompt
        field.font = .preferredFont(forTextStyle: .title3)
        field.bezelStyle = .roundedBezel
        field.usesSingleLineMode = true
        field.cell?.isScrollable = true
        field.setContentHuggingPriority(.required, for: .vertical)
        field.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        field.setAccessibilityLabel(prompt)
        field.delegate = context.coordinator
        keys.field = field
        DispatchQueue.main.async { [keys] in keys.holdFocus() }
        return field
    }

    func updateNSView(_ field: NSTextField, context: Context) {
        context.coordinator.text = $text
        if field.stringValue != text { field.stringValue = text }
    }

    func makeCoordinator() -> Coordinator { Coordinator(text: $text) }

    @MainActor
    final class Coordinator: NSObject, NSTextFieldDelegate {
        var text: Binding<String>

        init(text: Binding<String>) { self.text = text }

        func controlTextDidChange(_ notification: Notification) {
            if let field = notification.object as? NSTextField { text.wrappedValue = field.stringValue }
        }
    }
}

/// The switcher's keys, watched before the search field sees them, since the
/// field would take the arrows and Return for itself. It also keeps the
/// keyboard in the search field: a terminal that loads behind the panel takes
/// the focus, and what's typed next would go to its shell or agent.
@MainActor
final class QuickSwitchKeys {
    private static weak var current: QuickSwitchKeys?

    /// True from the summon until the panel is gone, so also before the search
    /// field is drawn. `ApprovalKeys` checks it, since its monitor may see a key first.
    static func areActive(in window: NSWindow) -> Bool {
        guard let current else { return false }
        return current.monitor != nil && current.window === window
    }

    weak var window: NSWindow? {
        didSet { if window !== oldValue { watchFocus() } }
    }
    weak var field: NSTextField?
    private weak var model: QuickSwitchModel?
    private var focusWatch: NSKeyValueObservation?
    // Read in deinit, which isn't on the main actor; only the main actor writes it.
    nonisolated(unsafe) private var monitor: Any?

    func install(_ model: QuickSwitchModel) {
        guard monitor == nil else { return }
        self.model = model
        Self.current = self
        monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            MainActor.assumeIsolated { self?.handle(event) ?? false } ? nil : event
        }
    }

    func remove() {
        if let monitor { NSEvent.removeMonitor(monitor) }
        monitor = nil
        focusWatch = nil
    }

    deinit {
        if let monitor { NSEvent.removeMonitor(monitor) }
    }

    private func watchFocus() {
        focusWatch = window?.observe(\.firstResponder) { [weak self] _, _ in
            // Later, since the change is still under way: a text field hands over to its editor next.
            DispatchQueue.main.async { self?.holdFocus() }
        }
    }

    /// Puts the keyboard in the search field if anything else has it.
    func holdFocus() {
        guard monitor != nil, let window, let field, field.window === window else { return }
        let focused = focusedView(in: window)
        guard focused !== field else { return }
        model?.tookFocus(focused)
        window.makeFirstResponder(field)
        // Focusing a text field selects all of it, so the next key would replace the query.
        field.currentEditor()?.selectedRange = NSRange(location: (field.stringValue as NSString).length, length: 0)
    }

    private func handle(_ event: NSEvent) -> Bool {
        guard let model, let window, event.window === window, window.attachedSheet == nil else { return false }
        if model.isClosed {
            // Closed before the panel was drawn, so its `onDisappear` never comes.
            guard field != nil else {
                remove()
                return false
            }
            return true
        }
        holdFocus()
        let modifiers = event.modifierFlags.intersection([.command, .control, .option, .shift])
        // Shift with an arrow selects text in the search field.
        let isArrow = [kVK_UpArrow, kVK_DownArrow].contains(Int(event.keyCode))
        guard modifiers.isEmpty || (modifiers == .shift && !isArrow),
              // Text an input method is still composing gets the key instead.
              (window.firstResponder as? NSTextView)?.hasMarkedText() != true else { return false }
        guard model.handle(keyCode: event.keyCode) else {
            guard field?.window !== window else { return false }
            // The search field isn't up yet, so the view behind would get this key.
            if let typed = event.characters, isPrintable(typed) { model.state.query += typed }
            return true
        }
        // The key may have closed the switcher. Held down, its repeats would go to the view behind.
        if model.isClosed { RepeatSwallower.start(keyCode: event.keyCode) }
        return true
    }
}

/// False for Delete and the like, and for function keys, which AppKit reports
/// as characters in U+F700 to U+F8FF.
private func isPrintable(_ typed: String) -> Bool {
    typed.unicodeScalars.allSatisfy {
        !CharacterSet.controlCharacters.contains($0) && !(0xF700...0xF8FF).contains($0.value)
    }
}

/// Drops the repeats of a key that's still held down, until it is let go.
@MainActor
private final class RepeatSwallower {
    private static var current: RepeatSwallower?
    private var monitor: Any?

    static func start(keyCode: UInt16) {
        current?.stop()
        let swallower = RepeatSwallower()
        swallower.monitor = NSEvent.addLocalMonitorForEvents(matching: [.keyDown, .keyUp]) { [weak swallower] event in
            guard event.keyCode == keyCode else { return event }
            if event.type == .keyDown, event.isARepeat { return nil }
            MainActor.assumeIsolated { swallower?.stop() }
            return event
        }
        current = swallower
    }

    private func stop() {
        if let monitor { NSEvent.removeMonitor(monitor) }
        monitor = nil
        if Self.current === self { Self.current = nil }
    }
}
