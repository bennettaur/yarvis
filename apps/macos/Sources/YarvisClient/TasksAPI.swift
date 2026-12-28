import Foundation

// MARK: - Tasks (the server's tasks routes)

/// A task on the shared list, the user's or Yarvis's, as the Tasks page shows it. Named apart from
/// Swift's `Task`; `WorkspaceTask` is the smaller shape a workspace links.
public struct UserTask: Decodable, Sendable, Identifiable, Equatable, Hashable {
    public enum Status: String, Decodable, Sendable { case open, done }
    public enum Scope: String, Decodable, Sendable, CaseIterable { case daily, weekly }
    /// Whose job it is: the user's, or one the assistant took on itself.
    public enum Owner: String, Decodable, Sendable { case user, yarvis }
    /// Who wrote it down. `agent` is a coding agent, over the MCP endpoint.
    public enum Reporter: String, Decodable, Sendable { case user, yarvis, agent }

    /// How far along it is, when someone has said.
    public enum Stage: String, Decodable, Sendable {
        case inProgress = "in_progress"
        case blocked
        case wontDo = "wont_do"

        public var label: String {
            switch self {
            case .inProgress: return "In progress"
            case .blocked: return "Blocked"
            case .wontDo: return "Won't do"
            }
        }
    }

    public struct Note: Decodable, Sendable, Equatable, Hashable {
        public var at: String
        public var text: String

        public init(at: String, text: String) {
            self.at = at
            self.text = text
        }
    }

    public var id: String
    public var title: String
    public var status: Status
    public var scope: Scope
    /// `YYYY-MM-DD`, or nil for a task with no fixed day.
    public var targetDate: String?
    public var notes: String?
    public var owner: Owner
    public var reporter: Reporter
    /// What a coding agent calls itself, such as "claude-code". Unverified.
    public var reporterName: String?
    public var stage: Stage?
    /// `urgent`, `high`, `medium` or `low`.
    public var priority: String?
    public var dueAt: String?
    public var completedAt: String?
    /// Its progress log, oldest first.
    public var progress: [Note]

    public init(id: String, title: String, status: Status = .open, scope: Scope, targetDate: String? = nil,
                notes: String? = nil, owner: Owner = .user, reporter: Reporter = .user,
                reporterName: String? = nil, stage: Stage? = nil, priority: String? = nil, dueAt: String? = nil,
                completedAt: String? = nil, progress: [Note] = []) {
        self.id = id
        self.title = title
        self.status = status
        self.scope = scope
        self.targetDate = targetDate
        self.notes = notes
        self.owner = owner
        self.reporter = reporter
        self.reporterName = reporterName
        self.stage = stage
        self.priority = priority
        self.dueAt = dueAt
        self.completedAt = completedAt
        self.progress = progress
    }

    private enum CodingKeys: String, CodingKey {
        case id, title, status, scope, targetDate, notes, owner, reporter, reporterName, stage, priority, dueAt
        case completedAt, progress
    }

    /// A server too old to send an owner only has the user's tasks to send.
    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        self.init(
            id: try c.decode(String.self, forKey: .id),
            title: try c.decode(String.self, forKey: .title),
            status: try c.decode(Status.self, forKey: .status),
            scope: try c.decode(Scope.self, forKey: .scope),
            targetDate: try c.decodeIfPresent(String.self, forKey: .targetDate),
            notes: try c.decodeIfPresent(String.self, forKey: .notes),
            owner: try c.decodeIfPresent(Owner.self, forKey: .owner) ?? .user,
            reporter: try c.decodeIfPresent(Reporter.self, forKey: .reporter) ?? .user,
            reporterName: try c.decodeIfPresent(String.self, forKey: .reporterName),
            stage: try c.decodeIfPresent(Stage.self, forKey: .stage),
            priority: try c.decodeIfPresent(String.self, forKey: .priority),
            dueAt: try c.decodeIfPresent(String.self, forKey: .dueAt),
            completedAt: try c.decodeIfPresent(String.self, forKey: .completedAt),
            progress: try c.decodeIfPresent([Note].self, forKey: .progress) ?? [])
    }

    /// Who added it, when that wasn't the user.
    public var reporterLabel: String? {
        guard owner == .user else { return nil }
        switch reporter {
        case .user: return nil
        case .yarvis: return "Added by Yarvis"
        case .agent: return "Added by \(reporterName ?? "a coding agent")"
        }
    }

    /// The name to suggest for its workspace. It heads the instructions the
    /// workspace's sessions load, so an agent's title stays out of it.
    public var workspaceName: String { reporter == .agent ? "Task \(id.prefix(8))" : title }

    /// The last three notes of an open task: they say what a blocked one waits on.
    public var recentProgress: [Note] { status == .open ? Array(progress.suffix(3)) : [] }
}

extension YarvisClient {
    public func openTasks(owner: UserTask.Owner) async throws -> [UserTask] {
        try await get([UserTask].self, Self.sidecar("/api/tasks?status=open&owner=\(owner.rawValue)"))
    }

    /// The most recently finished tasks, newest first.
    public func doneTasks(owner: UserTask.Owner, limit: Int) async throws -> [UserTask] {
        try await get([UserTask].self,
                      Self.sidecar("/api/tasks?status=done&owner=\(owner.rawValue)&limit=\(limit)"))
    }

    @discardableResult
    public func createUserTask(title: String, scope: UserTask.Scope, targetDate: String?) async throws -> UserTask {
        try await post(UserTask.self, Self.sidecar("/api/tasks"), body: .object([
            "title": .string(title),
            "scope": .string(scope.rawValue),
            "targetDate": targetDate.map(JSONValue.string) ?? .null,
        ]))
    }

    @discardableResult
    public func completeUserTask(id: String) async throws -> UserTask {
        try await post(UserTask.self, Self.sidecar("/api/tasks/\(encodePathSegment(id))/complete"))
    }

    public func reopenUserTask(id: String) async throws {
        try await send("PATCH", Self.sidecar("/api/tasks/\(encodePathSegment(id))"),
                       body: .object(["status": .string("open")]))
    }

    public func deleteUserTask(id: String) async throws {
        try await send("DELETE", Self.sidecar("/api/tasks/\(encodePathSegment(id))"))
    }
}

// MARK: - Grouping and dates (`TasksPanel.tsx`)

/// Today as `YYYY-MM-DD` on the user's own calendar, as the web's `localDay`,
/// so both clients date a new task and pick its group the same way.
public func taskToday(now: Date = Date(), timeZone: TimeZone = .current) -> String {
    now.formatted(Date.ISO8601FormatStyle(timeZone: timeZone).year().month().day())
}

public struct TaskGroups: Equatable, Sendable {
    public var overdue: [UserTask] = []
    public var today: [UserTask] = []
    /// Daily tasks dated after today.
    public var upcoming: [UserTask] = []
    /// Weekly tasks and undated daily ones, unless overdue.
    public var weekly: [UserTask] = []
    /// What coding agents added, whatever its date, so a busy agent can't
    /// bury what the user planned.
    public var fromAgents: [UserTask] = []

    /// Sorts the user's open tasks into the page's groups. Every task lands in exactly
    /// one, so none drops off the page. A daily task dated after today, which
    /// the assistant's tools can create, goes under Upcoming.
    public init(_ tasks: [UserTask], today todayDate: String) {
        for task in tasks {
            if task.reporter == .agent {
                fromAgents.append(task)
            } else if let target = task.targetDate, target < todayDate {
                overdue.append(task)
            } else if task.scope == .weekly || task.targetDate == nil {
                weekly.append(task)
            } else if task.targetDate == todayDate {
                today.append(task)
            } else {
                upcoming.append(task)
            }
        }
    }
}

public func taskIsOverdue(_ target: String?, today: String) -> Bool {
    guard let target else { return false }
    return target < today
}

/// The date chip for a task's target date, relative to today: Today,
/// Tomorrow, Yesterday, a weekday within the week ahead, "3d ago", or a
/// short date such as "Oct 14".
public func describeTaskDate(_ target: String, today: String, calendar: Calendar = .current,
                             locale: Locale = .current) -> String {
    if target == today { return "Today" }
    guard let t = localMidnight(target, calendar), let now = localMidnight(today, calendar) else { return target }
    // Rounded, as the web does, so a day 23 or 25 hours long still counts as one.
    let diff = Int((t.timeIntervalSince(now) / 86_400).rounded())
    if diff == 1 { return "Tomorrow" }
    if diff == -1 { return "Yesterday" }
    // A FormatStyle rather than a DateFormatter per call: chips are drawn on
    // every render and hover, and Foundation caches the formatter behind a style.
    let style = Date.FormatStyle(locale: locale, calendar: calendar, timeZone: calendar.timeZone)
    if diff > 1 && diff < 7 { return t.formatted(style.weekday(.wide)) }
    if diff < 0 { return "\(-diff)d ago" }
    return t.formatted(style.month(.abbreviated).day())
}

private func localMidnight(_ iso: String, _ calendar: Calendar) -> Date? {
    let parts = iso.split(separator: "-").compactMap { Int($0) }
    guard parts.count == 3 else { return nil }
    return calendar.date(from: DateComponents(year: parts[0], month: parts[1], day: parts[2]))
}
