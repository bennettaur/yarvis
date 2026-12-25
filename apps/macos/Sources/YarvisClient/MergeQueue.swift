import Foundation

// The My PRs tab's Ready to merge queue, from the web's `MergeQueueSection`.
// The server decides what is ready and writes each blocker's label.

/// Why a PR can't merge yet.
public struct MergeBlocker: Decodable, Sendable, Equatable, Hashable {
    public var kind: String
    public var label: String

    public init(kind: String, label: String) {
        self.kind = kind
        self.label = label
    }
}

/// One of the user's open PRs, judged for the queue. GitHub only.
public struct MergeQueueEntry: Sendable, Equatable {
    public var summary: PrSummary
    /// The commit the verdict is about; a merge from the queue is pinned to it.
    public var headSha: String
    public var mergeMethod: MergeMethod?
    public var ready: Bool
    public var blockers: [MergeBlocker]

    public init(summary: PrSummary, headSha: String, mergeMethod: MergeMethod?, ready: Bool, blockers: [MergeBlocker]) {
        self.summary = summary
        self.headSha = headSha
        self.mergeMethod = mergeMethod
        self.ready = ready
        self.blockers = blockers
    }
}

/// `GET /api/github/merge-queue`.
public struct MergeQueue: Sendable, Equatable {
    /// Ready PRs first, oldest first (the order "Merge all" takes), then the rest.
    public var entries: [MergeQueueEntry]
    /// The user has more open PRs than the queue read.
    public var truncated: Bool

    public init(entries: [MergeQueueEntry], truncated: Bool) {
        self.entries = entries
        self.truncated = truncated
    }

    public var ready: [MergeQueueEntry] { entries.filter(\.ready) }
    public var blocked: [MergeQueueEntry] { entries.filter { !$0.ready } }
}

/// What a "Merge all" did: the PRs it merged, and the one it stopped at, if any.
public struct QueueMergeResult: Sendable, Equatable {
    public struct Stopped: Sendable, Equatable {
        public var ref: PrRef
        public var reason: String

        public init(ref: PrRef, reason: String) {
            self.ref = ref
            self.reason = reason
        }
    }

    public var merged: [PrRef]
    public var stopped: Stopped?

    public init(merged: [PrRef], stopped: Stopped?) {
        self.merged = merged
        self.stopped = stopped
    }

    public var message: String {
        let numbers = merged.map { "#\($0.number)" }.joined(separator: ", ")
        let done = numbers.isEmpty ? "Nothing merged." : "Merged \(numbers)."
        guard let stopped else { return done }
        return "\(done) Stopped at #\(stopped.ref.number): \(stopped.reason)"
    }
}

extension MergeMethod {
    /// As a ready PR's row names it.
    public var queueLabel: String {
        switch self {
        case .merge: return "merge commit"
        case .squash: return "squash"
        case .rebase: return "rebase"
        }
    }
}

public func mergeQueueButtonLabel(ready: Int, merging: Bool) -> String {
    if merging { return "Merging…" }
    return ready == 1 ? "Merge" : "Merge all \(ready)"
}

public func mergeQueueConfirmation(ready: Int) -> String {
    "Merge \(ready == 1 ? "this PR" : "these \(ready) PRs, in order")?"
}

/// What to say when the merge request itself failed. The server answers a 4xx
/// before it merges anything. After any other failure it may have merged some.
public func queueMergeFailure(_ error: Error) -> String {
    let message = error.localizedDescription
    switch error {
    case YarvisError.unauthorized, YarvisError.reauthRequired, YarvisError.invalidURL: return message
    case YarvisError.http(let status, _, _) where (400..<500).contains(status): return message
    default:
        let ended = message.last.map { ".!?…".contains($0) } ?? true
        return "\(message)\(ended ? "" : ".") Some PRs may have merged."
    }
}

/// The queue on show, the inline confirm and the last merge run. Every section
/// on screen shares it: the PRs page's, or those in Omni's widgets.
public struct MergeQueueState: Sendable, Equatable {
    public private(set) var queue: MergeQueue?
    public private(set) var loadError: String?
    public private(set) var confirming = false
    public private(set) var merging = false
    public private(set) var message: String?
    public private(set) var mergeError: String?
    /// Goes up when a run merged something, or may have, so the PR lists load again.
    public private(set) var listReloads = 0
    private var sectionsOnScreen = 0
    private var loadRun = 0
    private var loading = false
    private var loadStartedAt: TimeInterval = 0
    /// When the queue on show was asked for. Nil when it has to be read again.
    private var queueAsOf: TimeInterval?
    private var askedAt: TimeInterval = 0

    public init() {}

    /// Every `now` below is a time on one clock.
    ///
    /// Returns the run to finish the load with, or nil while a merge runs,
    /// since the queue is read again when it ends.
    public mutating func startLoad(at now: TimeInterval) -> Int? {
        guard !merging else { return nil }
        loadRun += 1
        loading = true
        loadStartedAt = now
        return loadRun
    }

    /// A section came on screen. Returns a run to load with, or nil when none
    /// is needed: a load costs several GitHub calls, so, as on the web, a queue
    /// under a minute old is kept. A load already running is waited for.
    public mutating func cameOnScreen(at now: TimeInterval) -> Int? {
        sectionsOnScreen += 1
        if loading { return nil }
        if let queueAsOf, now - queueAsOf < 60 { return nil }
        return startLoad(at: now)
    }

    /// The server may have restarted or events were missed. With no section on
    /// screen, the next one to come on screen loads instead.
    public mutating func resync(at now: TimeInterval) -> Int? {
        if sectionsOnScreen > 0 { return startLoad(at: now) }
        loadRun += 1
        loading = false
        queueAsOf = nil
        return nil
    }

    public mutating func loaded(_ run: Int, _ queue: MergeQueue) {
        guard run == loadRun else { return }
        // The user agreed to the PRs, commits and merge methods that were on show, not to these.
        if self.queue?.ready.map(Pin.init) != queue.ready.map(Pin.init) { confirming = false }
        self.queue = queue
        loadError = nil
        loading = false
        queueAsOf = loadStartedAt
    }

    public mutating func loadFailed(_ run: Int, _ message: String) {
        guard run == loadRun else { return }
        loadError = message
        loading = false
        queueAsOf = nil
    }

    public mutating func askToMerge(at now: TimeInterval) {
        guard !merging, let queue, !queue.ready.isEmpty else { return }
        askedAt = now
        confirming = true
    }

    /// Cancel appears where the button that asked was, so the second click of
    /// a double click lands on it. That click isn't an answer.
    public mutating func cancelMerge(at now: TimeInterval, doubleClick: TimeInterval) {
        guard now - askedAt > doubleClick else { return }
        confirming = false
    }

    /// The PRs to merge, in the order shown. Nil unless the user was asked
    /// first, so a second click can't start a second run. A click within
    /// `doubleClick` seconds of asking is the end of a double click, not an answer.
    public mutating func startMerge(at now: TimeInterval, doubleClick: TimeInterval) -> [MergeQueueEntry]? {
        guard confirming, !merging, now - askedAt > doubleClick, let queue else { return nil }
        confirming = false
        merging = true
        message = nil
        mergeError = nil
        // A load already on its way could answer with the queue from before the merge.
        loadRun += 1
        loading = false
        queueAsOf = nil
        return queue.ready
    }

    public mutating func merged(_ result: QueueMergeResult) {
        merging = false
        message = result.message
        if !result.merged.isEmpty { listReloads += 1 }
    }

    public mutating func mergeFailed(_ message: String) {
        merging = false
        mergeError = message
        listReloads += 1
    }

    /// A section went off screen. The last one to go ends the confirm and
    /// dismisses the last result. A run still going reports when it ends.
    public mutating func wentOffScreen() {
        sectionsOnScreen = max(0, sectionsOnScreen - 1)
        guard sectionsOnScreen == 0 else { return }
        confirming = false
        message = nil
        mergeError = nil
    }

    private struct Pin: Equatable {
        var ref: PrRef
        var headSha: String
        var mergeMethod: MergeMethod?

        init(_ entry: MergeQueueEntry) {
            ref = entry.summary.ref
            headSha = entry.headSha
            mergeMethod = entry.mergeMethod
        }
    }
}
