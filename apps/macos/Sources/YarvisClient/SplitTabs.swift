import CoreGraphics

/// The first side is the left or top one, the second the right or bottom one.
public enum TabSide: Hashable, Sendable {
    case first, second

    public var other: TabSide { self == .first ? .second : .first }
}

/// A set of tabs that can show two at once, by the rules of the web's
/// `terminalTabs/tabSplit.ts`: moving or closing a side's last tab folds the
/// split, and a new tab opens on the side in use.
public struct SplitTabs<Tab: Hashable> {
    private struct Split {
        var direction: SplitDirection
        var ratio: Double
        /// The tabs on the second side; every other tab is on the first.
        var second: Set<Tab>
        /// The tab showing on the side not in use.
        var other: Tab
    }

    public private(set) var tabs: [Tab]
    /// The tab the keyboard acts on. Its side is the one in use.
    public private(set) var selected: Tab
    private var split: Split?

    /// The smallest share a side can be dragged down to.
    public static var ratioRange: ClosedRange<Double> { 0.2...0.8 }

    public init(_ first: Tab) {
        tabs = [first]
        selected = first
    }

    /// Nil while one tab shows.
    public var direction: SplitDirection? { split?.direction }
    /// The first side's share of the space.
    public var ratio: Double { split?.ratio ?? 0.5 }
    public var sides: [TabSide] { split == nil ? [.first] : [.first, .second] }
    public var focusedSide: TabSide { side(of: selected) }

    public func side(of tab: Tab) -> TabSide {
        split?.second.contains(tab) == true ? .second : .first
    }

    public func tabs(on side: TabSide) -> [Tab] {
        tabs.filter { self.side(of: $0) == side }
    }

    /// The tab showing on `side`.
    public func shown(on side: TabSide) -> Tab {
        guard let split, side != focusedSide else { return selected }
        return split.other
    }

    /// Shows a tab on the side it's on, and moves to that side.
    public mutating func select(_ tab: Tab) {
        guard tabs.contains(tab), tab != selected else { return }
        if side(of: tab) != focusedSide { split?.other = selected }
        selected = tab
    }

    /// Adds a tab to the side in use and shows it, or shows it where it's open.
    public mutating func open(_ tab: Tab) {
        guard !tabs.contains(tab) else { return select(tab) }
        if focusedSide == .second { split?.second.insert(tab) }
        tabs.append(tab)
        selected = tab
    }

    /// Closes a tab. The only tab stays.
    public mutating func close(_ tab: Tab) {
        guard tabs.contains(tab), tabs.count > 1 else { return }
        if let last = tabs(on: side(of: tab)).last(where: { $0 != tab }) {
            if selected == tab { selected = last }
            if split?.other == tab { split?.other = last }
            split?.second.remove(tab)
        } else {
            selected = shown(on: side(of: tab).other)
            split = nil
        }
        tabs.removeAll { $0 == tab }
    }

    /// Moves a tab to `side` and shows it there. With one side showing, this
    /// splits along `direction`; an existing split keeps its own.
    public mutating func move(_ tab: Tab, to side: TabSide, along direction: SplitDirection = .vertical) {
        guard tabs.contains(tab) else { return }
        let from = tabs(on: self.side(of: tab))
        let next = replacement(for: tab, in: from)
        if var current = split {
            guard self.side(of: tab) != side else { return select(tab) }
            let staying = shown(on: self.side(of: tab))
            if side == .second { current.second.insert(tab) } else { current.second.remove(tab) }
            if let next {
                current.other = staying == tab ? next : staying
                split = current
            } else {
                split = nil
            }
        } else {
            // Splitting off the only tab would leave nothing beside it.
            guard let next else { return }
            split = Split(direction: direction, ratio: 0.5,
                          second: side == .second ? [tab] : Set(tabs).subtracting([tab]),
                          other: selected == tab ? next : selected)
        }
        selected = tab
    }

    /// Moves the selected tab across, splitting side by side when needed.
    public mutating func moveSelectedToOtherSide() {
        move(selected, to: split == nil ? .second : focusedSide.other)
    }

    public mutating func setRatio(_ ratio: Double) {
        split?.ratio = min(max(ratio, Self.ratioRange.lowerBound), Self.ratioRange.upperBound)
    }

    /// The tab to the right of `tab`, or to its left when it's the last.
    private func replacement(for tab: Tab, in side: [Tab]) -> Tab? {
        guard let at = side.firstIndex(of: tab) else { return nil }
        if at + 1 < side.count { return side[at + 1] }
        return at > 0 ? side[at - 1] : nil
    }
}

/// Where the strips, bodies and divider of a `SplitTabs` go in `size`.
public struct SplitTabsFrames: Equatable, Sendable {
    public var strips: [TabSide: CGRect]
    public var bodies: [TabSide: CGRect]
    public var divider: CGRect?

    public init(size: CGSize, strip: CGFloat, direction: SplitDirection?, ratio: Double) {
        var areas: [TabSide: CGRect] = [.first: CGRect(origin: .zero, size: size)]
        switch direction {
        case nil:
            divider = nil
        case .vertical:
            let first = (max(size.width - 1, 0) * ratio).rounded()
            areas = [.first: CGRect(x: 0, y: 0, width: first, height: size.height),
                     .second: CGRect(x: first + 1, y: 0, width: max(size.width - first - 1, 0), height: size.height)]
            divider = CGRect(x: first, y: 0, width: 1, height: size.height)
        case .horizontal:
            let first = (max(size.height - 1, 0) * ratio).rounded()
            areas = [.first: CGRect(x: 0, y: 0, width: size.width, height: first),
                     .second: CGRect(x: 0, y: first + 1, width: size.width, height: max(size.height - first - 1, 0))]
            divider = CGRect(x: 0, y: first, width: size.width, height: 1)
        }
        strips = areas.mapValues { CGRect(x: $0.minX, y: $0.minY, width: $0.width, height: min(strip, $0.height)) }
        bodies = areas.mapValues {
            CGRect(x: $0.minX, y: $0.minY + strip, width: $0.width, height: max($0.height - strip, 0))
        }
    }

    /// Where a tab dragged from `from` lands when dropped at `point`, and the
    /// area to highlight. Nil where a drop does nothing. With one side showing
    /// it is a half of the body: left or right, or top or bottom when `stacked`.
    public func landing(at point: CGPoint, from: TabSide, stacked: Bool)
        -> (side: TabSide, direction: SplitDirection, area: CGRect)? {
        guard divider == nil else {
            let to = from.other
            guard let body = bodies[to], let strip = strips[to] else { return nil }
            return body.contains(point) || strip.contains(point) ? (to, .vertical, body) : nil
        }
        guard let body = bodies[.first], body.contains(point) else { return nil }
        let (first, second) = stacked
            ? body.divided(atDistance: body.height / 2, from: .minYEdge)
            : body.divided(atDistance: body.width / 2, from: .minXEdge)
        let side: TabSide = first.contains(point) ? .first : .second
        return (side, stacked ? .horizontal : .vertical, side == .first ? first : second)
    }
}
