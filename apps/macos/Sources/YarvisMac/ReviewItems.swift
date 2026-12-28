import AppKit
import Observation
import SwiftUI
import YarvisClient

/// What the review shortcuts stop at.
enum ReviewItemID: Hashable {
    case draft(String)
    case finding(String)
    /// The Decision panel of a PR. Opened by its own key, not stepped to.
    case decision(String)
}

/// The buttons of an item that a key may press. Never one that posts or submits.
enum ReviewItemControl: Hashable {
    case accept, drop, edit
}

/// The review shortcuts' place in a workspace: the item they act on, and the
/// items on screen with the buttons each one shows.
@MainActor @Observable
final class ReviewItems {
    private(set) var focused: ReviewItemID?
    /// An item whose form a key just opened, so the form takes the keyboard.
    var typeInto: ReviewItemID?
    @ObservationIgnored private var anchors: [ReviewItemID: WeakAnchor] = [:]
    @ObservationIgnored private var showing: Task<Void, Never>?
    @ObservationIgnored fileprivate var cursor: DraftCursor?
    @ObservationIgnored fileprivate var lastFinding: (tab: String, id: ReviewItemID, place: Int?)?
    /// Steps pressed while the drafts load (true is forward), taken together once they have.
    @ObservationIgnored fileprivate var pendingSteps: [Bool] = []

    private struct WeakAnchor {
        weak var view: ReviewItemAnchor?
    }

    fileprivate func register(_ view: ReviewItemAnchor, was old: ReviewItemID?) {
        if let old, old != view.id, anchors[old]?.view === view { anchors[old] = nil }
        if let id = view.id { anchors[id] = WeakAnchor(view: view) }
    }

    /// The item's view, while it shows in `tab`.
    fileprivate func anchor(_ id: ReviewItemID, in tab: String?) -> ReviewItemAnchor? {
        guard let view = anchors[id]?.view, view.window != nil, view.tab == tab,
              !view.isHiddenOrHasHiddenAncestor else { return nil }
        return view
    }

    /// The report items on screen in reading order. One in a closed row has no view.
    fileprivate func findings(in tab: String) -> [ReviewItemID] {
        anchors.keys
            .compactMap { id -> (id: ReviewItemID, frame: NSRect)? in
                guard case .finding = id, let view = anchor(id, in: tab) else { return nil }
                return (id, view.convert(view.bounds, to: nil))
            }
            // Window coordinates run upwards.
            .sorted { ($1.frame.maxY, $0.frame.minX) < ($0.frame.maxY, $1.frame.minX) }
            .map(\.id)
    }

    func clearFocus() {
        showing?.cancel()
        focused = nil
        typeInto = nil
    }

    /// Keeps the focus only on an item in `tab`, the one just made active.
    func activated(_ tab: String?) {
        if let focused, anchor(focused, in: tab) == nil { clearFocus() }
    }

    /// Moves to the item under a click, or to none. `tabs` are the ones
    /// showing; the answer is the one the item is in.
    func clicked(at point: NSPoint, in window: NSWindow, tabs: [String]) -> String? {
        var hit: (id: ReviewItemID, tab: String)?
        for tab in tabs {
            for id in anchors.keys {
                if case .decision = id { continue }
                guard let view = anchor(id, in: tab), view.window === window,
                      view.visibleRect.contains(view.convert(point, from: nil)) else { continue }
                hit = (id, tab)
            }
        }
        if hit?.id != focused {
            clearFocus()
            focused = hit?.id
        }
        return hit?.tab
    }

    /// Focuses an item and scrolls it into view, waiting for it: its tab may
    /// still be loading, and a row that just opened hasn't got its height yet.
    fileprivate func show(_ id: ReviewItemID, in tab: String) {
        clearFocus()
        focused = id
        showing = Task {
            // In view for three checks running: a row that just opened can still move it.
            var settled = 0
            // As long as the web waits for a tab to load what it wants to focus.
            for _ in 0..<100 {
                if let view = anchor(id, in: tab) {
                    if view.isInView { settled += 1 } else { settled = 0 }
                    view.scrollToVisible(view.bounds)
                    if settled == 3 { return }
                }
                try? await Task.sleep(for: .milliseconds(50))
                if Task.isCancelled { return }
            }
        }
    }
}

/// Marks where an item is and what its buttons do, for the shortcuts to find.
private final class ReviewItemAnchor: NSView {
    var id: ReviewItemID?
    var tab = ""
    var controls: [ReviewItemControl: () -> Void] = [:]

    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    /// Whether any of it shows.
    var isInView: Bool { !visibleRect.isEmpty }
}

private struct ReviewItemAnchorView: NSViewRepresentable {
    let items: ReviewItems
    let id: ReviewItemID
    let tab: String
    let controls: [ReviewItemControl: () -> Void]

    func makeNSView(context: Context) -> ReviewItemAnchor { ReviewItemAnchor() }

    func updateNSView(_ view: ReviewItemAnchor, context: Context) {
        let old = view.id
        view.id = id
        view.tab = tab
        view.controls = controls
        items.register(view, was: old)
    }
}

private struct ReviewItemOutline: View {
    let items: ReviewItems
    let id: ReviewItemID

    var body: some View {
        if items.focused == id {
            RoundedRectangle(cornerRadius: 8).strokeBorder(Color.accentColor, lineWidth: 2)
                .allowsHitTesting(false)
        }
    }
}

extension View {
    /// Makes this a stop for the review shortcuts, outlined while it has the
    /// focus. `controls` holds only the buttons it shows enabled, and `tab` is
    /// the id of the tab it is in.
    func reviewItem(_ id: ReviewItemID, in items: ReviewItems, tab: String,
                    controls: [ReviewItemControl: () -> Void] = [:]) -> some View {
        background(ReviewItemAnchorView(items: items, id: id, tab: tab, controls: controls))
            .overlay { ReviewItemOutline(items: items, id: id) }
    }

    /// A stop in the report, taking its buttons from the `ReviewItemActions` in it.
    func reviewFinding(_ ctx: ReviewReportContext) -> some View { modifier(ReviewFindingStop(ctx: ctx)) }
}

/// The buttons a report item's actions show enabled, passed up to its stop.
struct ReviewItemControls: PreferenceKey {
    static var defaultValue: [ReviewItemControl: () -> Void] { [:] }
    static func reduce(value: inout [ReviewItemControl: () -> Void], nextValue: () -> [ReviewItemControl: () -> Void]) {
        value.merge(nextValue()) { first, _ in first }
    }
}

private struct ReviewFindingStop: ViewModifier {
    let ctx: ReviewReportContext
    /// One change can be listed twice, so what an item says can't name its stop.
    @State private var id = UUID().uuidString

    func body(content: Content) -> some View {
        let items = ctx.context.workspace.items
        let tab = ReviewTabSpec(kind: .verification, prId: ctx.context.pr.prId).id
        content
            .backgroundPreferenceValue(ReviewItemControls.self) {
                ReviewItemAnchorView(items: items, id: .finding(id), tab: tab, controls: $0)
            }
            // Outside the row, which has no padding of its own.
            .overlay { ReviewItemOutline(items: items, id: .finding(id)).padding(-5) }
    }
}

// MARK: Running the shortcuts

extension ReviewWorkspaceModel {
    /// On the Verification tab the shortcuts step through the report; anywhere
    /// else, through the front PR's drafts, opening each one's file.
    func run(_ shortcut: ReviewItemShortcut) {
        switch shortcut {
        case .nextItem, .prevItem:
            let forward = shortcut == .nextItem
            if let tab = layout.activeTab, tab.kind == .verification {
                stepToFinding(in: tab.id, forward: forward)
            } else {
                Task { await stepToDraft(forward: forward) }
            }
        case .accept: press(.accept)
        case .drop: press(.drop)
        case .edit: press(.edit)
        case .viewedNext:
            guard let tab = layout.activeTab, tab.kind == .diff, let path = tab.path else { return }
            viewedAndNext(prId: tab.prId, path: path)
        case .decision:
            guard let prId = frontPrId else { return }
            let spec = ReviewTabSpec(kind: .verification, prId: prId)
            openTab(spec)
            items.show(.decision(prId), in: spec.id)
        }
    }

    /// Marks a file viewed and opens the next unviewed one, if there is one.
    func viewedAndNext(prId: String, path: String) {
        guard let pr = prs[prId], pr.changedByPath[path] != nil else { return }
        let viewed = pr.viewed ?? []
        if !viewed.contains(path) { pr.setViewed(path, true) }
        if let next = nextUnviewed(order: pr.fileOrder, after: path, viewed: viewed) {
            openTab(.diff(prId: prId, path: next))
        }
    }

    private func stepToFinding(in tab: String, forward: Bool) {
        let shown = items.findings(in: tab)
        // Another PR's report starts from its first item.
        let last = items.lastFinding?.tab == tab ? items.lastFinding : nil
        var from = last?.id
        if case .finding? = items.focused { from = items.focused }
        guard let next = stepFinding(shown, from: from, place: last?.place, forward: forward) else { return }
        items.lastFinding = (tab, next, shown.firstIndex(of: next))
        items.show(next, in: tab)
    }

    private func stepToDraft(forward: Bool) async {
        guard let prId = frontPrId, let pr = prs[prId] else { return }
        let leaving = items.focused
        // A draft being left must not take an accept or drop meant for the next one.
        items.clearFocus()
        items.pendingSteps.append(forward)
        guard items.pendingSteps.count == 1 else { return }
        let from = layout.activeTab?.id
        let drafts: [ReviewDraft]
        do {
            drafts = try await pr.draftsToStep()
            error = nil
        } catch {
            items.pendingSteps = []
            if !stopped { self.error = error.localizedDescription }
            return
        }
        let steps = items.pendingSteps
        items.pendingSteps = []
        // The reader went on to something else while the drafts loaded.
        guard !stopped, frontPrId == prId, layout.activeTab?.id == from, items.focused == nil else { return }
        var focused: String?
        if case .draft(let id)? = leaving { focused = id }
        let cursor = takeDraftSteps(steps, drafts: drafts, cursor: items.cursor, focused: focused, paths: pr.fileOrder,
                                    path: layout.activeTab.flatMap { $0.kind == .diff ? $0.path : nil })
        guard let cursor, let next = drafts.first(where: { $0.id == cursor.id }) else { return }
        items.cursor = cursor
        let spec = ReviewTabSpec.diff(prId: prId, path: next.path, revealLine: next.line)
        openTab(spec)
        items.show(.draft(next.id), in: spec.id)
    }

    private func press(_ control: ReviewItemControl) {
        guard let id = items.focused, let tab = layout.activeTab, let view = items.anchor(id, in: tab.id) else { return }
        // Scrolled away since: show what the key is about to act on first.
        guard view.isInView else {
            view.scrollToVisible(view.bounds)
            return
        }
        guard let action = view.controls[control] else { return }
        if control == .drop, case .draft(let draftId) = id { keepPlace(of: draftId, prId: tab.prId) }
        // It may leave the list, so the next step goes on from where it was.
        if case .finding = id { items.lastFinding = (tab.id, id, items.findings(in: tab.id).firstIndex(of: id)) }
        if control == .edit { items.typeInto = id }
        action()
    }

    /// Keeps the place of a draft about to be dropped, for the next step to go on from.
    private func keepPlace(of draftId: String, prId: String) {
        guard let pr = prs[prId] else { return }
        let drafts = draftsInFileOrder(pr.drafts.value?.drafts ?? [], paths: pr.fileOrder, headSha: pr.pr.headSha)
        guard let draft = drafts.first(where: { $0.id == draftId }) else { return }
        items.cursor = DraftCursor(id: draftId, path: draft.path, order: drafts.map(\.id))
    }
}
