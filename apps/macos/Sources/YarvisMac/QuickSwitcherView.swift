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
    /// What had the keyboard when the switcher opened.
    @ObservationIgnored private weak var previousFocus: NSView?
    @ObservationIgnored private var chose = false
    /// Where the pointer last was, so a row that opens or scrolls under a
    /// still pointer doesn't take the selection from the arrow keys.
    @ObservationIgnored private var pointer = NSEvent.mouseLocation

    init(app: AppModel, client: YarvisClient, window: NSWindow?) {
        self.app = app
        previousFocus = focusedView(in: window)
        state = QuickSwitchState(pages: Section.allCases.map { ($0.rawValue, $0.title) },
                                 recent: app.recentPlaces.places, onScreen: app.placeOnScreen,
                                 workspaces: app.workspaces?.workspaces ?? [], reviews: app.review?.workspaces ?? [])
        Task { await load(client) }
    }

    private func load(_ client: YarvisClient) async {
        async let workspaces = result { try await client.workspaceList(badges: false) }
        async let reviews = result { try await client.reviewWorkspaces() }
        await state.finishLoading(workspaces: workspaces, reviews: reviews)
    }

    /// Gives the keyboard back to whatever had it, unless a row was chosen or
    /// that view has gone.
    func restoreFocus() {
        guard !chose, let previousFocus, let window = previousFocus.window else { return }
        window.makeFirstResponder(previousFocus)
    }

    func close() {
        app.closeQuickSwitch(self)
    }

    func choose(_ item: SwitchItem) {
        chose = true
        close()
        switch item.target {
        case .workspace(let id): app.openWorkspace(id: id)
        case .review(let id, let prId): app.openReview(OpenReviewRequest(workspaceId: id, prId: prId))
        case .tab(let id): if let page = Section(rawValue: id) { app.section = page }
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
    @State private var keys = QuickSwitchKeys()
    @FocusState private var focused: Bool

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
        .background(WindowReader { keys.window = $0 })
        .onAppear {
            keys.install(model)
            focused = true
        }
        .onDisappear {
            keys.remove()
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
            TextField("Search workspaces, reviews, PRs and views…", text: $model.state.query)
                .textFieldStyle(.roundedBorder)
                .font(.title3)
                .focused($focused)
                .accessibilityLabel("Search workspaces, reviews, PRs and views")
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

/// The switcher's keys, watched before the search field sees them, since the
/// field would take the arrows and Return for itself.
@MainActor
private final class QuickSwitchKeys {
    weak var window: NSWindow?
    private var monitor: Any?

    func install(_ model: QuickSwitchModel) {
        guard monitor == nil else { return }
        monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self, weak model] event in
            MainActor.assumeIsolated {
                guard let self, let model else { return false }
                return self.handle(event, model)
            } ? nil : event
        }
    }

    func remove() {
        if let monitor { NSEvent.removeMonitor(monitor) }
        monitor = nil
    }

    private func handle(_ event: NSEvent, _ model: QuickSwitchModel) -> Bool {
        let modifiers = event.modifierFlags.intersection([.command, .control, .option, .shift])
        // Shift with an arrow selects text in the search field.
        let isArrow = [kVK_UpArrow, kVK_DownArrow].contains(Int(event.keyCode))
        guard let window, event.window === window, window.attachedSheet == nil,
              modifiers.isEmpty || (modifiers == .shift && !isArrow),
              // Text an input method is still composing gets the key instead.
              (window.firstResponder as? NSTextView)?.hasMarkedText() != true else { return false }
        return model.handle(keyCode: event.keyCode)
    }
}
