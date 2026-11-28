import Foundation

// MARK: - Tasks (sidecar `tasks/routes.ts`)

/// One of the user's own tasks, as the Tasks page shows it. Named apart from
/// Swift's `Task`; `WorkspaceTask` is the smaller shape a workspace links.
public struct UserTask: Codable, Sendable, Identifiable, Equatable, Hashable {
    public enum Status: String, Codable, Sendable { case open, done }
    public enum Scope: String, Codable, Sendable, CaseIterable { case daily, weekly }

    public var id: String
    public var title: String
    public var status: Status
    public var scope: Scope
    /// `YYYY-MM-DD`, or nil for a task with no fixed day.
    public var targetDate: String?
    public var notes: String?

    public init(id: String, title: String, status: Status = .open, scope: Scope, targetDate: String? = nil,
                notes: String? = nil) {
        self.id = id
        self.title = title
        self.status = status
        self.scope = scope
        self.targetDate = targetDate
        self.notes = notes
    }
}

extension YarvisClient {
    public func openUserTasks() async throws -> [UserTask] {
        try await get([UserTask].self, Self.sidecar("/api/tasks?status=open"))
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

    public func deleteUserTask(id: String) async throws {
        try await send("DELETE", Self.sidecar("/api/tasks/\(encodePathSegment(id))"))
    }
}

// MARK: - Grouping and dates (`TasksPanel.tsx`)

/// Today as `YYYY-MM-DD`. It's the UTC day, as the web's `todayIso` takes it,
/// so both clients date a new task and pick its group the same way.
public func taskToday(now: Date = Date()) -> String {
    let formatter = DateFormatter()
    formatter.calendar = Calendar(identifier: .gregorian)
    formatter.locale = Locale(identifier: "en_US_POSIX")
    formatter.timeZone = TimeZone(identifier: "UTC")
    formatter.dateFormat = "yyyy-MM-dd"
    return formatter.string(from: now)
}

public struct TaskGroups: Equatable, Sendable {
    public var overdue: [UserTask] = []
    public var today: [UserTask] = []
    /// Daily tasks dated after today.
    public var upcoming: [UserTask] = []
    /// Weekly tasks and undated daily ones, unless overdue.
    public var weekly: [UserTask] = []

    /// Sorts open tasks into the page's groups. Every task lands in exactly
    /// one, so none drops off the page. A daily task dated after today, which
    /// the assistant's tools can create, goes under Upcoming.
    public init(_ tasks: [UserTask], today todayDate: String) {
        for task in tasks {
            if let target = task.targetDate, target < todayDate {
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
    let formatter = DateFormatter()
    formatter.calendar = calendar
    formatter.timeZone = calendar.timeZone
    formatter.locale = locale
    if diff > 1 && diff < 7 {
        formatter.setLocalizedDateFormatFromTemplate("EEEE")
        return formatter.string(from: t)
    }
    if diff < 0 { return "\(-diff)d ago" }
    formatter.setLocalizedDateFormatFromTemplate("MMMd")
    return formatter.string(from: t)
}

private func localMidnight(_ iso: String, _ calendar: Calendar) -> Date? {
    let parts = iso.split(separator: "-").compactMap { Int($0) }
    guard parts.count == 3 else { return nil }
    return calendar.date(from: DateComponents(year: parts[0], month: parts[1], day: parts[2]))
}
