import Foundation

// The Omni builder's layout is a json-render spec: `{ root, elements }`, where
// each element is `{ type, props, children }` and children name other
// elements by key. The model edits it with RFC 6902 patch lines. These follow
// `@json-render/core` 0.24 (`applySpecPatch`, `createMixedStreamParser`,
// `buildUserPrompt`), the version the web's OmniView uses.

/// One element of a spec, read from its JSON.
public struct OmniElement: Equatable, Sendable {
    public var type: String
    public var props: [String: JSONValue]
    public var children: [String]

    public init(type: String, props: [String: JSONValue] = [:], children: [String] = []) {
        self.type = type
        self.props = props
        self.children = children
    }

    public init?(_ json: JSONValue) {
        guard case .object(let o) = json, let type = o["type"]?.stringValue else { return nil }
        var props: [String: JSONValue] = [:]
        if case .object(let p) = o["props"] { props = p }
        var children: [String] = []
        if case .array(let c) = o["children"] { children = c.compactMap(\.stringValue) }
        self.init(type: type, props: props, children: children)
    }

    public func string(_ prop: String) -> String? { props[prop]?.stringValue }

    public func number(_ prop: String) -> Double? {
        if case .number(let n) = props[prop] { return n }
        return nil
    }

    public func bool(_ prop: String) -> Bool? {
        if case .bool(let b) = props[prop] { return b }
        return nil
    }

    /// Heading, Text and Divider size to their content rather than claiming a pane.
    public var isContentSized: Bool { ["Heading", "Text", "Divider"].contains(type) }

    /// A widget given a `height` keeps it and scrolls its own content.
    public var fixedHeight: Double? {
        guard let h = number("height"), h > 0 else { return nil }
        return min(h, 4000)
    }

    /// Space between children, when the model set it.
    public var gap: Double? { number("gap").map { min(max($0, 0), 64) } }

    /// A Grid's column count: 2 unless set, and 1 to 6.
    public var columns: Int {
        guard let n = number("columns") else { return 2 }
        return Int(min(max(n, 1), 6))
    }
}

extension JSONValue {
    /// True for a spec with a root and at least one element, as OmniView's `hasContent`.
    public var isOmniSpecWithContent: Bool {
        guard let root = self["root"]?.stringValue, !root.isEmpty,
              case .object(let elements) = self["elements"] else { return false }
        return !elements.isEmpty
    }

    public var omniRoot: String? { self["root"]?.stringValue }

    /// The element at `key`, its props resolved against the spec's `state`.
    public func omniElement(_ key: String) -> OmniElement? {
        guard var element = self["elements"]?[key].flatMap(OmniElement.init) else { return nil }
        let state = self["state"] ?? .object([:])
        element.props = element.props.compactMapValues { omniResolveProp($0, state: state) }
        return element
    }

    /// The spec a build starts from when nothing is on the canvas.
    public static let emptyOmniSpec = JSONValue.object(["root": .string(""), "elements": .object([:])])
}

// MARK: Dynamic props

/// A prop's value as json-render's `resolvePropValue` reads it, or nil where
/// it reads `undefined`. `$state`, `$bindState` and `$template` read the
/// spec's `state`. `$item`, `$index` and `$bindItem` only mean something
/// inside `repeat`, and `$computed` needs functions the web registers none
/// of, so like json-render outside those they resolve to nothing. `$cond`
/// picks `$then` or `$else` with `omniCondition`.
public func omniResolveProp(_ value: JSONValue, state: JSONValue) -> JSONValue? {
    switch value {
    case .array(let items):
        return .array(items.map { omniResolveProp($0, state: state) ?? .null })
    case .object(let o):
        if let path = o["$state"]?.stringValue { return state.value(at: path) }
        if o["$item"]?.stringValue != nil || o["$index"] == .bool(true) || o["$bindItem"]?.stringValue != nil {
            return nil
        }
        if let path = o["$bindState"]?.stringValue { return state.value(at: path) }
        if let cond = o["$cond"], let then = o["$then"], let otherwise = o["$else"] {
            guard let holds = omniCondition(cond, state: state) else { return nil }
            return omniResolveProp(holds ? then : otherwise, state: state)
        }
        if o["$computed"]?.stringValue != nil { return nil }
        if let template = o["$template"]?.stringValue { return .string(omniFillTemplate(template, state: state)) }
        return .object(o.compactMapValues { omniResolveProp($0, state: state) })
    default:
        return value
    }
}

/// Whether a condition holds, as json-render's `evaluateVisibility` decides
/// it: a boolean, a list or `$and` where all must hold, `$or`, or one test of
/// a `$state`, `$value`, `$item` or `$index`. Nil for a condition json-render
/// throws on.
func omniCondition(_ condition: JSONValue, state: JSONValue) -> Bool? {
    switch condition {
    case .bool(let b):
        return b
    case .array(let all):
        return omniAll(all) { omniTest($0, state: state) }
    case .object(let o):
        if let and = o["$and"] {
            guard case .array(let all) = and else { return nil }
            return omniAll(all) { omniCondition($0, state: state) }
        }
        if let or = o["$or"] {
            guard case .array(let any) = or else { return nil }
            for child in any {
                guard let holds = omniCondition(child, state: state) else { return nil }
                if holds { return true }
            }
            return false
        }
        return omniTest(condition, state: state)
    default:
        return nil
    }
}

private func omniAll(_ conditions: [JSONValue], _ holds: (JSONValue) -> Bool?) -> Bool? {
    for condition in conditions {
        guard let result = holds(condition) else { return nil }
        if !result { return false }
    }
    return true
}

private func omniTest(_ condition: JSONValue, state: JSONValue) -> Bool? {
    guard case .object(let o) = condition else { return nil }
    let value: JSONValue?
    if o["$index"] != nil || o["$item"] != nil {
        value = nil
    } else if let operand = o["$value"] {
        value = omniResolveProp(operand, state: state)
    } else if let path = o["$state"] {
        guard let path = path.stringValue else { return nil }
        value = state.value(at: path)
    } else {
        // json-render reads a missing path as the whole state.
        value = state
    }

    func compare(_ operand: JSONValue, _ holds: (Double, Double) -> Bool) -> Bool {
        guard case .number(let a) = value, case .number(let b) = omniOperand(operand, state: state) else { return false }
        return holds(a, b)
    }
    let result: Bool
    if let operand = o["eq"] {
        result = omniStrictlyEqual(value, omniOperand(operand, state: state))
    } else if let operand = o["neq"] {
        result = !omniStrictlyEqual(value, omniOperand(operand, state: state))
    } else if let operand = o["gt"] {
        result = compare(operand, >)
    } else if let operand = o["gte"] {
        result = compare(operand, >=)
    } else if let operand = o["lt"] {
        result = compare(operand, <)
    } else if let operand = o["lte"] {
        result = compare(operand, <=)
    } else {
        result = isTruthy(value)
    }
    return o["not"] == .bool(true) ? !result : result
}

/// The right-hand side of a comparison: an expression is resolved, anything else is taken as it is.
private func omniOperand(_ operand: JSONValue, state: JSONValue) -> JSONValue? {
    guard case .object = operand else { return operand }
    return omniResolveProp(operand, state: state)
}

/// JavaScript's `===`, except that arrays and objects never match: it
/// compares those by reference.
private func omniStrictlyEqual(_ a: JSONValue?, _ b: JSONValue?) -> Bool {
    if let a, a.isContainer { return false }
    return a == b
}

/// JavaScript's `Boolean(value)`.
private func isTruthy(_ value: JSONValue?) -> Bool {
    switch value {
    case nil, .null: return false
    case .bool(let b): return b
    case .number(let n): return n != 0 && !n.isNaN
    case .string(let s): return !s.isEmpty
    case .array, .object: return true
    }
}

/// Replaces each `${path}` with the state value there, as JavaScript's
/// `String()` writes it, or nothing when it's missing or null. A path without
/// a leading `/` is read from the top of the state.
func omniFillTemplate(_ template: String, state: JSONValue) -> String {
    var out = ""
    var rest = template[...]
    while let open = rest.range(of: "${") {
        let afterOpen = rest[open.upperBound...]
        guard let close = afterOpen.firstIndex(of: "}"), close > afterOpen.startIndex else {
            // `[^}]+` needs at least one character before the brace; step past the `$`.
            out += rest[..<rest.index(after: open.lowerBound)]
            rest = rest[rest.index(after: open.lowerBound)...]
            continue
        }
        out += rest[..<open.lowerBound]
        let raw = String(afterOpen[..<close])
        out += state.value(at: raw.hasPrefix("/") ? raw : "/" + raw).map(jsString(of:)) ?? ""
        rest = afterOpen[afterOpen.index(after: close)...]
    }
    return out + rest
}

/// JavaScript's `String(value)`, with null as "".
private func jsString(of value: JSONValue) -> String {
    switch value {
    case .null: return ""
    case .bool(let b): return b ? "true" : "false"
    case .number(let n): return jsNumber(n)
    case .string(let s): return s
    case .array(let a):
        return a.map { $0 == .null ? "" : jsString(of: $0) }.joined(separator: ",")
    case .object: return "[object Object]"
    }
}

// MARK: Rendering bounds

/// The most levels and elements the canvas draws. Child keys can repeat, so a
/// few patch lines could otherwise ask for millions of widgets.
public let omniMaxRenderDepth = 16
public let omniMaxRenderNodes = 200

/// One element the canvas draws, with the children it draws under it.
public struct OmniRenderNode: Equatable, Sendable {
    public var key: String
    public var element: OmniElement
    public var children: [OmniRenderNode]
}

extension JSONValue {
    /// The tree the canvas draws from `root`, laid out breadth first so the
    /// levels near the top are drawn before the element budget runs out. A
    /// child that is one of its own ancestors, or names no element, is left out.
    public func omniRenderTree(maxDepth: Int = omniMaxRenderDepth,
                               maxNodes: Int = omniMaxRenderNodes) -> OmniRenderNode? {
        guard let root = omniRoot, let rootElement = omniElement(root), maxNodes > 0 else { return nil }
        struct Entry {
            var key: String
            var element: OmniElement
            var parent: Int?
            var depth: Int
            var children: [Int] = []
        }
        var entries = [Entry(key: root, element: rootElement, parent: nil, depth: 1)]
        var next = 0
        while next < entries.count, entries.count < maxNodes {
            let current = entries[next]
            if current.depth < maxDepth {
                for key in current.element.children where entries.count < maxNodes {
                    var ancestor: Int? = next
                    var loops = false
                    while let i = ancestor, !loops {
                        loops = entries[i].key == key
                        ancestor = entries[i].parent
                    }
                    guard !loops, let element = omniElement(key) else { continue }
                    entries[next].children.append(entries.count)
                    entries.append(Entry(key: key, element: element, parent: next, depth: current.depth + 1))
                }
            }
            next += 1
        }
        func node(_ i: Int) -> OmniRenderNode {
            OmniRenderNode(key: entries[i].key, element: entries[i].element, children: entries[i].children.map(node))
        }
        return node(0)
    }
}

/// The largest spec the app keeps or loads, encoded, and how deeply its JSON
/// may nest. The layout is saved after every patch and restored at launch, so
/// one that is too big to handle would otherwise fail on every start.
public let omniMaxSpecBytes = 1 << 20
public let omniMaxSpecDepth = 64

/// `spec` if it is a layout with content within the size and depth bounds.
public func omniLoadableSpec(_ spec: JSONValue) -> JSONValue? {
    guard spec.isOmniSpecWithContent, !spec.nests(deeperThan: omniMaxSpecDepth),
          let data = try? JSONEncoder().encode(spec), data.count <= omniMaxSpecBytes
    else { return nil }
    return spec
}

/// A spec saved with `JSONEncoder`, if it decodes to a loadable layout.
public func omniLoadableSpec(data: Data) -> JSONValue? {
    guard data.count <= omniMaxSpecBytes,
          let spec = try? JSONDecoder().decode(JSONValue.self, from: data) else { return nil }
    return omniLoadableSpec(spec)
}

private extension JSONValue {
    /// Stops as soon as it passes `limit`, so a very deep value costs no more than the limit.
    func nests(deeperThan limit: Int) -> Bool {
        guard limit >= 0 else { return true }
        switch self {
        case .array(let a): return a.contains { $0.nests(deeperThan: limit - 1) }
        case .object(let o): return o.values.contains { $0.nests(deeperThan: limit - 1) }
        default: return false
        }
    }
}

// MARK: Patches

public enum OmniPatchError: Error, Equatable {
    /// The value being patched isn't an object or array.
    case notAContainer(String)
    /// An array segment that isn't `-` or an index at most one past the end.
    /// The bound keeps one patch line from filling memory with nulls.
    case badIndex(String)
    case testFailed(String)
}

private func parsePointer(_ path: String) -> [String] {
    let raw = path.hasPrefix("/") ? String(path.dropFirst()) : path
    return raw.split(separator: "/", omittingEmptySubsequences: false).map {
        $0.replacingOccurrences(of: "~1", with: "/").replacingOccurrences(of: "~0", with: "~")
    }
}

private func isIndex(_ segment: String) -> Bool {
    !segment.isEmpty && segment.allSatisfy(\.isASCII) && segment.allSatisfy(\.isNumber)
}

/// The slot a patch writes in an array: an existing one, or the next one, which appends.
private func arrayIndex(_ segment: String, count: Int, path: String) throws -> Int {
    guard isIndex(segment), let i = Int(segment), i <= count else { throw OmniPatchError.badIndex(path) }
    return i
}

private extension JSONValue {
    var isContainer: Bool {
        switch self {
        case .array, .object: return true
        default: return false
        }
    }

    func get(_ segments: ArraySlice<String>) -> JSONValue? {
        guard let first = segments.first else { return self }
        switch self {
        case .array(let a):
            guard let i = Int(first), a.indices.contains(i) else { return nil }
            return a[i].get(segments.dropFirst())
        case .object(let o):
            return o[first]?.get(segments.dropFirst())
        default:
            return nil
        }
    }

    /// Writes `value` at the path, making the containers on the way where
    /// there is none (a missing value, a null or a scalar): an array when the
    /// next segment is an index or `-`, else an object.
    /// `insert` is `add` on an array (splice in); otherwise the slot is replaced.
    mutating func put(_ segments: ArraySlice<String>, _ value: JSONValue, insert: Bool, path: String) throws {
        guard let segment = segments.first else { return }
        let rest = segments.dropFirst()
        if rest.isEmpty {
            switch self {
            case .array(var a):
                let i = segment == "-" ? a.count : try arrayIndex(segment, count: a.count, path: path)
                if insert || i == a.count { a.insert(value, at: i) } else { a[i] = value }
                self = .array(a)
            case .object(var o):
                o[segment] = value
                self = .object(o)
            default:
                throw OmniPatchError.notAContainer(path)
            }
            return
        }
        let next = rest.first!
        let fresh: JSONValue = isIndex(next) || next == "-" ? .array([]) : .object([:])
        switch self {
        case .array(var a):
            let i = try arrayIndex(segment, count: a.count, path: path)
            var child = i < a.count && a[i].isContainer ? a[i] : fresh
            try child.put(rest, value, insert: insert, path: path)
            if i == a.count { a.append(child) } else { a[i] = child }
            self = .array(a)
        case .object(var o):
            var child = o[segment].flatMap { $0.isContainer ? $0 : nil } ?? fresh
            try child.put(rest, value, insert: insert, path: path)
            o[segment] = child
            self = .object(o)
        default:
            throw OmniPatchError.notAContainer(path)
        }
    }

    /// Removes what the path names; a path that doesn't reach anything changes nothing.
    mutating func delete(_ segments: ArraySlice<String>) {
        guard let segment = segments.first else { return }
        let rest = segments.dropFirst()
        switch self {
        case .array(var a):
            guard let i = Int(segment), a.indices.contains(i) else { return }
            if rest.isEmpty {
                a.remove(at: i)
            } else {
                guard a[i].isContainer else { return }
                a[i].delete(rest)
            }
            self = .array(a)
        case .object(var o):
            if rest.isEmpty {
                o[segment] = nil
            } else {
                guard var child = o[segment], child.isContainer else { return }
                child.delete(rest)
                o[segment] = child
            }
            self = .object(o)
        default:
            return
        }
    }
}

extension JSONValue {
    /// The value at a JSON Pointer; the whole value for `""` or `/`.
    public func value(at path: String) -> JSONValue? {
        if path.isEmpty || path == "/" { return self }
        return get(parsePointer(path)[...])
    }

    /// Applies one patch line (`op`, `path`, and `value` or `from`) the way
    /// json-render does: `add` and `replace` create missing parents, and
    /// `remove`, `move` and `copy` of a missing path change nothing. A
    /// missing `value` writes null.
    public mutating func applyOmniPatch(_ patch: JSONValue) throws {
        guard let op = patch["op"]?.stringValue, let path = patch["path"]?.stringValue else { return }
        let segments = parsePointer(path)[...]
        switch op {
        case "add":
            try put(segments, patch["value"] ?? .null, insert: true, path: path)
        case "replace":
            try put(segments, patch["value"] ?? .null, insert: false, path: path)
        case "remove":
            delete(segments)
        case "move", "copy":
            guard let from = patch["from"]?.stringValue, !from.isEmpty, let moved = value(at: from) else { return }
            if op == "move" { delete(parsePointer(from)[...]) }
            try put(segments, moved, insert: true, path: path)
        case "test":
            if value(at: path) != patch["value"] { throw OmniPatchError.testFailed(path) }
        default:
            return
        }
    }
}

/// A patch line, or nil for anything else: a line that isn't a JSON object
/// with an `op` and a `path`.
public func parseOmniPatchLine(_ line: String) -> JSONValue? {
    let trimmed = line.trimmingCharacters(in: .whitespacesAndNewlines)
    guard trimmed.hasPrefix("{"),
          let patch = try? JSONDecoder().decode(JSONValue.self, from: Data(trimmed.utf8)),
          let op = patch["op"]?.stringValue, !op.isEmpty, patch["path"] != nil
    else { return nil }
    return patch
}

// MARK: The model's stream

/// Splits the model's output into prose and patch lines, as json-render's
/// `createMixedStreamParser`: patches inside a ```` ```spec ```` fence, or a
/// bare patch line outside one. Prose comes back a line at a time with its
/// line break, blank lines included.
public struct OmniStreamParser: Sendable {
    public enum Piece: Equatable, Sendable {
        case text(String)
        case patch(JSONValue)
    }

    private var buffer = ""
    private var inFence = false

    public init() {}

    public mutating func push(_ chunk: String) -> [Piece] {
        buffer += chunk
        // Split on the scalar: Swift reads "\r\n" as one Character, which
        // `split(separator: "\n")` would never match.
        var lines = buffer.components(separatedBy: "\n")
        buffer = lines.removeLast()
        return lines.compactMap { process($0, lineBreak: "\n") }
    }

    public mutating func flush() -> [Piece] {
        defer { buffer = "" }
        guard !buffer.isEmpty else { return [] }
        return process(buffer, lineBreak: "").map { [$0] } ?? []
    }

    private mutating func process(_ line: String, lineBreak: String) -> Piece? {
        let trimmed = line.trimmingCharacters(in: .whitespacesAndNewlines)
        if !inFence, trimmed.hasPrefix("```spec") {
            inFence = true
            return nil
        }
        if inFence, trimmed == "```" {
            inFence = false
            return nil
        }
        if let patch = parseOmniPatchLine(trimmed) { return .patch(patch) }
        return inFence ? nil : .text(line + lineBreak)
    }
}

// MARK: The user's turn

/// The last turn sent to the model: the request, with the current layout
/// when there is one so the model patches it rather than starting over.
/// The same text json-render's `buildUserPrompt` writes in patch mode.
public func omniUserPrompt(_ prompt: String, currentSpec: JSONValue?) -> String {
    if let spec = currentSpec, spec.isOmniSpecWithContent {
        return [
            "CURRENT UI STATE (already loaded, DO NOT recreate existing elements):",
            "```",
            spec.jsonStringified(indent: 2),
            "```",
            "",
            "USER REQUEST: \(prompt)",
            "",
            "Output ONLY the JSON Patch lines needed for the change.",
        ].joined(separator: "\n")
    }
    return prompt + "\n\nRemember: Output /root first, then interleave /elements and /state patches so the UI "
        + "fills in progressively as it streams. Output each state patch right after the elements that use it, "
        + "one per array item."
}

extension JSONValue {
    /// JSON laid out like JavaScript's `JSON.stringify(value, null, indent)`,
    /// with keys sorted since this type doesn't keep their order.
    public func jsonStringified(indent: Int) -> String {
        var out = ""
        write(to: &out, indent: indent, depth: 0)
        return out
    }

    private func write(to out: inout String, indent: Int, depth: Int) {
        let pad = String(repeating: " ", count: indent * (depth + 1))
        let close = String(repeating: " ", count: indent * depth)
        switch self {
        case .null: out += "null"
        case .bool(let b): out += b ? "true" : "false"
        case .number(let n): out += jsNumber(n)
        case .string(let s): out += jsString(s)
        case .array(let a):
            if a.isEmpty { out += "[]"; return }
            out += "[\n"
            for (i, item) in a.enumerated() {
                out += pad
                item.write(to: &out, indent: indent, depth: depth + 1)
                out += i == a.count - 1 ? "\n" : ",\n"
            }
            out += close + "]"
        case .object(let o):
            if o.isEmpty { out += "{}"; return }
            out += "{\n"
            let keys = o.keys.sorted()
            for (i, key) in keys.enumerated() {
                out += pad + jsString(key) + ": "
                o[key]!.write(to: &out, indent: indent, depth: depth + 1)
                out += i == keys.count - 1 ? "\n" : ",\n"
            }
            out += close + "}"
        }
    }
}

private func jsNumber(_ n: Double) -> String {
    guard n.isFinite else { return "null" }
    if n == n.rounded(), abs(n) < 1e15 { return String(Int64(n)) }
    return String(n)
}

private func jsString(_ s: String) -> String {
    var out = "\""
    for scalar in s.unicodeScalars {
        switch scalar {
        case "\"": out += "\\\""
        case "\\": out += "\\\\"
        case "\n": out += "\\n"
        case "\r": out += "\\r"
        case "\t": out += "\\t"
        case "\u{08}": out += "\\b"
        case "\u{0C}": out += "\\f"
        default:
            if scalar.value < 0x20 {
                out += String(format: "\\u%04x", scalar.value)
            } else {
                out.unicodeScalars.append(scalar)
            }
        }
    }
    return out + "\""
}
