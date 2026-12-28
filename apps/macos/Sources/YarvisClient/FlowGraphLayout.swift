import Foundation

// Layout for an agent's flow graph, drawn natively.

/// The graph's edges without the ones that close a loop, such as a retry back
/// to an earlier step. An edge with an end outside the graph is left out too.
private func forwardEdges(_ graph: PrGuideGraph) -> [PrGraphEdge] {
    let ids = Set(graph.nodes.map(\.id))
    let leaving = Dictionary(grouping: graph.edges.filter { ids.contains($0.from) && ids.contains($0.to) }, by: \.from)
    var forward: [PrGraphEdge] = []
    var onRoute = Set<String>()
    var done = Set<String>()
    func visit(_ id: String) {
        onRoute.insert(id)
        for edge in leaving[id] ?? [] where !onRoute.contains(edge.to) {
            forward.append(edge)
            if !done.contains(edge.to) { visit(edge.to) }
        }
        onRoute.remove(id)
        done.insert(id)
    }
    for node in graph.nodes where !done.contains(node.id) { visit(node.id) }
    return forward
}

/// Each node's column: the longest hop count from a node nothing points at.
/// An edge that closes a loop doesn't count, since a loop has no longest route.
public func nodeColumns(_ graph: PrGuideGraph) -> [String: Int] {
    var column = Dictionary(graph.nodes.map { ($0.id, 0) }, uniquingKeysWith: { a, _ in a })
    let edges = forwardEdges(graph)
    for _ in graph.nodes {
        var moved = false
        for edge in edges {
            let next = column[edge.from]! + 1
            if next > column[edge.to]! {
                column[edge.to] = next
                moved = true
            }
        }
        if !moved { break }
    }
    return column
}

public struct FlowGraphBox: Sendable, Equatable {
    /// The node's index in the graph; graph ids are model-written free text, so they aren't reused.
    public var index: Int
    public var x: Double
    public var y: Double
    public var title: String
    public var location: String?
    public var changed: Bool
}

public struct FlowGraphArrow: Sendable, Equatable {
    public var from: Int
    public var to: Int
    public var label: String
    /// The line from the source's right edge to the target's left edge.
    public var points: [CGPoint]

    /// Halfway along the line's middle segment.
    public var labelPosition: CGPoint {
        let a = points[points.count / 2 - 1], b = points[points.count / 2]
        return CGPoint(x: (a.x + b.x) / 2, y: (a.y + b.y) / 2)
    }
}

public struct FlowGraphLayout: Sendable, Equatable {
    public static let boxWidth = 240.0
    public static let boxHeight = 80.0
    static let columnGap = 140.0
    static let rowGap = 40.0
    /// How far from a box an arrow turns down to its lane. Neighbouring lanes
    /// turn at different distances, so their lines don't run over each other.
    static let laneTurn = 15.0
    static let laneTurns = 4

    public var boxes: [FlowGraphBox]
    public var arrows: [FlowGraphArrow]

    public var width: Double {
        max((boxes.map(\.x).max() ?? 0) + Self.boxWidth, arrows.flatMap(\.points).map(\.x).max() ?? 0)
    }
    public var height: Double {
        max((boxes.map(\.y).max() ?? 0) + Self.boxHeight, arrows.flatMap(\.points).map(\.y).max() ?? 0)
    }

    /// Whether a straight arrow between two boxes would run through a box: one
    /// it passes on the way, or, going back to an earlier column, its own two.
    private static func crossesABox(_ start: CGPoint, _ end: CGPoint, _ boxes: [FlowGraphBox]) -> Bool {
        if end.x <= start.x { return true }
        func lineY(_ x: Double) -> Double { start.y + (end.y - start.y) * (x - start.x) / (end.x - start.x) }
        return boxes.contains { box in
            guard box.x > start.x, box.x + boxWidth < end.x else { return false }
            let left = lineY(box.x), right = lineY(box.x + boxWidth)
            return max(left, right) >= box.y && min(left, right) <= box.y + boxHeight
        }
    }

    /// Boxes left to right by `nodeColumns`, stacked in graph order within a column.
    /// An arrow is straight unless that would cross a box; then it goes through
    /// the gaps between columns and along a lane of its own below every box.
    public init(_ graph: PrGuideGraph) {
        let columns = nodeColumns(graph)
        var rowsUsed: [Int: Int] = [:]
        var byId: [String: Int] = [:]
        var boxes = graph.nodes.enumerated().map { index, node in
            let column = columns[node.id] ?? 0
            let row = rowsUsed[column, default: 0]
            rowsUsed[column] = row + 1
            if byId[node.id] == nil { byId[node.id] = index }
            let label = flowNodeLabel(node)
            return FlowGraphBox(index: index, x: Double(column) * (Self.boxWidth + Self.columnGap),
                                y: Double(row) * (Self.boxHeight + Self.rowGap), title: label.title,
                                location: label.location, changed: node.changed == true)
        }
        let bottom = (boxes.map(\.y).max() ?? 0) + Self.boxHeight
        var lanes = 0
        var arrows = graph.edges.compactMap { edge -> FlowGraphArrow? in
            guard let from = byId[edge.from], let to = byId[edge.to] else { return nil }
            let start = CGPoint(x: boxes[from].x + Self.boxWidth, y: boxes[from].y + Self.boxHeight / 2)
            let end = CGPoint(x: boxes[to].x, y: boxes[to].y + Self.boxHeight / 2)
            var points = [start, end]
            if Self.crossesABox(start, end, boxes) {
                let turn = Self.laneTurn * Double(1 + lanes % Self.laneTurns)
                lanes += 1
                let laneY = bottom + Double(lanes) * Self.rowGap
                points = [
                    start, CGPoint(x: start.x + turn, y: start.y), CGPoint(x: start.x + turn, y: laneY),
                    CGPoint(x: end.x - turn, y: laneY), CGPoint(x: end.x - turn, y: end.y), end,
                ]
            }
            return FlowGraphArrow(from: from, to: to, label: labelText(edge.kind), points: points)
        }
        // An arrow back to the first column turns left of it, where the view would cut it off.
        let left = arrows.flatMap(\.points).map(\.x).min() ?? 0
        if left < 0 {
            for i in boxes.indices { boxes[i].x -= left }
            for i in arrows.indices {
                arrows[i].points = arrows[i].points.map { CGPoint(x: $0.x - left, y: $0.y) }
            }
        }
        self.boxes = boxes
        self.arrows = arrows
    }
}

/// Model-written text kept to one line, so a newline in a name can't push the
/// real path down and put a made-up one in its place.
func oneLine(_ text: String) -> String {
    text.unicodeScalars.split(whereSeparator: { $0.properties.isWhitespace || $0.properties.generalCategory == .control })
        .map { String(String.UnicodeScalarView($0)) }.joined(separator: " ")
}

/// `oneLine` without format characters: a bidi override can make a path read as
/// another one. Not part of `oneLine`, since a posted review comment relies on a
/// zero-width space to keep an `@name` from notifying anyone.
private func labelText(_ text: String) -> String {
    oneLine(String(String.UnicodeScalarView(text.unicodeScalars.filter { $0.properties.generalCategory != .format })))
}

/// A box's name (`id · kind`) and, under it, where the code is, so the reader
/// can check the model-written name against the path.
public func flowNodeLabel(_ node: PrGraphNode) -> (title: String, location: String?) {
    let file = node.file.map(labelText).flatMap { $0.isEmpty ? nil : $0 }
    var lines: String?
    if let line = node.line, line != 0 {
        if let end = node.endLine, end > line { lines = "\(line)-\(end)" } else { lines = String(line) }
    }
    let location = file.map { f in lines.map { "\(f):\($0)" } ?? f }
    return ("\(labelText(node.id)) · \(labelText(node.kind))", location)
}

/// The steps in a file whose diff the server didn't have in full, so they may
/// have changed unseen.
public func uncheckedSteps(_ graph: PrGuideGraph) -> [String] {
    graph.nodes.filter { $0.file != nil && $0.changed == nil }.map { labelText($0.id) }
}

/// The graph as a Mermaid flowchart, for a report exported as Markdown. Ids
/// are generated, and the characters that could end a label, or start markup
/// or a `%%{…}%%` directive (which Mermaid reads even inside quotes), are
/// written as Mermaid's character codes, so model-written text stays text.
public func graphMermaid(_ graph: PrGuideGraph) -> String {
    func escaped(_ text: String) -> String {
        text.unicodeScalars.map { "#&\"<>`\\%{}".unicodeScalars.contains($0) ? "#\($0.value);" : String($0) }.joined()
    }
    let layout = FlowGraphLayout(graph)
    var lines = ["flowchart LR"]
    lines += layout.boxes.map { box in
        let label = [box.title, box.location].compactMap { $0 }.map(escaped).joined(separator: "<br/>")
        return "  n\(box.index)[\"\(label)\"]"
    }
    lines += layout.arrows.map { arrow in
        "  n\(arrow.from) -->\(arrow.label.isEmpty ? "" : "|\"\(escaped(arrow.label))\"|") n\(arrow.to)"
    }
    let changed = layout.boxes.filter(\.changed).map { "n\($0.index)" }
    if !changed.isEmpty {
        lines.append("  classDef changed fill:#a5d8ff,stroke:#1971c2,color:#1e1e1e")
        lines.append("  class \(changed.joined(separator: ",")) changed")
    }
    return lines.joined(separator: "\n")
}
