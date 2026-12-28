import Foundation

/// The shortcuts for working through findings and draft comments.
public enum ReviewItemShortcut: Sendable, Equatable {
    case nextItem, prevItem, accept, drop, edit, viewedNext, decision

    /// The physical keys N, P, A, X, R, V and O.
    init?(keyCode: UInt16) {
        switch keyCode {
        case 45: self = .nextItem
        case 35: self = .prevItem
        case 0: self = .accept
        case 7: self = .drop
        case 15: self = .edit
        case 9: self = .viewedNext
        case 31: self = .decision
        default: return nil
        }
    }
}

/// The drafts shown in the PR's diffs, in the order the files are listed, then by line.
public func draftsInFileOrder(_ drafts: [ReviewDraft], paths: [String], headSha: String?) -> [ReviewDraft] {
    paths.flatMap { path in
        let inFile = inlineDrafts(drafts, path: path, headSha: headSha)
        return draftLines(inFile).flatMap { line in inFile.filter { $0.line == line } }
    }
}

/// The draft last stepped to, and the order at that time, which places it once it is dropped.
public struct DraftCursor: Sendable, Equatable {
    public var id: String
    public var path: String
    public var order: [String]

    public init(id: String, path: String, order: [String]) {
        self.id = id
        self.path = path
        self.order = order
    }
}

/// The draft after or before the cursor, wrapping round. With no cursor it
/// starts at the file on screen, or the PR's first or last draft.
public func stepDraft(_ drafts: [ReviewDraft], cursor: DraftCursor?, paths: [String], path: String?,
                      forward: Bool) -> ReviewDraft? {
    let dir = forward ? 1 : -1
    if let cursor, let at = cursor.order.firstIndex(of: cursor.id) {
        let count = cursor.order.count
        for i in 1...count {
            let id = cursor.order[((at + dir * i) % count + count) % count]
            if let draft = drafts.first(where: { $0.id == id }) { return draft }
        }
    }
    let ordered = forward ? drafts : drafts.reversed()
    guard let path, let file = paths.firstIndex(of: path) else { return ordered.first }
    return ordered.first { ((paths.firstIndex(of: $0.path) ?? -1) - file) * dir >= 0 } ?? ordered.first
}

/// Where `steps` (true is forward) lead. They start at the `focused` draft, or
/// at the cursor, unless the reader has opened another file by hand since.
public func takeDraftSteps(_ steps: [Bool], drafts: [ReviewDraft], cursor: DraftCursor?, focused: String?,
                           paths: [String], path: String?) -> DraftCursor? {
    let order = drafts.map(\.id)
    var cursor = cursor
    if let draft = drafts.first(where: { $0.id == focused }) {
        cursor = DraftCursor(id: draft.id, path: draft.path, order: order)
    } else if path != nil, cursor?.path != path {
        cursor = nil
    }
    for forward in steps {
        guard let next = stepDraft(drafts, cursor: cursor, paths: paths, path: path, forward: forward) else { return nil }
        cursor = DraftCursor(id: next.id, path: next.path, order: order)
    }
    return cursor
}

/// The report item after or before `from` among those on screen, wrapping
/// round. When `from` isn't there any more it goes on from `place`, where it was.
public func stepFinding<ID: Equatable>(_ shown: [ID], from: ID?, place: Int?, forward: Bool) -> ID? {
    guard !shown.isEmpty else { return nil }
    let count = shown.count
    if let from, let at = shown.firstIndex(of: from) { return shown[(at + (forward ? 1 : -1) + count) % count] }
    if from != nil, let place { return shown[((forward ? place : min(place, count) - 1) + count) % count] }
    return forward ? shown.first : shown.last
}
