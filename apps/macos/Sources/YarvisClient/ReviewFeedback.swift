import Foundation

// The reviewer's feedback on a verification report's items: whether each was
// right, why not, and what they did with it. From the web's
// `src/lib/reviewWorkspaces/feedback.ts`.

/// Mirrors the server's `FEEDBACK_KINDS` (`review_workspaces/feedback.rs`).
public enum FeedbackKind: String, Codable, Sendable, Equatable {
    case summary, mustRead, mustReadFlag, theme, claim, gap, unclaimed, change, concern, finding, approach, verdict
    case riskLevel, impact, mutation
}

public enum FeedbackVerdict: String, Codable, Sendable, Equatable {
    case accepted, rejected, rerated
}

public enum FeedbackAction: String, Codable, Sendable, Equatable {
    case postedPr = "posted-pr"
    case addedWorkspace = "added-workspace"
    case asked
}

public enum FeedbackRating: String, Codable, Sendable, Equatable, CaseIterable {
    case none, low, medium, high
}

/// An item as the report showed it, stored with the feedback.
public struct FeedbackItem: Codable, Sendable, Equatable, Hashable {
    public var title: String
    public var detail: String
    public var rating: String?
    public var path: String?
    public var line: Int?

    public init(title: String, detail: String, rating: String? = nil, path: String? = nil, line: Int? = nil) {
        self.title = title
        self.detail = detail
        self.rating = rating
        self.path = path
        self.line = line
    }
}

/// Mirrors the server's `ReportFeedback`, less what the tab doesn't read.
public struct ReportFeedback: Codable, Sendable, Equatable, Identifiable {
    public var id: String
    public var runId: String
    public var section: String
    public var kind: String
    public var itemKey: String
    /// Raw values of `FeedbackVerdict` and `FeedbackRating`.
    public var verdict: String?
    public var rating: String?
    public var reason: String?
}

/// What to save on one item: a verdict, taking one back, or something done with it.
public enum FeedbackChange: Sendable, Equatable {
    case verdict(FeedbackVerdict, rating: FeedbackRating? = nil, reason: String? = nil)
    case clearVerdict
    case action(FeedbackAction)
}

public struct FeedbackInput: Sendable, Equatable {
    /// The verification run that wrote `section`, or the mutation run for a `mutation` item.
    public var runId: String
    public var section: String
    public var kind: FeedbackKind
    public var item: FeedbackItem
    public var change: FeedbackChange
    public private(set) var itemKey: String

    public init(runId: String, section: String, kind: FeedbackKind, item: FeedbackItem, change: FeedbackChange) {
        self.runId = runId
        self.section = section
        self.kind = kind
        self.item = item
        self.change = change
        itemKey = feedbackItemKey(kind, item)
    }

    /// Takes back an earlier answer. Nil for a kind this app doesn't know.
    public init?(clearing answer: RejectedBefore.Answer) {
        guard let kind = FeedbackKind(rawValue: answer.kind) else { return nil }
        self.init(runId: answer.runId, section: answer.section, kind: kind, item: answer.item, change: .clearVerdict)
        itemKey = answer.itemKey
    }

    /// Whether the server may put the item in or out of view for it: a rejection
    /// folds, and agreeing or posting brings it back.
    public var changesWhatFolds: Bool {
        switch change {
        case .verdict, .clearVerdict: return true
        case .action(let action): return action == .postedPr
        }
    }

    var body: JSONValue {
        var stored: [String: JSONValue] = ["title": .string(item.title), "detail": .string(item.detail)]
        if let rating = item.rating { stored["rating"] = .string(rating) }
        if let path = item.path { stored["path"] = .string(path) }
        if let line = item.line { stored["line"] = .number(Double(line)) }
        var body: [String: JSONValue] = [
            "runId": .string(runId), "section": .string(section), "kind": .string(kind.rawValue),
            "itemKey": .string(itemKey), "item": .object(stored),
        ]
        switch change {
        case .verdict(let verdict, let rating, let reason):
            body["verdict"] = .string(verdict.rawValue)
            if let rating { body["rating"] = .string(rating.rawValue) }
            if let reason { body["reason"] = .string(reason) }
        case .clearVerdict: body["verdict"] = .null
        case .action(let action): body["action"] = .string(action.rawValue)
        }
        return .object(body)
    }
}

/// Leaves room for the path under the server's 1000-character cap on an item key.
private let maxKeyTitleUnits = 600

/// Which item feedback is about, within one run's section: its kind, text and
/// place. It has to be byte for byte what the web's `JSON.stringify` gives, or
/// what was said in one app wouldn't show in the other.
public func feedbackItemKey(_ kind: FeedbackKind, _ item: FeedbackItem) -> String {
    let title = javaScriptJSONString(Array(item.title.utf16.prefix(maxKeyTitleUnits)))
    let path = javaScriptJSONString(Array((item.path ?? "").utf16))
    return "[\"\(kind.rawValue)\",\(title),\(path),\(item.line.map(String.init) ?? "\"\"")]"
}

/// Works on UTF-16 because the cut can fall inside a character, which
/// `JSON.stringify` writes as an escaped half.
private func javaScriptJSONString(_ all: [UInt16]) -> String {
    var out = "\""
    var pending: [UInt16] = []
    func flush() {
        out += String(decoding: pending, as: UTF16.self)
        pending = []
    }
    func escape(_ unit: UInt16) {
        flush()
        out += "\\u" + String(repeating: "0", count: 4 - String(unit, radix: 16).count) + String(unit, radix: 16)
    }
    var i = 0
    while i < all.count {
        let unit = all[i]
        switch unit {
        case 0x22: flush(); out += "\\\""
        case 0x5C: flush(); out += "\\\\"
        case 0x08: flush(); out += "\\b"
        case 0x09: flush(); out += "\\t"
        case 0x0A: flush(); out += "\\n"
        case 0x0C: flush(); out += "\\f"
        case 0x0D: flush(); out += "\\r"
        case 0..<0x20: escape(unit)
        case 0xD800...0xDBFF where i + 1 < all.count && (0xDC00...0xDFFF).contains(all[i + 1]):
            pending += [unit, all[i + 1]]
            i += 1
        case 0xD800...0xDFFF: escape(unit)
        default: pending.append(unit)
        }
        i += 1
    }
    flush()
    return out + "\""
}

/// Takes back the earlier rejections and the item's own verdict, once each,
/// since any one left would match the item again.
public func undoInputs(_ answers: [RejectedBefore.Answer], own: FeedbackInput?) -> [FeedbackInput] {
    let inputs = answers.compactMap(FeedbackInput.init(clearing:))
    guard let own, !inputs.contains(where: { $0.runId == own.runId && $0.itemKey == own.itemKey }) else { return inputs }
    return inputs + [own]
}

/// Finds what was said about an item: the feedback on the same run, section and key.
public func feedback(_ all: [ReportFeedback], runId: String?, section: String, kind: FeedbackKind,
                     item: FeedbackItem) -> ReportFeedback? {
    guard let runId else { return nil }
    let key = feedbackItemKey(kind, item)
    return all.first { $0.runId == runId && $0.section == section && $0.itemKey == key }
}

/// Whether the reviewer rejected an item on the run whose result is shown.
public func isRejected(_ target: ItemTarget, feedback all: [ReportFeedback], items: [ChecklistItem]) -> Bool {
    let runId = target.runId ?? items.first { $0.section == target.section }?.result?.id
    return feedback(all, runId: runId, section: target.section, kind: target.kind, item: target.item)?.verdict
        == FeedbackVerdict.rejected.rawValue
}
