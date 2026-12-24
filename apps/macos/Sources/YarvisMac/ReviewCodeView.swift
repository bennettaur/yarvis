import AppKit
import SwiftUI
import YarvisClient

/// Something that hangs below a line: its comment threads and composer, its
/// questions and answers, or the comments drafted for it.
struct CodeAnnotationSlot: Hashable {
    enum Kind: Hashable { case comment, insight, draft }
    var kind: Kind
    var side: DiffSide
    var line: Int

    var id: String { "\(kind):\(side.rawValue):\(line)" }
}

/// What the find bar is looking for, and which match it's on. `index`
/// counts up and down freely; the view wraps it round the match count.
struct CodeFind: Equatable {
    var query: String
    var index: Int
}

/// A gutter action on one line or a selected range.
struct CodeLineAction: Equatable {
    enum Kind { case comment, ask }
    var kind: Kind
    var side: DiffSide
    var startLine: Int
    var endLine: Int
    /// Shift-click: stretch the open composer to this line.
    var extend = false
}

/// A request to scroll a line into view; a new `key` scrolls again.
struct CodeReveal: Equatable {
    var line: Int
    var key: Int
}

/// Go to definition and find references for a code view.
struct CodeSymbols {
    enum Outcome {
        case matches([ReviewSymbolMatch])
        case message(String)
    }

    var search: @MainActor (_ kind: ReviewSymbolKind, _ word: String, _ line: Int?) async -> Outcome
    var open: @MainActor (ReviewSymbolMatch) -> Void
}

/// A read-only code view for a whole file or a diff, built on `NSTableView`
/// so a file of thousands of lines lays out and scrolls lazily. Code rows are
/// drawn, wrapped at the view's width; what hangs below a line is SwiftUI.
struct ReviewCodeView: NSViewRepresentable {
    let document: ReviewCodeDocument
    var folded = false
    var slots: [CodeAnnotationSlot] = []
    var marks: [Int: ReviewLineMark] = [:]
    var reveal: CodeReveal?
    var annotation: @MainActor (CodeAnnotationSlot) -> AnyView = { _ in AnyView(EmptyView()) }
    var onLineAction: (@MainActor (CodeLineAction) -> Void)?
    /// False where there's no one to ask: the gutter offers comments only.
    var canAsk = true
    var symbols: CodeSymbols?
    var find: CodeFind?
    /// Told how many matches `find` has whenever that changes.
    var onFindCount: (@MainActor (Int) -> Void)?
    /// False while the tab is hidden: updates are ignored until it shows again.
    var active = true
    /// A click on a line number comments there (shift-click stretches the
    /// open comment) instead of selecting the line.
    var commentsOnNumberClick = false
    /// The lines the open comment composer covers, to shade them.
    var composing: CommentTarget?
    /// For a code view stacked in a page that scrolls: it doesn't scroll
    /// itself, and tells `onContentHeight` how tall to make it.
    var fitsContent = false
    var onContentHeight: (@MainActor (CGFloat) -> Void)?

    func makeCoordinator() -> CodeViewCoordinator { CodeViewCoordinator() }

    func makeNSView(context: Context) -> NSScrollView {
        let scroll = CodeScrollView()
        scroll.passesScroll = fitsContent
        scroll.hasVerticalScroller = !fitsContent
        scroll.hasHorizontalScroller = false
        scroll.autohidesScrollers = true
        scroll.drawsBackground = true
        scroll.backgroundColor = .textBackgroundColor
        let table = CodeTableView()
        table.coordinator = context.coordinator
        let column = NSTableColumn(identifier: NSUserInterfaceItemIdentifier("code"))
        column.resizingMask = .autoresizingMask
        table.addTableColumn(column)
        table.headerView = nil
        table.style = .plain
        table.intercellSpacing = .zero
        table.selectionHighlightStyle = .none
        table.gridStyleMask = []
        table.backgroundColor = .textBackgroundColor
        table.columnAutoresizingStyle = .uniformColumnAutoresizingStyle
        table.usesAutomaticRowHeights = false
        table.dataSource = context.coordinator
        table.delegate = context.coordinator
        scroll.documentView = table
        context.coordinator.attach(table: table, scroll: scroll)
        return scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        (scroll as? CodeScrollView)?.passesScroll = fitsContent
        context.coordinator.update(self)
    }

    static func dismantleNSView(_ scroll: NSScrollView, coordinator: CodeViewCoordinator) {
        coordinator.detach()
    }
}

// MARK: - Layout

/// Where things sit across one row: one lane for a file or a unified diff,
/// two side by side for a split diff.
struct CodeLane {
    var side: DiffSide
    var x: CGFloat
    var width: CGFloat
    /// One number column, or old and new for a unified diff.
    var numberXs: [CGFloat]
    var actionsX: CGFloat
    var markerX: CGFloat?
    var textX: CGFloat
    var columns: Int
}

@MainActor
struct CodeMetrics {
    static let font = NSFont.monospacedSystemFont(ofSize: 11.5, weight: .regular)
    static let charWidth: CGFloat = ("M" as NSString).size(withAttributes: [.font: font]).width
    static let lineHeight: CGFloat = ceil(font.ascender - font.descender + font.leading) + 3
    static let actionWidth: CGFloat = 38
    static let markerWidth: CGFloat = charWidth + 6
    static let foldHeight: CGFloat = 26
    /// A line's drafts closed. Known before the row is measured, so the code
    /// doesn't move when drafts arrive or scroll into view.
    static let draftRowHeight: CGFloat = 24
    static let annotationPadding: CGFloat = 4
    /// Wide enough that thread text stays readable on a wide window.
    static let maxAnnotationWidth: CGFloat = 820
}

// MARK: - Coordinator

@MainActor
final class CodeViewCoordinator: NSObject, NSTableViewDataSource, NSTableViewDelegate {
    enum Row: Equatable {
        case pair(Int)
        case fold(id: Int, hidden: Int)
        case annotation(CodeAnnotationSlot)
    }

    private(set) weak var table: CodeTableView?
    private weak var scroll: NSScrollView?
    private var frameObserver: NSObjectProtocol?

    private(set) var view: ReviewCodeView?
    var document: ReviewCodeDocument? { view?.document }
    private(set) var rows: [Row] = []
    private var reveals: [Int: FoldReveal] = [:]
    private var revealedKey: Int?
    private var pendingReveal: Int?
    private(set) var lanes: [CodeLane] = []
    private var laneWidth: CGFloat = 0
    /// Measured SwiftUI heights by slot id.
    private var heights: [String: CGFloat] = [:]
    /// One host per slot for as long as the slot exists, so a reload or a
    /// scroll away never drops what's typed in its composer.
    private var hosts: [CodeAnnotationSlot: CodeHostRowView] = [:]
    private var foldHosts: [Int: CodeHostRowView] = [:]
    /// What the rows were last built from, so an update that changes none
    /// of it skips rebuilding them.
    private var rowInputs: RowInputs?

    private struct RowInputs: Equatable {
        var document: String
        var folded: Bool
        var slots: [CodeAnnotationSlot]
        var reveal: CodeReveal?
        var findPair: Int?
    }

    private var oldSpans: [[SyntaxSpan]]?
    private var newSpans: [[SyntaxSpan]]?
    private var texts: [String: NSAttributedString] = [:]

    /// The find bar's matches in the order the rows show them.
    private var matches: [(side: DiffSide, match: LineMatch)] = []
    private var matchesFor: String?
    private var currentMatch: Int?
    private var matchesByLine: [String: [(match: LineMatch, current: Bool)]] = [:]

    var selection: CodeLineRange? { didSet { if selection != oldValue { redrawCode() } } }
    /// The range being dragged from a line's "+" (or its number, where that
    /// comments). The composer opens when the button comes up: opened during
    /// the drag, it would sit in the pointer's path.
    var commentDrag: CodeLineRange? { didSet { if commentDrag != oldValue { redrawCode() } } }
    var hover: (row: Int, side: DiffSide)?
    /// Where the last plain click landed, for F12 and the context menu.
    var caret: (side: DiffSide, line: Int, offset: Int)?
    private var popover: NSPopover?
    private var symbolSearch: Task<Void, Never>?

    func attach(table: CodeTableView, scroll: NSScrollView) {
        self.table = table
        self.scroll = scroll
        scroll.contentView.postsFrameChangedNotifications = true
        frameObserver = NotificationCenter.default.addObserver(
            forName: NSView.frameDidChangeNotification, object: scroll.contentView, queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated { self?.widthChanged() }
        }
    }

    func detach() {
        if let frameObserver { NotificationCenter.default.removeObserver(frameObserver) }
        symbolSearch?.cancel()
        popover?.close()
    }

    func update(_ next: ReviewCodeView) {
        // A hidden tab keeps what it showed; it catches up when shown again.
        guard next.active else { return }
        let previous = view
        view = next
        let documentChanged = previous?.document.id != next.document.id
        if documentChanged {
            reveals = [:]
            pageReveal = nil
            selection = nil
            commentDrag = nil
            caret = nil
            texts = [:]
            oldSpans = nil
            newSpans = nil
            matchesFor = nil
            foldHosts = [:]
            layoutLanes(force: true)
            highlight(next.document)
        }
        if let reveal = next.reveal, reveal.key != revealedKey {
            revealedKey = reveal.key
            pendingReveal = reveal.line
        }
        let findMoved = updateFind(next.find)
        let inputs = RowInputs(document: next.document.id, folded: next.folded, slots: next.slots,
                               reveal: next.reveal, findPair: currentMatchPair)
        if inputs != rowInputs {
            rowInputs = inputs
            let newRows = buildRows()
            if newRows != rows || documentChanged {
                rows = newRows
                let live = Set(next.slots)
                hosts = hosts.filter { live.contains($0.key) }
                table?.reloadData()
            } else {
                refreshAnnotations()
            }
        } else {
            refreshAnnotations()
        }
        if previous?.marks != next.marks || previous?.composing != next.composing || findMoved { redrawCode() }
        if findMoved, let pair = currentMatchPair { scrollTo(pair: pair) }
        applyPendingReveal()
    }

    // MARK: Find

    /// Recomputes the matches when the query or document changed and moves
    /// to the asked-for one. True when what's highlighted changed.
    private func updateFind(_ find: CodeFind?) -> Bool {
        guard let doc = document else { return false }
        let query = find?.query ?? ""
        let key = "\(doc.id)\u{0}\(query)"
        var changed = false
        if matchesFor != key {
            matchesFor = key
            matches = findOrdered(query, in: doc)
            changed = true
            let count = matches.count
            if let report = view?.onFindCount {
                DispatchQueue.main.async { report(count) }
            }
        }
        let current = matches.isEmpty ? nil : ((find?.index ?? 0) % matches.count + matches.count) % matches.count
        if current != currentMatch || changed {
            currentMatch = current
            matchesByLine = [:]
            for (i, m) in matches.enumerated() {
                matchesByLine["\(m.side.rawValue):\(m.match.line)", default: []].append((m.match, i == current))
            }
            texts = [:]
            return true
        }
        return false
    }

    /// Matches on the lines the rows show, top to bottom, old side first in a row.
    private func findOrdered(_ query: String, in doc: ReviewCodeDocument) -> [(side: DiffSide, match: LineMatch)] {
        guard !query.isEmpty else { return [] }
        var found: [(pair: Int, side: DiffSide, match: LineMatch)] = []
        for m in findMatches(query, in: doc.new.lines) {
            if let pair = doc.newIndex[m.line] { found.append((pair, .right, m)) }
        }
        if let old = doc.old {
            for m in findMatches(query, in: old.lines) {
                guard let pair = doc.oldIndex[m.line] else { continue }
                // A unified diff shows a shared line once, from the new side.
                if doc.mode == .split || doc.pairs[pair].new == nil { found.append((pair, .left, m)) }
            }
        }
        found.sort { ($0.pair, $0.side.rawValue, $0.match.start) < ($1.pair, $1.side.rawValue, $1.match.start) }
        return Array(found.prefix(maxFindMatches)).map { ($0.side, $0.match) }
    }

    private var currentMatchPair: Int? {
        guard let currentMatch, currentMatch < matches.count, let doc = document else { return nil }
        let m = matches[currentMatch]
        return doc.pairIndex(side: m.side, line: m.match.line)
    }

    /// Scrolls to an asked-for line once the view has its real width, since
    /// row heights (wrapping) depend on it.
    private func applyPendingReveal() {
        guard let line = pendingReveal, let scroll, scroll.contentView.bounds.width > 1, !rows.isEmpty else { return }
        pendingReveal = nil
        DispatchQueue.main.async { [weak self] in self?.scrollTo(line: line) }
    }

    // MARK: Rows

    private func buildRows() -> [Row] {
        guard let view else { return [] }
        let doc = view.document
        var keep = Set<Int>()
        for slot in view.slots {
            if let i = doc.pairIndex(side: slot.side, line: slot.line) { keep.insert(i) }
        }
        if let line = view.reveal?.line, let i = doc.newIndex[line] { keep.insert(i) }
        if let pair = currentMatchPair { keep.insert(pair) }
        let codeRows = view.folded && doc.mode != .file
            ? foldedRows(doc.pairs, keep: keep, reveals: reveals)
            : doc.pairs.indices.map { CodeRow.pair($0) }
        var bySide: [DiffSide: [Int: [CodeAnnotationSlot]]] = [.left: [:], .right: [:]]
        for slot in view.slots { bySide[slot.side]?[slot.line, default: []].append(slot) }
        var out: [Row] = []
        out.reserveCapacity(codeRows.count + view.slots.count)
        for row in codeRows {
            switch row {
            case .fold(let id, let hidden):
                out.append(.fold(id: id, hidden: hidden))
            case .pair(let i):
                out.append(.pair(i))
                let pair = doc.pairs[i]
                if let o = pair.old, doc.mode != .file { out += (bySide[.left]?[o] ?? []).map(Row.annotation) }
                if let n = pair.new { out += (bySide[.right]?[n] ?? []).map(Row.annotation) }
            }
        }
        return out
    }

    func expand(fold id: Int, _ how: FoldExpansion) {
        var r = reveals[id] ?? FoldReveal()
        switch how {
        case .up: r.top += foldExpandStep
        case .down: r.bottom += foldExpandStep
        case .all: r = .all
        }
        reveals[id] = r
        rows = buildRows()
        table?.reloadData()
    }

    enum FoldExpansion { case up, down, all }

    // MARK: Lanes and heights

    private func widthChanged() {
        layoutLanes(force: false)
        revealInPage()
    }

    private func layoutLanes(force: Bool) {
        guard let scroll, let doc = document else { return }
        let width = max(200, scroll.contentView.bounds.width)
        if !force && abs(width - laneWidth) < 0.5 { return }
        let oldColumns = lanes.map(\.columns)
        laneWidth = width
        let cw = CodeMetrics.charWidth
        let digits = max(3, String(max(doc.new.lines.count, doc.old?.lines.count ?? 0)).count)
        let numberWidth = CGFloat(digits) * cw + 12
        func lane(_ side: DiffSide, x: CGFloat, width: CGFloat, numbers: Int, marker: Bool) -> CodeLane {
            let numberXs = (0..<numbers).map { x + CGFloat($0) * numberWidth }
            let actionsX = x + CGFloat(numbers) * numberWidth
            let markerX: CGFloat? = marker ? actionsX + CodeMetrics.actionWidth : nil
            let textX = (markerX.map { $0 + CodeMetrics.markerWidth } ?? actionsX + CodeMetrics.actionWidth)
            let columns = max(10, Int((x + width - textX - 8) / cw))
            return CodeLane(side: side, x: x, width: width, numberXs: numberXs, actionsX: actionsX,
                            markerX: markerX, textX: textX, columns: columns)
        }
        switch doc.mode {
        case .file: lanes = [lane(.right, x: 0, width: width, numbers: 1, marker: false)]
        case .unified: lanes = [lane(.right, x: 0, width: width, numbers: 2, marker: true)]
        case .split:
            let half = floor(width / 2)
            lanes = [lane(.left, x: 0, width: half, numbers: 1, marker: true),
                     lane(.right, x: half, width: width - half, numbers: 1, marker: true)]
        }
        guard let table else { return }
        // Annotation heights stay: a hosted view reports a new height itself
        // when the width changes it, and never re-reports an unchanged one.
        if force || lanes.map(\.columns) != oldColumns {
            NSAnimationContext.beginGrouping()
            NSAnimationContext.current.duration = 0
            table.noteHeightOfRows(withIndexesChanged: IndexSet(integersIn: 0..<rows.count))
            NSAnimationContext.endGrouping()
        }
        table.enumerateAvailableRowViews { rowView, _ in
            rowView.subviews.forEach { $0.needsDisplay = true }
        }
        refreshAnnotations()
        applyPendingReveal()
    }

    func lane(_ side: DiffSide) -> CodeLane? {
        lanes.first { $0.side == side } ?? lanes.first
    }

    /// Columns a line takes as drawn: a cut-off line counts to its marker.
    private func drawnColumns(_ lines: CodeLines?, _ line: Int?) -> Int {
        min(lines?.columns(line) ?? 0, maxDrawnColumns + tooLongMarker.count)
    }

    func numberOfRows(in tableView: NSTableView) -> Int { rows.count }

    func tableView(_ tableView: NSTableView, heightOfRow row: Int) -> CGFloat {
        guard row < rows.count, let doc = document else { return CodeMetrics.lineHeight }
        switch rows[row] {
        case .fold: return CodeMetrics.foldHeight
        case .annotation(let slot):
            let unmeasured = slot.kind == .draft
                ? CodeMetrics.draftRowHeight + 2 * CodeMetrics.annotationPadding : 44
            return heights[slot.id] ?? unmeasured
        case .pair(let i):
            let pair = doc.pairs[i]
            var wraps = 1
            switch doc.mode {
            case .file:
                wraps = wrappedRows(columns: drawnColumns(doc.new, pair.new), perRow: lanes.first?.columns ?? 80)
            case .unified:
                let cols = pair.new != nil ? drawnColumns(doc.new, pair.new) : drawnColumns(doc.old, pair.old)
                wraps = wrappedRows(columns: cols, perRow: lanes.first?.columns ?? 80)
            case .split:
                let left = wrappedRows(columns: drawnColumns(doc.old, pair.old), perRow: lanes.first?.columns ?? 80)
                let right = wrappedRows(columns: drawnColumns(doc.new, pair.new), perRow: lanes.last?.columns ?? 80)
                wraps = max(left, right)
            }
            return CGFloat(wraps) * CodeMetrics.lineHeight
        }
    }

    func tableView(_ tableView: NSTableView, shouldSelectRow row: Int) -> Bool { false }

    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        guard row < rows.count else { return nil }
        switch rows[row] {
        case .pair(let i):
            let id = NSUserInterfaceItemIdentifier("codeRow")
            let cell = tableView.makeView(withIdentifier: id, owner: nil) as? CodeRowView ?? CodeRowView()
            cell.identifier = id
            cell.coordinator = self
            cell.pairIndex = i
            cell.row = row
            cell.needsDisplay = true
            return cell
        case .fold(let id, let hidden):
            let cell = foldHosts[id] ?? CodeHostRowView()
            foldHosts[id] = cell
            cell.setContent(AnyView(CodeFoldBar(hidden: hidden) { [weak self] how in self?.expand(fold: id, how) }),
                            frame: nil)
            return cell
        case .annotation(let slot):
            let cell = hosts[slot] ?? CodeHostRowView()
            hosts[slot] = cell
            configure(cell, slot: slot)
            return cell
        }
    }

    private func configure(_ cell: CodeHostRowView, slot: CodeAnnotationSlot) {
        guard let view, let lane = lane(slot.side) else { return }
        let start = document?.mode == .split ? lane.x + 8 : lane.textX
        let width = min(CodeMetrics.maxAnnotationWidth, lane.x + lane.width - start - 12)
        // Identified by slot, so a recycled row neither carries another line's
        // state (an open reply box) nor skips reporting its height.
        let content = view.annotation(slot)
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.vertical, CodeMetrics.annotationPadding)
            .fixedSize(horizontal: false, vertical: true)
            .background(GeometryReader { proxy in
                Color.clear.preference(key: CodeHeightKey.self, value: proxy.size.height)
            })
            .onPreferenceChange(CodeHeightKey.self) { [weak self] height in
                MainActor.assumeIsolated { self?.measured(slot, height) }
            }
            .id(slot.id)
        cell.setContent(AnyView(content), frame: (start, max(200, width)))
    }

    private func measured(_ slot: CodeAnnotationSlot, _ height: CGFloat) {
        guard height > 0, abs((heights[slot.id] ?? -1) - height) > 0.5 else { return }
        heights[slot.id] = height
        guard let index = rows.firstIndex(of: .annotation(slot)) else { return }
        NSAnimationContext.beginGrouping()
        NSAnimationContext.current.duration = 0
        table?.noteHeightOfRows(withIndexesChanged: IndexSet(integer: index))
        NSAnimationContext.endGrouping()
    }

    /// Re-renders the visible annotations with the latest content builder.
    private func refreshAnnotations() {
        guard let table else { return }
        table.enumerateAvailableRowViews { rowView, row in
            guard row < rows.count, case .annotation(let slot) = rows[row],
                  let cell = rowView.view(atColumn: 0) as? CodeHostRowView else { return }
            configure(cell, slot: slot)
        }
    }

    func redrawCode() {
        table?.enumerateAvailableRowViews { rowView, row in
            if let cell = rowView.view(atColumn: 0) as? CodeRowView {
                cell.row = row
                cell.needsDisplay = true
            }
        }
    }

    // MARK: Text

    private func highlight(_ doc: ReviewCodeDocument) {
        let id = doc.id
        Task { [weak self] in
            let n = await ReviewCodeCache.shared.highlights(doc.new)
            var o: [[SyntaxSpan]]?
            if let old = doc.old { o = await ReviewCodeCache.shared.highlights(old) }
            guard let self, self.document?.id == id else { return }
            self.oldSpans = o
            self.newSpans = n
            self.texts = [:]
            self.redrawCode()
        }
    }

    /// The drawn text for a line, coloured once its spans are in.
    func attributedLine(side: DiffSide, line: Int) -> NSAttributedString? {
        guard let doc = document else { return nil }
        let source = side == .left ? doc.old : doc.new
        guard let text = source?.line(line) else { return nil }
        let key = "\(side.rawValue):\(line)"
        if let cached = texts[key] { return cached }
        let tooLong = (source?.columns(line) ?? 0) > maxDrawnColumns
        let shown = tooLong ? String(text.utf16.prefix(utf16Offset(atColumn: maxDrawnColumns, in: text))) ?? text : text
        let out = NSMutableAttributedString(string: drawableLine(shown), attributes: CodeRowView.textAttributes)
        let length = out.length
        let spans = side == .left ? oldSpans : newSpans
        if let spans, line - 1 < spans.count {
            // A span can run past what's drawn (a cut-off line, the "\r" a
            // line lost), so it's clamped.
            for span in spans[line - 1] where span.start < length {
                out.addAttribute(.foregroundColor, value: CodeRowView.color(span.kind),
                                 range: NSRange(location: span.start, length: min(span.length, length - span.start)))
            }
        }
        for found in matchesByLine[key] ?? [] where found.match.start < length {
            let color = found.current ? NSColor.findHighlightColor : NSColor.systemYellow.withAlphaComponent(0.35)
            out.addAttribute(.backgroundColor, value: color, range: NSRange(
                location: found.match.start, length: min(found.match.length, length - found.match.start)))
        }
        if tooLong {
            out.append(NSAttributedString(string: tooLongMarker, attributes: CodeRowView.markerAttributes))
        }
        texts[key] = out
        return out
    }

    func mark(newLine: Int?) -> ReviewLineMark? {
        guard let newLine else { return nil }
        return view?.marks[newLine]
    }

    /// The report's notes on the line a row shows, for its hover text.
    func tooltip(row: Int) -> String? {
        guard let doc = document, row >= 0, row < rows.count, case .pair(let i) = rows[row] else { return nil }
        return mark(newLine: doc.pairs[i].new)?.hover
    }

    // MARK: Reveal

    func scrollTo(line: Int) {
        guard let doc = document,
              let i = doc.newIndex[line] ?? doc.newIndex[max(1, min(line, doc.new.lines.count))] else { return }
        scrollTo(pair: i)
    }

    /// Centres a pair's row, opening its fold first if it's hidden.
    private func scrollTo(pair i: Int) {
        guard let table, let scroll else { return }
        if !rows.contains(.pair(i)) {
            rows = buildRows()
            table.reloadData()
        }
        guard let row = rows.firstIndex(of: .pair(i)) else { return }
        let rect = table.rect(ofRow: row)
        if view?.fitsContent == true {
            pageReveal = i
            revealInPage()
            return
        }
        let visible = scroll.contentView.bounds.height
        let y = max(0, min(rect.midY - visible / 2, table.bounds.height - visible))
        scroll.contentView.scroll(to: NSPoint(x: 0, y: y))
        scroll.reflectScrolledClipView(scroll.contentView)
    }

    /// Scrolls the page around a view that fits its content, once the view
    /// has grown to hold the row: an opened fold's rows reach its height a
    /// turn later, and before then the row lies outside it.
    private func revealInPage() {
        guard let i = pageReveal, let table, let scroll, let row = rows.firstIndex(of: .pair(i)) else { return }
        let rect = table.rect(ofRow: row)
        guard rect.maxY <= scroll.contentView.bounds.height + 0.5 else { return }
        pageReveal = nil
        table.scrollToVisible(rect.insetBy(dx: 0, dy: -120))
    }

    // MARK: Actions

    /// The line on `side` that `row` shows, if any.
    func line(row: Int, side: DiffSide) -> Int? {
        guard row >= 0, row < rows.count, case .pair(let i) = rows[row], let doc = document else { return nil }
        let pair = doc.pairs[i]
        return side == .left ? pair.old : pair.new
    }

    /// Which sides take gutter actions on this row: the side each line shown
    /// is from, so a removed line comments on the old file.
    func actionSides(row: Int) -> [DiffSide] {
        guard let doc = document, row >= 0, row < rows.count, case .pair(let i) = rows[row] else { return [] }
        let pair = doc.pairs[i]
        switch doc.mode {
        case .file: return pair.new != nil ? [.right] : []
        case .unified: return pair.new != nil ? [.right] : pair.old != nil ? [.left] : []
        case .split: return [pair.old != nil ? DiffSide.left : nil, pair.new != nil ? .right : nil].compactMap { $0 }
        }
    }

    func lineAction(_ kind: CodeLineAction.Kind, side: DiffSide, line: Int, extend: Bool) {
        lineAction(kind, on: CodeLineRange(side: side, line: line), extend: extend)
    }

    private func lineAction(_ kind: CodeLineAction.Kind, on range: CodeLineRange, extend: Bool) {
        guard let handler = view?.onLineAction else { return }
        let lines = range.acting(in: selection).lines
        handler(CodeLineAction(kind: kind, side: range.side, startLine: lines.lowerBound, endLine: lines.upperBound,
                               extend: extend))
    }

    func finishCommentDrag() {
        guard let drag = commentDrag else { return }
        commentDrag = nil
        lineAction(.comment, on: drag, extend: false)
    }

    /// Whether a line is shaded: in the range being dragged for a comment,
    /// or else selected or covered by the open composer.
    func shades(side: DiffSide, line: Int) -> Bool {
        if let commentDrag { return commentDrag.acting(in: selection).contains(side: side, line: line) }
        return selection?.contains(side: side, line: line) == true
            || view?.composing?.contains(side: side, line: line) == true
    }

    /// The side a lane shows on a row: a unified lane shows a removed line from the old file.
    func side(row: Int, lane: CodeLane) -> DiffSide {
        guard let doc = document, doc.mode == .unified, row >= 0, row < rows.count, case .pair(let i) = rows[row],
              doc.pairs[i].new == nil, doc.pairs[i].old != nil else { return lane.side }
        return .left
    }

    var canAct: Bool { view?.onLineAction != nil }
    /// Whether a line on `side` offers "?". A unified diff's removed line
    /// doesn't: answers are kept against the new file.
    func canAsk(on side: DiffSide) -> Bool {
        canAct && view?.canAsk != false && !(document?.mode == .unified && side == .left)
    }

    private var reportedHeight: CGFloat?
    /// The pair to bring into view once a view that fits its content is tall enough.
    private var pageReveal: Int?

    /// Tells a view that fits its content how tall the rows now are.
    func contentHeightChanged() {
        guard let view, view.fitsContent, let report = view.onContentHeight, let table else { return }
        let height = rows.isEmpty ? 0 : ceil(table.rect(ofRow: rows.count - 1).maxY)
        guard height != reportedHeight else { return }
        reportedHeight = height
        // Not during the table's own layout pass, which this is called from.
        DispatchQueue.main.async { report(height) }
    }

    /// The text of the selected lines, or of the clicked line.
    func copyText() -> String? {
        guard let doc = document else { return nil }
        let source = { (side: DiffSide) in side == .left ? doc.old : doc.new }
        if let selection {
            return selection.lines.compactMap { source(selection.side)?.line($0) }.joined(separator: "\n")
        }
        if let caret { return source(caret.side)?.line(caret.line) }
        return nil
    }

    func word(side: DiffSide, line: Int, offset: Int) -> String? {
        guard let text = (side == .left ? document?.old : document?.new)?.line(line) else { return nil }
        return identifier(in: text, at: offset)
    }

    var hasSymbols: Bool { view?.symbols != nil }

    /// Runs a symbol search for the word at the caret and shows where it leads.
    func findSymbol(_ kind: ReviewSymbolKind, at rect: NSRect? = nil) {
        guard let symbols = view?.symbols, let caret, let table,
              let word = word(side: caret.side, line: caret.line, offset: caret.offset) else { return }
        let anchor = rect ?? caretRect() ?? NSRect(x: 0, y: table.visibleRect.midY, width: 1, height: 1)
        let model = CodeSymbolPopoverModel(kind: kind, word: word)
        popover?.close()
        let pop = NSPopover()
        pop.behavior = .transient
        pop.contentViewController = NSHostingController(rootView: CodeSymbolList(model: model) { [weak self] match in
            self?.popover?.close()
            symbols.open(match)
        })
        popover = pop
        pop.show(relativeTo: anchor, of: table, preferredEdge: .maxY)
        let line = caret.side == .right ? caret.line : nil
        symbolSearch?.cancel()
        // A newer search, or the popover closing, makes this one's answer moot.
        symbolSearch = Task { [weak self] in
            let outcome = await symbols.search(kind, word, line)
            guard !Task.isCancelled, let self, self.popover === pop, pop.isShown else { return }
            if case .matches(let matches) = outcome, matches.count == 1 {
                pop.close()
                symbols.open(matches[0])
                return
            }
            model.outcome = outcome
        }
    }

    private func caretRect() -> NSRect? {
        guard let caret, let table, let doc = document,
              let i = doc.pairIndex(side: caret.side, line: caret.line),
              let row = rows.firstIndex(of: .pair(i)), let lane = lane(caret.side) else { return nil }
        let r = table.rect(ofRow: row)
        return NSRect(x: lane.textX, y: r.minY, width: 40, height: CodeMetrics.lineHeight)
    }
}

/// Ends a line drawn cut off at `maxDrawnColumns`; copying still copies all of it.
let tooLongMarker = " … line too long to show in full"

private struct CodeHeightKey: PreferenceKey {
    static let defaultValue: CGFloat = 0
    static func reduce(value: inout CGFloat, nextValue: () -> CGFloat) { value = max(value, nextValue()) }
}

// MARK: - Table

/// The code view's scroll view. One sized to its content hands wheel events
/// to the page it sits in, which would otherwise stop at it.
final class CodeScrollView: NSScrollView {
    var passesScroll = false

    override func scrollWheel(with event: NSEvent) {
        if passesScroll {
            nextResponder?.scrollWheel(with: event)
        } else {
            super.scrollWheel(with: event)
        }
    }
}

/// Takes the code rows' mouse and key handling, since the drawn rows don't
/// hit-test; hosted SwiftUI rows get their own events.
final class CodeTableView: NSTableView {
    weak var coordinator: CodeViewCoordinator?
    private var tracking: NSTrackingArea?
    private var selecting = false

    override var acceptsFirstResponder: Bool { true }

    override func tile() {
        super.tile()
        coordinator?.contentHeightChanged()
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let tracking { removeTrackingArea(tracking) }
        let area = NSTrackingArea(rect: .zero, options: [.mouseMoved, .mouseEnteredAndExited, .activeInKeyWindow,
                                                         .inVisibleRect], owner: self)
        addTrackingArea(area)
        tracking = area
    }

    /// Which lane and part of it a point is over.
    private enum Spot { case number, comment, ask, text, other }

    private func locate(_ point: NSPoint) -> (row: Int, side: DiffSide, spot: Spot)? {
        guard let coordinator else { return nil }
        let row = row(at: point)
        guard row >= 0 else { return nil }
        guard let lane = coordinator.lanes.first(where: { point.x >= $0.x && point.x < $0.x + $0.width })
            ?? coordinator.lanes.first else { return nil }
        let side = coordinator.side(row: row, lane: lane)
        let spot: Spot
        if point.x < lane.actionsX { spot = .number }
        else if point.x < lane.actionsX + CodeMetrics.actionWidth {
            // Without "?" the whole action area comments.
            let onAsk = point.x >= lane.actionsX + CodeMetrics.actionWidth / 2 && coordinator.canAsk(on: side)
            spot = onAsk ? .ask : .comment
        } else if point.x >= lane.textX { spot = .text }
        else { spot = .other }
        return (row, side, spot)
    }

    private func textOffset(_ point: NSPoint, row: Int, side: DiffSide, line: Int) -> Int? {
        guard let coordinator, let lane = coordinator.lane(side),
              let text = (side == .left ? coordinator.document?.old : coordinator.document?.new)?.line(line) else {
            return nil
        }
        let top = rect(ofRow: row).minY
        let visualRow = Int((point.y - top) / CodeMetrics.lineHeight)
        let column = visualRow * lane.columns + Int((point.x - lane.textX) / CodeMetrics.charWidth)
        return utf16Offset(atColumn: column, in: text)
    }

    override func mouseMoved(with event: NSEvent) {
        guard let coordinator else { return }
        let point = convert(event.locationInWindow, from: nil)
        let note = coordinator.tooltip(row: row(at: point))
        if toolTip != note { toolTip = note }
        let previous = coordinator.hover
        if let at = locate(point), coordinator.actionSides(row: at.row).contains(at.side) {
            coordinator.hover = (at.row, at.side)
        } else {
            coordinator.hover = nil
        }
        if previous?.row != coordinator.hover?.row || previous?.side != coordinator.hover?.side {
            for r in [previous?.row, coordinator.hover?.row].compactMap({ $0 }) where r < numberOfRows {
                view(atColumn: 0, row: r, makeIfNecessary: false)?.needsDisplay = true
            }
        }
        if let at = locate(point), at.spot == .text, event.modifierFlags.contains(.command) {
            NSCursor.pointingHand.set()
        } else {
            NSCursor.arrow.set()
        }
    }

    override func mouseExited(with event: NSEvent) {
        guard let coordinator, let row = coordinator.hover?.row else { return }
        coordinator.hover = nil
        if row < numberOfRows { view(atColumn: 0, row: row, makeIfNecessary: false)?.needsDisplay = true }
    }

    override func mouseDown(with event: NSEvent) {
        guard let coordinator else { return }
        window?.makeFirstResponder(self)
        let point = convert(event.locationInWindow, from: nil)
        guard let at = locate(point) else {
            coordinator.selection = nil
            return
        }
        let shift = event.modifierFlags.contains(.shift)
        switch at.spot {
        case .comment, .ask:
            guard at.spot == .comment || coordinator.canAsk(on: at.side),
                  coordinator.actionSides(row: at.row).contains(at.side),
                  let line = coordinator.line(row: at.row, side: at.side) else { return }
            if at.spot == .comment {
                pressComment(side: at.side, line: line, extend: shift)
            } else {
                coordinator.lineAction(.ask, side: at.side, line: line, extend: shift)
            }
        case .number:
            guard coordinator.actionSides(row: at.row).contains(at.side),
                  let line = coordinator.line(row: at.row, side: at.side) else { return }
            if coordinator.view?.commentsOnNumberClick == true {
                pressComment(side: at.side, line: line, extend: shift)
                return
            }
            if shift, let current = coordinator.selection, current.side == at.side {
                coordinator.selection = .init(side: at.side, anchor: current.anchor, head: line)
            } else {
                coordinator.selection = .init(side: at.side, line: line)
            }
            selecting = true
        case .text:
            guard let line = coordinator.line(row: at.row, side: at.side),
                  let offset = textOffset(point, row: at.row, side: at.side, line: line) else {
                coordinator.selection = nil
                return
            }
            coordinator.caret = (at.side, line, offset)
            if !shift { coordinator.selection = nil }
            if event.modifierFlags.contains(.command) {
                coordinator.findSymbol(.definitions, at: NSRect(x: point.x, y: point.y, width: 1, height: 1))
            }
        case .other:
            coordinator.selection = nil
        }
    }

    override func mouseDragged(with event: NSEvent) {
        guard let coordinator,
              var range = coordinator.commentDrag ?? (selecting ? coordinator.selection : nil) else { return }
        // A view that fits its content never scrolls itself; the page around it does.
        let scrolled = coordinator.view?.fitsContent == true ? enclosingScrollView?.superview : self
        scrolled?.autoscroll(with: event)
        let point = convert(event.locationInWindow, from: nil)
        let row = row(at: point)
        // Only rows showing the drag's side: in a unified diff a context row shows the new side.
        guard coordinator.actionSides(row: row).contains(range.side),
              let line = coordinator.line(row: row, side: range.side) else { return }
        range.head = line
        if coordinator.commentDrag != nil { coordinator.commentDrag = range } else { coordinator.selection = range }
    }

    /// Shift stretches the open composer to the line; otherwise a drag starts there.
    private func pressComment(side: DiffSide, line: Int, extend: Bool) {
        guard let coordinator, coordinator.canAct else { return }
        if extend {
            coordinator.lineAction(.comment, side: side, line: line, extend: true)
        } else {
            coordinator.commentDrag = CodeLineRange(side: side, line: line)
        }
    }

    override func mouseUp(with event: NSEvent) {
        selecting = false
        coordinator?.finishCommentDrag()
    }

    override func menu(for event: NSEvent) -> NSMenu? {
        guard let coordinator else { return nil }
        let point = convert(event.locationInWindow, from: nil)
        guard let at = locate(point), let line = coordinator.line(row: at.row, side: at.side) else { return nil }
        if at.spot == .text, let offset = textOffset(point, row: at.row, side: at.side, line: line) {
            coordinator.caret = (at.side, line, offset)
        } else {
            coordinator.caret = (at.side, line, -1)
        }
        let menu = NSMenu()
        if coordinator.hasSymbols, let caret = coordinator.caret,
           let word = coordinator.word(side: caret.side, line: caret.line, offset: caret.offset) {
            menu.addItem(item("Go to Definition of “\(word)”", #selector(goToDefinition), key: "\u{F70F}"))
            let refs = item("Find References", #selector(findReferences), key: "\u{F70F}")
            refs.keyEquivalentModifierMask = .shift
            menu.addItem(refs)
            menu.addItem(.separator())
        }
        if coordinator.canAct, coordinator.actionSides(row: at.row).contains(at.side) {
            let inSelection = coordinator.selection?.contains(side: at.side, line: line) ?? false
            let lines = inSelection ? "Lines" : "Line"
            let comment = item("Comment on \(lines)…", #selector(commentFromMenu(_:)))
            comment.representedObject = [at.side.rawValue, line] as [Any]
            menu.addItem(comment)
            if coordinator.canAsk(on: at.side) {
                let ask = item("Ask About \(lines)…", #selector(askFromMenu(_:)))
                ask.representedObject = [at.side.rawValue, line] as [Any]
                menu.addItem(ask)
            }
            menu.addItem(.separator())
        }
        menu.addItem(item(coordinator.selection == nil ? "Copy Line" : "Copy Lines", #selector(copy(_:))))
        return menu
    }

    private func item(_ title: String, _ action: Selector, key: String = "") -> NSMenuItem {
        let item = NSMenuItem(title: title, action: action, keyEquivalent: key)
        item.keyEquivalentModifierMask = []
        item.target = self
        return item
    }

    @objc private func goToDefinition() { coordinator?.findSymbol(.definitions) }
    @objc private func findReferences() { coordinator?.findSymbol(.references) }

    private func menuTarget(_ sender: NSMenuItem) -> (DiffSide, Int)? {
        guard let values = sender.representedObject as? [Any], let raw = values.first as? String,
              let side = DiffSide(rawValue: raw), let line = values.last as? Int else { return nil }
        return (side, line)
    }

    @objc private func commentFromMenu(_ sender: NSMenuItem) {
        guard let (side, line) = menuTarget(sender) else { return }
        coordinator?.lineAction(.comment, side: side, line: line, extend: false)
    }

    @objc private func askFromMenu(_ sender: NSMenuItem) {
        guard let (side, line) = menuTarget(sender) else { return }
        coordinator?.lineAction(.ask, side: side, line: line, extend: false)
    }

    @objc func copy(_ sender: Any?) {
        guard let text = coordinator?.copyText() else { return }
        copyToPasteboard(text)
    }

    override func keyDown(with event: NSEvent) {
        let f12 = event.charactersIgnoringModifiers?.unicodeScalars.first?.value == 0xF70F
        if f12, coordinator?.hasSymbols == true {
            coordinator?.findSymbol(event.modifierFlags.contains(.shift) ? .references : .definitions)
            return
        }
        if event.keyCode == 53, coordinator?.selection != nil {
            coordinator?.selection = nil
            return
        }
        super.keyDown(with: event)
    }
}

// MARK: - Rows

/// One code row, drawn: line numbers, gutter actions on hover, the change
/// marker and the wrapped, coloured text, for one lane or two.
final class CodeRowView: NSView {
    weak var coordinator: CodeViewCoordinator?
    var pairIndex: Int?
    var row = 0

    override var isFlipped: Bool { true }
    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    static let paragraph: NSParagraphStyle = {
        let p = NSMutableParagraphStyle()
        p.lineBreakMode = .byCharWrapping
        p.minimumLineHeight = CodeMetrics.lineHeight
        p.maximumLineHeight = CodeMetrics.lineHeight
        p.tabStops = []
        p.defaultTabInterval = CodeMetrics.charWidth * CGFloat(codeTabWidth)
        return p
    }()

    static let textAttributes: [NSAttributedString.Key: Any] = [
        .font: CodeMetrics.font, .foregroundColor: NSColor.textColor, .paragraphStyle: paragraph,
    ]

    private static let numberAttributes: [NSAttributedString.Key: Any] = [
        .font: CodeMetrics.font, .foregroundColor: NSColor.tertiaryLabelColor,
    ]

    static let markerAttributes: [NSAttributedString.Key: Any] = [
        .font: CodeMetrics.font, .foregroundColor: NSColor.secondaryLabelColor, .paragraphStyle: paragraph,
    ]

    override init(frame: NSRect) {
        super.init(frame: frame)
        clipsToBounds = true
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
        clipsToBounds = true
    }

    static func color(_ kind: SyntaxTokenKind) -> NSColor {
        switch kind {
        case .keyword: return .systemPink
        case .string: return .systemRed
        case .comment: return .systemGreen
        case .number: return .systemBlue
        case .type: return .systemTeal
        case .literal: return .systemPurple
        }
    }

    override func draw(_ dirtyRect: NSRect) {
        guard let coordinator, let doc = coordinator.document, let i = pairIndex, i < doc.pairs.count else { return }
        let pair = doc.pairs[i]
        let lanes = coordinator.lanes
        let mark = coordinator.mark(newLine: pair.new)
        for lane in lanes {
            let line: Int?
            let side: DiffSide
            let kind: Character?
            switch doc.mode {
            case .file:
                line = pair.new
                side = .right
                kind = nil
            case .unified:
                line = pair.new ?? pair.old
                side = pair.new != nil ? .right : .left
                kind = pair.changed ? (pair.new != nil ? "+" : "-") : nil
            case .split:
                side = lane.side
                line = lane.side == .left ? pair.old : pair.new
                kind = pair.changed && line != nil ? (lane.side == .left ? "-" : "+") : nil
            }
            let laneRect = NSRect(x: lane.x, y: 0, width: lane.width, height: bounds.height)
            if line == nil {
                NSColor.quaternaryLabelColor.withAlphaComponent(0.08).setFill()
                laneRect.fill()
                continue
            }
            if kind == "+" {
                NSColor.systemGreen.withAlphaComponent(0.13).setFill()
                laneRect.fill()
            } else if kind == "-" {
                NSColor.systemRed.withAlphaComponent(0.13).setFill()
                laneRect.fill()
            }
            if let line, coordinator.shades(side: side, line: line) {
                NSColor.controlAccentColor.withAlphaComponent(0.22).setFill()
                laneRect.fill()
            }
            if side == .right, let mark {
                if mark.mustRead {
                    NSColor.systemOrange.withAlphaComponent(0.10).setFill()
                    laneRect.fill()
                }
                if mark.cited {
                    NSColor.systemOrange.withAlphaComponent(0.16).setFill()
                    laneRect.fill()
                }
                NSColor.systemOrange.setFill()
                NSRect(x: lane.x, y: 0, width: mark.cited ? 3 : 2, height: bounds.height).fill()
            }

            // Numbers: old and new in a unified lane, one otherwise.
            let numbers: [Int?] = doc.mode == .unified ? [pair.old, pair.new] : [line]
            for (n, x) in zip(numbers, lane.numberXs) {
                guard let n else { continue }
                let s = String(n) as NSString
                let w = s.size(withAttributes: Self.numberAttributes).width
                let width = (lane.numberXs.count > 1 ? lane.numberXs[1] - lane.numberXs[0] : lane.actionsX - x)
                s.draw(at: NSPoint(x: x + width - w - 6, y: 1), withAttributes: Self.numberAttributes)
            }

            if let hover = coordinator.hover, hover.row == row, hover.side == side, coordinator.canAct {
                drawAction("+", at: lane.actionsX + 2, tint: .controlAccentColor)
                if coordinator.canAsk(on: side) {
                    drawAction("?", at: lane.actionsX + CodeMetrics.actionWidth / 2 + 1, tint: .systemPurple)
                }
            }
            if let markerX = lane.markerX, let kind {
                let attrs: [NSAttributedString.Key: Any] = [
                    .font: CodeMetrics.font,
                    .foregroundColor: kind == "+" ? NSColor.systemGreen : NSColor.systemRed,
                ]
                (String(kind) as NSString).draw(at: NSPoint(x: markerX + 2, y: 1), withAttributes: attrs)
            }
            if let line, let text = coordinator.attributedLine(side: side, line: line), text.length > 0 {
                let rect = NSRect(x: lane.textX, y: 0, width: CGFloat(lane.columns) * CodeMetrics.charWidth + 0.5,
                                  height: bounds.height)
                text.draw(with: rect, options: [.usesLineFragmentOrigin])
            }
        }
    }

    private func drawAction(_ glyph: String, at x: CGFloat, tint: NSColor) {
        let size = CodeMetrics.lineHeight - 2
        let rect = NSRect(x: x, y: 1, width: size + 1, height: size)
        let path = NSBezierPath(roundedRect: rect, xRadius: 3, yRadius: 3)
        NSColor.controlBackgroundColor.setFill()
        path.fill()
        tint.withAlphaComponent(0.6).setStroke()
        path.stroke()
        let attrs: [NSAttributedString.Key: Any] = [
            .font: NSFont.systemFont(ofSize: 11, weight: .semibold), .foregroundColor: tint,
        ]
        let s = glyph as NSString
        let w = s.size(withAttributes: attrs)
        s.draw(at: NSPoint(x: rect.midX - w.width / 2, y: rect.midY - w.height / 2), withAttributes: attrs)
    }
}

/// A row that hosts SwiftUI: a fold bar, or what hangs below a line, placed
/// at an x offset and width within the row.
final class CodeHostRowView: NSView {
    private var host: NSHostingView<AnyView>?
    private var placement: (x: CGFloat, width: CGFloat)?

    override var isFlipped: Bool { true }

    override init(frame: NSRect) {
        super.init(frame: frame)
        clipsToBounds = true
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
        clipsToBounds = true
    }

    func setContent(_ view: AnyView, frame: (CGFloat, CGFloat)?) {
        placement = frame.map { (x: $0.0, width: $0.1) }
        if let host {
            host.rootView = view
        } else {
            let host = NSHostingView(rootView: view)
            host.sizingOptions = []
            addSubview(host)
            self.host = host
        }
        placeHost()
    }

    override func layout() {
        super.layout()
        placeHost()
    }

    override func resizeSubviews(withOldSize oldSize: NSSize) {
        super.resizeSubviews(withOldSize: oldSize)
        placeHost()
    }

    private func placeHost() {
        guard let host else { return }
        if let placement {
            host.frame = NSRect(x: placement.x, y: 0, width: placement.width, height: bounds.height)
        } else {
            host.frame = bounds
        }
    }
}

private struct CodeFoldBar: View {
    let hidden: Int
    let expand: (CodeViewCoordinator.FoldExpansion) -> Void

    var body: some View {
        HStack(spacing: 12) {
            Text("⋯ \(hidden) unchanged \(hidden == 1 ? "line" : "lines")").foregroundStyle(.secondary)
            if hidden > foldExpandStep {
                Button("↑ Show \(foldExpandStep) more") { expand(.up) }
                Button("↓ Show \(foldExpandStep) more") { expand(.down) }
            }
            Button("Show all") { expand(.all) }
            Spacer()
        }
        .buttonStyle(.link)
        .font(.caption)
        .padding(.horizontal, 12)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Color.secondary.opacity(0.08))
    }
}

// MARK: - Symbol results

@MainActor @Observable
final class CodeSymbolPopoverModel {
    let kind: ReviewSymbolKind
    let word: String
    var outcome: CodeSymbols.Outcome?

    init(kind: ReviewSymbolKind, word: String) {
        self.kind = kind
        self.word = word
    }
}

private struct CodeSymbolList: View {
    let model: CodeSymbolPopoverModel
    let open: (ReviewSymbolMatch) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(model.kind == .definitions ? "Definitions of \(model.word)" : "References to \(model.word)")
                .font(.caption.weight(.semibold))
            switch model.outcome {
            case nil:
                HStack(spacing: 6) {
                    ProgressView().controlSize(.small)
                    Text("Searching…").foregroundStyle(.secondary)
                }
            case .message(let text):
                Text(text).foregroundStyle(.secondary)
            case .matches(let matches):
                ScrollView {
                    VStack(alignment: .leading, spacing: 2) {
                        ForEach(Array(matches.enumerated()), id: \.offset) { _, match in
                            Button { open(match) } label: {
                                VStack(alignment: .leading, spacing: 1) {
                                    Text("\(match.path):\(match.line)").font(.caption.monospaced())
                                    Text(match.preview.trimmingCharacters(in: .whitespaces))
                                        .font(.caption.monospaced()).foregroundStyle(.secondary).lineLimit(1)
                                }
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                            .padding(.vertical, 2)
                        }
                    }
                }
                .frame(maxHeight: 320)
            }
        }
        .padding(10)
        .frame(width: 420, alignment: .leading)
    }
}
