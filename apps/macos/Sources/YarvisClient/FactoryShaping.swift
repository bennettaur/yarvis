import Foundation

// Shaping runs, as the web's `lib/factoryShaping.ts`.

/// How a run opens: research on an idea first, or an interview first.
public enum ShapingKind: String, Sendable, CaseIterable, Identifiable {
    case pitch, feature

    public var id: String { rawValue }

    public var label: String { self == .pitch ? "Pitch an idea" : "Talk through a feature" }

    public var hint: String {
        self == .pitch ? "Researches first, then interviews you."
            : "Interviews you first, then checks the plan against what exists."
    }
}

/// The form that starts a shaping run.
public struct ShapingForm: Sendable, Equatable {
    /// The server's limits.
    public static let maxTitle = 200
    public static let maxPitch = 20_000

    public var kind = ShapingKind.pitch
    public var title = "" { didSet { title = clipScalars(title, to: Self.maxTitle) } }
    public var pitch = "" { didSet { pitch = clipScalars(pitch, to: Self.maxPitch) } }

    public init() {}

    var trimmedTitle: String { title.trimmingCharacters(in: .whitespacesAndNewlines) }
    var trimmedPitch: String { pitch.trimmingCharacters(in: .whitespacesAndNewlines) }

    public var isReady: Bool { !trimmedTitle.isEmpty && !trimmedPitch.isEmpty }

    /// Empties what was started and keeps the kind for the next one.
    public mutating func clear() {
        title = ""
        pitch = ""
    }
}

/// A pitch or feature being turned into requirements, in a session the user
/// talks to. It names no line and no repo.
public struct ShapingRun: Codable, Sendable, Equatable, Identifiable {
    public var id: String
    public var title: String
    public var pitch: String
    /// `active` or `done`.
    public var status: String
    public var workspaceId: String?
    /// `creating`, `active`, `archiving`, `archived` or `error`.
    public var workspaceStatus: String?
    /// Why the workspace couldn't be set up or removed.
    public var workspaceError: String?
    public var createdAt: String
    public var finishedAt: String?

    public var isActive: Bool { status == "active" }
    public var isEnding: Bool { workspaceStatus == "archiving" }
    /// The workspace is being removed, and nothing has gone wrong with that.
    public var isFinishing: Bool { isEnding && workspaceError == nil }

    /// Shown where the terminal goes while there is no session to attach to.
    public var noSessionText: String {
        switch workspaceStatus {
        case "active": return "No session is running. Open the workspace to start one."
        case "creating": return "Starting the session…"
        default: return "The session isn't running."
        }
    }
}

public struct ShapingDoc: Codable, Sendable, Equatable {
    /// Nil until the session writes the file, or when `problem` is set.
    public var content: String?
    /// Names the version read, so a save can't overwrite a newer one. Nil
    /// once the run is finished.
    public var hash: String?
    /// Why a doc that is there can't be shown.
    public var problem: String?

    public func emptyText(_ run: ShapingRun) -> String {
        problem ?? (run.isActive ? "The session writes the requirements here as you talk."
                        : "The run finished without a requirements doc.")
    }
}

/// The user's edit of the doc. `hash` is of the version being edited, so a
/// save is refused when the session has written a newer one since.
public struct ShapingDocEdit: Sendable, Equatable {
    public var text: String
    public let hash: String

    public init?(_ doc: ShapingDoc) {
        guard let content = doc.content, let hash = doc.hash else { return nil }
        text = content
        self.hash = hash
    }

    public func isStale(_ doc: ShapingDoc) -> Bool { doc.hash != nil && doc.hash != hash }
}

/// One repo's build in a run started from a plan.
public struct PlanBuild: Codable, Sendable, Equatable, Identifiable {
    /// The factory run's, so a plan's repos share it.
    public var runId: String
    public var repo: String
    public var status: String

    public var id: String { "\(runId):\(repo)" }
    public var label: String { "\(repo): \(status.replacingOccurrences(of: "_", with: " "))" }

    enum CodingKeys: String, CodingKey {
        case runId = "id"
        case repo, status
    }
}

public struct ShapingRunDetail: Codable, Sendable, Equatable {
    public var run: ShapingRun
    public var doc: ShapingDoc
    public var builds: [PlanBuild]
}

/// Everything the user reviews before accepting a plan.
public struct PlanReview: Codable, Sendable, Equatable {
    public struct RepoPlan: Codable, Sendable, Equatable {
        public var cloneUrl: String
        public var criteria: [String]
        /// Playbook text for a repo that isn't registered yet.
        public var buildAndTest: String
        public var tooling: String
        /// The `owner/name` of a repo Yarvis already has.
        public var registered: String?
    }

    public struct Line: Codable, Sendable, Equatable, Identifiable {
        public var id: String
        public var name: String
        /// Nil for the built-in line, which builds in any repo.
        public var repos: [String]?
    }

    /// Names exactly this version. Nil when there is no doc to build.
    public var hash: String?
    public var doc: String?
    public var title: String
    public var repos: [RepoPlan]
    public var lines: [Line]
    public var problem: String?
}

/// A plan as the user edits it before accepting it.
public struct PlanDraft: Sendable, Equatable {
    public struct RepoDraft: Sendable, Equatable, Identifiable {
        public let id: Int
        public var cloneUrl: String
        /// One criterion a line.
        public var criteria: String
        public var buildAndTest: String
        public var tooling: String
        public let registered: String?

        public var name: String { registered ?? cloneUrl }
    }

    public let review: PlanReview
    public var title: String
    public var lineId: String
    public var repos: [RepoDraft]

    public init(_ review: PlanReview) {
        self.review = review
        title = review.title
        lineId = review.lines.first?.id ?? ""
        repos = review.repos.enumerated().map { i, repo in
            RepoDraft(id: i, cloneUrl: repo.cloneUrl, criteria: Self.nonBlank(repo.criteria).joined(separator: "\n"),
                      buildAndTest: repo.buildAndTest, tooling: repo.tooling, registered: repo.registered)
        }
    }

    /// A line builds only in its own repos.
    public var lines: [PlanReview.Line] {
        review.lines.filter { line in
            guard let builds = line.repos else { return true }
            return repos.allSatisfy { $0.registered.map(builds.contains) ?? false }
        }
    }

    /// The line picked, or the first that still fits the repos kept.
    public var effectiveLineId: String { lines.contains { $0.id == lineId } ? lineId : lines.first?.id ?? "" }

    /// Whether the user changed anything since it was loaded.
    public var isEdited: Bool { self != PlanDraft(review) }

    public var canAccept: Bool { review.hash != nil && !repos.isEmpty }

    /// Takes the user's edit of a repo. One since dropped stays dropped.
    public mutating func update(_ repo: RepoDraft) {
        if let i = repos.firstIndex(where: { $0.id == repo.id }) { repos[i] = repo }
    }

    public mutating func drop(_ repo: RepoDraft) {
        repos.removeAll { $0.id == repo.id }
    }

    /// What accepting sends, or nil when there is nothing to accept. A
    /// registered repo's playbook drafts aren't shown, so they aren't sent.
    var body: JSONValue? {
        guard let hash = review.hash, canAccept else { return nil }
        return .object([
            "hash": .string(hash), "title": .string(title), "lineId": .string(effectiveLineId),
            "repos": .array(repos.map { repo in
                .object([
                    "cloneUrl": .string(repo.cloneUrl),
                    "criteria": .array(Self.criteria(repo.criteria).map(JSONValue.string)),
                    "buildAndTest": .string(repo.registered == nil ? repo.buildAndTest : ""),
                    "tooling": .string(repo.registered == nil ? repo.tooling : ""),
                ])
            }),
        ])
    }

    /// Splits on every line break the editor draws, so a criterion is a line the user saw.
    private static func criteria(_ text: String) -> [String] {
        nonBlank(text.split(whereSeparator: \.isNewline).map(String.init))
    }

    private static func nonBlank(_ lines: [String]) -> [String] {
        lines.filter { !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
    }
}

/// What Accept and build depends on or sits under. It counts a click only
/// once this has stayed the same for a moment, so a click meant for something
/// else can't start builds. Text the user is typing is left out.
public struct PlanShown: Sendable, Equatable {
    var review: PlanReview
    var repos: [Int]
    var lineId: String
    var above: [String?]

    /// `above` is anything over the plan that can come and go on its own.
    public init(_ draft: PlanDraft, above: [String?]) {
        review = draft.review
        repos = draft.repos.map(\.id)
        lineId = draft.effectiveLineId
        self.above = above
    }
}

extension YarvisClient {
    private static func shapingPath(_ id: String, _ rest: String = "") -> String {
        sidecar("/api/factory/shaping/\(encodePathSegment(id))\(rest)")
    }

    public func shapingRuns() async throws -> [ShapingRun] {
        struct List: Decodable { var runs: [ShapingRun] }
        return try await get(List.self, Self.sidecar("/api/factory/shaping")).runs
    }

    public func startShapingRun(_ form: ShapingForm) async throws -> ShapingRun {
        struct Started: Decodable { var run: ShapingRun }
        return try await post(Started.self, Self.sidecar("/api/factory/shaping"), body: .object([
            "kind": .string(form.kind.rawValue), "title": .string(form.trimmedTitle), "pitch": .string(form.trimmedPitch),
        ])).run
    }

    public func shapingRun(id: String) async throws -> ShapingRunDetail {
        try await get(ShapingRunDetail.self, Self.shapingPath(id))
    }

    public func shapingPlan(id: String) async throws -> PlanReview {
        try await get(PlanReview.self, Self.shapingPath(id, "/plan"))
    }

    /// The server checks up to 10 new repos one after another, for up to 30
    /// seconds each, before it answers.
    private static let acceptTimeout: TimeInterval = 6 * 60

    /// Starts one run with a ticket per repo. The server refuses it when the
    /// session has changed the plan since the draft was loaded.
    public func acceptShapingPlan(id: String, _ draft: PlanDraft) async throws {
        guard let body = draft.body else { return }
        try await send("POST", Self.shapingPath(id, "/accept"), body: body, timeout: Self.acceptTimeout)
    }

    public func saveShapingDoc(id: String, _ edit: ShapingDocEdit) async throws {
        try await send("PUT", Self.shapingPath(id, "/doc"),
                       body: .object(["content": .string(edit.text), "hash": .string(edit.hash)]))
    }

    /// Ends the run and deletes its workspace. The server keeps the doc.
    public func finishShapingRun(id: String) async throws {
        try await send("POST", Self.shapingPath(id, "/finish"))
    }
}
