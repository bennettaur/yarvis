import Foundation

// Where a file's review threads, new comments and line questions hang in a
// code view, and how this session's writes stay on screen until the
// provider's refetched threads carry them.

/// A line on one side that has something hanging below it.
public struct ZoneAnchor: Hashable, Sendable {
    public var side: DiffSide
    public var line: Int

    public init(side: DiffSide, line: Int) {
        self.side = side
        self.line = line
    }
}

/// Where a new comment goes: its last line, and its first for a range.
public struct CommentTarget: Hashable, Sendable {
    public var side: DiffSide
    public var line: Int
    public var startLine: Int?
    /// The commits on screen when the lines were picked, which their numbers count in.
    public var seen: SeenCommits?

    public init(side: DiffSide, line: Int, startLine: Int? = nil, seen: SeenCommits? = nil) {
        self.side = side
        self.line = line
        self.startLine = startLine
        self.seen = seen
    }

    public var anchor: ZoneAnchor { ZoneAnchor(side: side, line: line) }

    public func contains(side: DiffSide, line: Int) -> Bool {
        side == self.side && line >= (startLine ?? self.line) && line <= self.line
    }
}

/// Lines picked on one side by pressing at `anchor` and dragging, or
/// shift-clicking, to `head`, which can be above it.
public struct CodeLineRange: Hashable, Sendable {
    public var side: DiffSide
    public var anchor: Int
    public var head: Int

    public init(side: DiffSide, anchor: Int, head: Int) {
        self.side = side
        self.anchor = anchor
        self.head = head
    }

    public init(side: DiffSide, line: Int) {
        self.init(side: side, anchor: line, head: line)
    }

    public var lines: ClosedRange<Int> { min(anchor, head)...max(anchor, head) }

    public func contains(side: DiffSide, line: Int) -> Bool {
        side == self.side && lines.contains(line)
    }

    /// What a gutter action started on `anchor` covers: the lines dragged
    /// over, or for a press that stayed on its line, the selection it is in.
    public func acting(in selection: CodeLineRange?) -> CodeLineRange {
        guard anchor == head, let selection, selection.contains(side: side, line: anchor) else { return self }
        return selection
    }

    /// Moves the range's end to `pair`'s line. A row that takes no comment on
    /// the range's side leaves it alone.
    public mutating func drag(over pair: DiffPair, layout: DiffLayout) {
        guard gutterSides(pair, layout: layout).contains(side),
              let line = side == .left ? pair.old : pair.new else { return }
        head = line
    }
}

/// Which sides a row takes comments on: the side each line shown is from, so
/// a removed line comments on the old file and an unchanged one on the new.
public func gutterSides(_ pair: DiffPair, layout: DiffLayout) -> [DiffSide] {
    switch layout {
    case .unified: pair.new != nil ? [.right] : pair.old != nil ? [.left] : []
    case .split: (pair.old != nil ? [.left] : []) + (pair.new != nil ? [.right] : [])
    }
}

/// Whether a line is shaded: in the range being dragged for a comment, or
/// without a drag, selected or covered by the open composer.
public func isLineShaded(side: DiffSide, line: Int, drag: CodeLineRange?, selection: CodeLineRange?,
                         composing: CommentTarget?) -> Bool {
    if let drag { return drag.acting(in: selection).contains(side: side, line: line) }
    return selection?.contains(side: side, line: line) == true
        || composing?.contains(side: side, line: line) == true
}

/// The lines the composer covers after a comment action on `lines`, shown at
/// `seen`. With `extend` it grows the open composer, if that is on the same
/// side of the same commit.
public func composerTarget(_ current: CommentTarget?, side: DiffSide, lines: ClosedRange<Int>,
                           extend: Bool, seen: SeenCommits? = nil) -> CommentTarget {
    var target = CommentTarget(side: side, line: lines.lowerBound, seen: seen)
    if extend, let current, current.side == side, current.seen?.headSha == seen?.headSha {
        target = extendTarget(current, to: lines.lowerBound)
    }
    return extendTarget(target, to: lines.upperBound)
}

/// The composer's range after a shift-click on `line`.
public func extendTarget(_ current: CommentTarget, to line: Int) -> CommentTarget {
    let first = min(current.startLine ?? current.line, current.line, line)
    let last = max(current.line, line)
    return first < last
        ? CommentTarget(side: current.side, line: last, startLine: first, seen: current.seen) : current
}

/// What a comment covers, when the line it hangs under doesn't say it. `shownHead`
/// is the commit on screen; a comment opened at a different one names it.
public func composerLabel(_ target: CommentTarget, shownHead: String?) -> String? {
    let lines = "Commenting on \(describeLines(line: target.line, side: target.side, startLine: target.startLine))"
    if let sha = target.seen?.headSha, sha != shownHead { return "\(lines) at \(sha.prefix(7))" }
    return needsLineLabel(side: target.side, startLine: target.startLine) ? lines : nil
}

private func fileName(_ side: DiffSide) -> String { side == .left ? "old" : "new" }

/// "lines 4–9" for a range, "line 4" otherwise, with the old file named. A
/// range that starts in one file and ends in the other names both, since its
/// two numbers count lines in different files.
public func describeLines(line: Int, side: DiffSide, startLine: Int? = nil, startSide: DiffSide? = nil) -> String {
    let startSide = startSide ?? side
    if let startLine, startSide != side {
        return "\(fileName(startSide)) line \(startLine) to \(fileName(side)) line \(line)"
    }
    let lines = startLine.map { $0 < line ? "lines \($0)–\(line)" : "line \(line)" } ?? "line \(line)"
    return side == .left ? "\(lines) (old)" : lines
}

/// Whether a comment's position is worth spelling out: a plain comment on
/// one new-file line isn't, since the line it hangs under says as much.
public func needsLineLabel(side: DiffSide, startLine: Int?) -> Bool {
    startLine != nil || side == .left
}

/// "GitHub" or "Azure DevOps" for a link into either; nil for anything else,
/// which then gets no link.
public func threadProviderName(_ url: String) -> String? {
    guard let parsed = URL(string: url), ["http", "https"].contains(parsed.scheme?.lowercased() ?? ""),
          let host = parsed.host?.lowercased() else { return nil }
    if host == "github.com" || host.hasSuffix(".github.com") { return "GitHub" }
    if host == "dev.azure.com" || host.hasSuffix(".visualstudio.com") { return "Azure DevOps" }
    return nil
}

// MARK: Optimistic writes

/// A comment body as compared with the provider's echo: its line endings
/// and the composer's trim don't count.
public func comparableBody(_ body: String) -> String {
    body.replacingOccurrences(of: "\r\n", with: "\n").trimmingCharacters(in: .whitespacesAndNewlines)
}

/// A reply posted this session, shown until the refetched thread carries it.
public struct PostedReply: Hashable, Sendable {
    public var id: Int
    public var threadId: String
    public var body: String
    /// The thread's comment count when posted. Only a later comment can be
    /// this reply: a short one ("done", "+1") often repeats an earlier one.
    public var afterCount: Int

    public init(id: Int, threadId: String, body: String, afterCount: Int) {
        self.id = id
        self.threadId = threadId
        self.body = body
        self.afterCount = afterCount
    }
}

public func replyIsPending(_ reply: PostedReply, threads: [String: PrThread]) -> Bool {
    guard let thread = threads[reply.threadId] else { return true }
    let body = comparableBody(reply.body)
    return !thread.comments.dropFirst(reply.afterCount).contains { comparableBody($0.body) == body }
}

/// The resolve and unresolve overrides the server hasn't agreed with yet.
public func pendingOverrides(_ overrides: [String: Bool], threads: [String: PrThread]) -> [String: Bool] {
    overrides.filter { threads[$0.key]?.isResolved != $0.value }
}

/// A line comment posted this session, shown until a thread on its line carries it.
public struct PostedLineComment: Hashable, Sendable {
    public var id: Int
    public var target: CommentTarget
    public var body: String

    public init(id: Int, target: CommentTarget, body: String) {
        self.id = id
        self.target = target
        self.body = body
    }
}

/// The posted comments no thread on the same side and line carries yet.
public func pendingLineComments(_ posted: [PostedLineComment], threads: [PrThread]) -> [PostedLineComment] {
    let byAnchor = threadsByAnchor(threads)
    return posted.filter { p in
        !(byAnchor[p.target.anchor] ?? []).contains { thread in
            thread.comments.contains { comparableBody($0.body) == comparableBody(p.body) }
        }
    }
}

/// The ones posted on the commit on screen. A comment on an older commit has
/// no line to wait under in the newer one.
public func commentsOnScreen(_ posted: [PostedLineComment], shownHead: String?) -> [PostedLineComment] {
    posted.filter { $0.target.seen?.headSha == shownHead }
}

/// A file's placed threads by the side and line they hang below.
public func threadsByAnchor(_ threads: [PrThread]) -> [ZoneAnchor: [PrThread]] {
    var map: [ZoneAnchor: [PrThread]] = [:]
    for thread in threads {
        guard let line = thread.line else { continue }
        map[ZoneAnchor(side: thread.side, line: line), default: []].append(thread)
    }
    return map
}

// MARK: Placing things in a file

/// A file's threads split into those a code view can place under a line and
/// those it can't: outdated, or with no line left on the current diff.
public func splitThreads(_ threads: [PrThread], path: String) -> (inline: [PrThread], outdated: [PrThread]) {
    var inline: [PrThread] = []
    var outdated: [PrThread] = []
    for thread in threads where thread.path == path {
        if thread.isOutdated || thread.line == nil { outdated.append(thread) } else { inline.append(thread) }
    }
    return (inline, outdated)
}

/// Whether the user is writing a comment or a reply: in the diff of `path`,
/// which folding would lose, or anywhere on the PR when it is nil.
/// `composing` holds the paths with a comment box open, `replying` the ids of
/// the threads with a reply box open.
public func hasOpenCommentBox(in path: String?, composing: Set<String>, replying: Set<String>,
                              threads: [PrThread]) -> Bool {
    guard let path else { return !composing.isEmpty || threads.contains { replying.contains($0.id) } }
    return composing.contains(path)
        || splitThreads(threads, path: path).inline.contains { replying.contains($0.id) }
}

/// Every line with comments below it, one per side and line, top to bottom
/// with the old side first on a shared line.
public func commentAnchors(threads: [PrThread], pending: [ZoneAnchor], composer: ZoneAnchor?) -> [ZoneAnchor] {
    var set = Set<ZoneAnchor>()
    for t in threads { if let line = t.line { set.insert(ZoneAnchor(side: t.side, line: line)) } }
    set.formUnion(pending)
    if let composer { set.insert(composer) }
    return set.sorted { ($0.line, $0.side.rawValue) < ($1.line, $1.side.rawValue) }
}

/// The new-file lines with an answer below them, or the question composer.
/// An answer hangs under the last line it was asked about.
public func insightLines(_ insights: [PrInsight], asking: Int?) -> [Int] {
    var lines = Set(insights.map(\.endLine))
    if let asking { lines.insert(asking) }
    return lines.sorted()
}

public func insightsAtLine(_ insights: [PrInsight], line: Int) -> [PrInsight] {
    insights.filter { $0.endLine == line }
}

/// The insights grouped by path, newest first as the list holds them.
public func insightsByPath(_ insights: [PrInsight]) -> [String: [PrInsight]] {
    Dictionary(grouping: insights, by: \.path)
}

/// Answered against a head the PR has since moved past. An unknown head
/// (empty) never makes one stale.
public func insightIsStale(_ insight: PrInsight, currentSha: String) -> Bool {
    !currentSha.isEmpty && insight.headSha != currentSha
}

/// Lines `start` to `end` (1-based, inclusive) of `content`, sent with a
/// question so the agent sees what the reader sees. Split as the code view
/// splits (`splitFileLines`), so a CRLF file's lines go without their "\r".
public func linesText(_ content: String, start: Int, end: Int) -> String {
    let lines = splitFileLines(content)
    let from = max(0, start - 1)
    let to = min(lines.count, max(start, end))
    guard from < to else { return "" }
    return lines[from..<to].joined(separator: "\n")
}

/// The current text of the lines a comment covers, for a suggested change.
/// Nil where one can't be applied (GitHub applies a `suggestion` block only to
/// the new file's lines, and Azure Repos isn't offered one), a line's text isn't
/// known, or the lines on screen (`shownHead`) aren't the comment's commit.
public func suggestionText(ref: PrRef, target: CommentTarget, shownHead: String?,
                           lineText: (Int) -> String?) -> String? {
    guard case .github = ref, target.side == .right, target.seen?.headSha == shownHead else { return nil }
    var lines: [String] = []
    // A composer's range is always ordered, but a backwards one would trap.
    for line in (target.startLine ?? target.line)...max(target.startLine ?? target.line, target.line) {
        guard let text = lineText(line) else { return nil }
        lines.append(text)
    }
    return lines.joined(separator: "\n")
}

/// Why an action on a PR wasn't sent.
public struct ReviewRefused: LocalizedError {
    public let errorDescription: String?
    public init(errorDescription: String?) { self.errorDescription = errorDescription }
}

/// Posts a comment at the commit its lines were picked at, which can be older
/// than the one on screen by the time it is sent.
public func postLineComment(client: YarvisClient, ref: PrRef, path: String, target: CommentTarget,
                            body: String) async throws -> PostedComment {
    // Without the commit, the line could mean something else on the newest one.
    guard let seen = target.seen, seen.headSha != nil else {
        throw ReviewRefused(errorDescription: "The commit of this diff isn't known, so the comment could land on "
            + "the wrong line. Copy it, close this box, reload the diff, then comment on the lines again.")
    }
    let comment = NewPrComment(path: path, line: target.line, body: body, side: target.side,
                               startLine: target.startLine)
    return try await client.postPrComment(ref, comment, seen: seen)
}

/// `body` with a `suggestion` block for `lines` added on a line of its own.
/// The fence is one backtick longer than any run inside the lines, so code
/// that has its own fence (a Markdown file) can't close the block early.
public func appendingSuggestion(_ body: String, lines: String) -> String {
    var longest = 0
    var run = 0
    for character in lines {
        run = character == "`" ? run + 1 : 0
        longest = max(longest, run)
    }
    let fence = String(repeating: "`", count: max(3, longest + 1))
    let lead = body.isEmpty || body.hasSuffix("\n") ? "" : "\n"
    return body + lead + fence + "suggestion\n" + lines + "\n" + fence + "\n"
}

/// "1 outdated thread", "3 outdated threads".
public func outdatedThreadsLabel(_ threads: [PrThread]) -> String {
    "\(threads.count) outdated \(threads.count == 1 ? "thread" : "threads")"
}
