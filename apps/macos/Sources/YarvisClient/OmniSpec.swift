import Foundation

// The Omni builder's layout is a json-render spec: `{ root, elements }`, where
// each element is `{ type, props, children }` and children name other
// elements by key. The model edits it with RFC 6902 patch lines. These follow
// `@json-render/core` 0.21 (`applySpecPatch`, `createMixedStreamParser`,
// `buildUserPrompt`), which the web's OmniView uses, so a layout built on one
// client renders the same on the other.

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
        return h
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

    public func omniElement(_ key: String) -> OmniElement? {
        self["elements"]?[key].flatMap(OmniElement.init)
    }

    /// The spec a build starts from when nothing is on the canvas.
    public static let emptyOmniSpec = JSONValue.object(["root": .string(""), "elements": .object([:])])
}

// MARK: Patches

public enum OmniPatchError: Error, Equatable {
    /// The path runs through a string, number, boolean or null.
    case notAContainer(String)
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

    /// Writes `value` at the path, making the missing containers on the way:
    /// an array when the next segment is an index or `-`, else an object.
    /// `insert` is `add` on an array (splice in); otherwise the slot is replaced.
    mutating func put(_ segments: ArraySlice<String>, _ value: JSONValue, insert: Bool, path: String) throws {
        guard let segment = segments.first else { return }
        let rest = segments.dropFirst()
        if rest.isEmpty {
            switch self {
            case .array(var a):
                if segment == "-" {
                    a.append(value)
                } else if let i = Int(segment), i >= 0 {
                    if insert {
                        a.insert(value, at: min(i, a.count))
                    } else {
                        while a.count <= i { a.append(.null) }
                        a[i] = value
                    }
                }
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
            guard let i = Int(segment), i >= 0 else { throw OmniPatchError.notAContainer(path) }
            while a.count <= i { a.append(.null) }
            var child = a[i].isContainer ? a[i] : fresh
            try child.put(rest, value, insert: insert, path: path)
            a[i] = child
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
    /// `remove`, `move` and `copy` of a missing path change nothing.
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
            guard let from = patch["from"]?.stringValue, !from.isEmpty else { return }
            let moved = value(at: from) ?? .null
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
/// bare patch line outside one. Prose comes back a line at a time without
/// its line break.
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
        return lines.compactMap { process($0) }
    }

    public mutating func flush() -> [Piece] {
        defer { buffer = "" }
        guard !buffer.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty else { return [] }
        return process(buffer).map { [$0] } ?? []
    }

    private mutating func process(_ line: String) -> Piece? {
        let trimmed = line.trimmingCharacters(in: .whitespacesAndNewlines)
        if !inFence, trimmed.hasPrefix("```spec") {
            inFence = true
            return nil
        }
        if inFence, trimmed == "```" {
            inFence = false
            return nil
        }
        if trimmed.isEmpty { return nil }
        if let patch = parseOmniPatchLine(trimmed) { return .patch(patch) }
        return inFence ? nil : .text(line)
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
