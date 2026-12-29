import Foundation

// The Reflect page: how well PR verification has been doing, a report per
// period. Mirrors the web's `verificationReports.ts` and `reflect/`.

/// One report in the list. Newest first, as the server sends them.
public struct ReportEntry: Codable, Sendable, Equatable, Identifiable {
    public var id: String
    public var periodStart: String
    public var periodEnd: String
    /// The days a scheduled report covers, the end not included; nil for one
    /// made by hand.
    public var startDate: String?
    public var endDate: String?
    public var openedAt: String?

    /// The first and last day, and when one made by hand was made, since a
    /// day can have several.
    public func periodLabel(calendar: Calendar = .current, locale: Locale = .current) -> String {
        var day = Date.FormatStyle(locale: locale, calendar: calendar, timeZone: calendar.timeZone)
            .month(.abbreviated).day()
        day.capitalizationContext = .beginningOfSentence
        if let startDate, let endDate, let first = localDate(startDate, calendar),
           let end = localDate(endDate, calendar), let last = calendar.date(byAdding: .day, value: -1, to: end) {
            return "\(first.formatted(day)) to \(last.formatted(day))"
        }
        guard let start = parseISODate(periodStart), let made = parseISODate(periodEnd) else { return periodEnd }
        let time = Date.FormatStyle(date: .omitted, time: .shortened, locale: locale, calendar: calendar,
                                    timeZone: calendar.timeZone)
        return "\(start.formatted(day)) to \(made.formatted(day)), \(made.formatted(time))"
    }
}

/// Midnight on a `YYYY-MM-DD` day in the calendar's own time zone.
private func localDate(_ day: String, _ calendar: Calendar) -> Date? {
    let parts = day.split(separator: "-").compactMap { Int($0) }
    guard parts.count == 3 else { return nil }
    return calendar.date(from: DateComponents(year: parts[0], month: parts[1], day: parts[2]))
}

/// What came of a problem a check raised, in column order.
public enum ReportOutcome: String, Codable, Sendable, CaseIterable {
    case real, rejected, ignored, notOpened, unknown

    public var label: String {
        switch self {
        case .real: return "Real"
        case .rejected: return "Rejected"
        case .ignored: return "Ignored"
        case .notOpened: return "Not opened"
        case .unknown: return "Unknown"
        }
    }

    public var hint: String {
        switch self {
        case .real: return "You agreed, posted it or sent it to a workspace"
        case .rejected: return "You rejected it or dropped its draft"
        case .ignored: return "You opened the PR's report and did nothing about it"
        case .notOpened: return "You decided without opening the PR's report"
        case .unknown: return "From before Yarvis recorded which PRs' reports you opened"
        }
    }

    /// The other columns show only when a check has something in them.
    var alwaysShown: Bool { self != .notOpened && self != .unknown }
}

public struct CheckTally: Codable, Sendable, Equatable {
    public var section: String
    public var label: String
    public var real: Int
    public var rejected: Int
    public var ignored: Int
    public var notOpened: Int
    public var unknown: Int

    public subscript(_ outcome: ReportOutcome) -> Int {
        switch outcome {
        case .real: return real
        case .rejected: return rejected
        case .ignored: return ignored
        case .notOpened: return notOpened
        case .unknown: return unknown
        }
    }
}

public struct VerificationReportDetail: Codable, Sendable, Equatable, Identifiable {
    public struct Pr: Codable, Sendable, Equatable {
        public var label: String
        /// Where opening it goes, in the attention items' nav target shape.
        public var target: JSONValue
    }

    public struct Item: Codable, Sendable, Equatable {
        public var section: String
        public var title: String
        public var path: String?
        public var line: Int?
        /// The label of one of the report's `prs`.
        public var pr: String
        public var outcome: ReportOutcome
    }

    public struct Agreement: Codable, Sendable, Equatable {
        public var label: String
        public var answered: Int
        public var agreed: Int
        /// Nil when there are too few answers for one.
        public var percent: Int?
        public var tooHigh: Int
        public var tooLow: Int

        public var text: String {
            var parts = ["agreed with \(agreed) of \(answered)" + (percent.map { " (\($0)%)" } ?? "")]
            if tooHigh > 0 { parts.append("\(tooHigh) too harsh") }
            if tooLow > 0 { parts.append("\(tooLow) too lenient") }
            return parts.joined(separator: ", ")
        }
    }

    public struct Reason: Codable, Sendable, Equatable {
        public var check: String
        public var pr: String
        public var title: String
        public var reason: String
    }

    /// A PR comment of the user's where the report showed nothing.
    public struct Missed: Codable, Sendable, Equatable {
        public var pr: String
        public var path: String
        public var line: Int?
        public var comment: String
    }

    /// What someone else, or a review bot, wrote on one of the user's own PRs
    /// where the report showed nothing.
    public struct ReviewerFound: Codable, Sendable, Equatable {
        public var pr: String
        public var author: String
        public var path: String
        public var line: Int?
        public var comment: String
    }

    public var id: String
    public var summary: String
    public var prs: [Pr]
    public var checks: [CheckTally]
    /// Checks that raised nothing, by label.
    public var silentChecks: [String]
    /// Checks that didn't finish on some commit.
    public var failedChecks: [String]
    public var items: [Item]
    public var agreement: [Agreement]
    public var reasons: [Reason]
    public var missed: [Missed]
    /// The user's own PRs the checks ran on in the period, or with a comment
    /// in `reviewersFound`. Both are nil on a report from before they were counted.
    public var ownPrs: [Pr]?
    public var reviewersFound: [ReviewerFound]?
    /// The PRs whose comments couldn't all be read, by label.
    public var commentsUnread: [String]
    /// The providers that couldn't say who the user is.
    public var accountsUnread: [String]
    public var suggestions: ReportSuggestions

    /// Every PR the report names.
    public var linkedPrs: [Pr] { prs + (ownPrs ?? []) }

    /// The table's columns.
    public var shownOutcomes: [ReportOutcome] {
        ReportOutcome.allCases.filter { outcome in outcome.alwaysShown || checks.contains { $0[outcome] > 0 } }
    }

    /// A check's problems, in the table's column order.
    public func items(of check: CheckTally) -> [Item] {
        shownOutcomes.flatMap { outcome in items.filter { $0.section == check.section && $0.outcome == outcome } }
    }
}

public struct ReportSuggestions: Codable, Sendable, Equatable {
    public enum State: String, Codable, Sendable { case tooFewAnswers, running, failed, done }

    /// How many the user isn't shown, by why.
    public struct LeftOut: Codable, Sendable, Equatable {
        public var named: Int
        public var repeated: Int
        public var unsupported: Int
        public var overLimit: Int
    }

    public struct Item: Codable, Sendable, Equatable, Identifiable {
        public var id: String
        public var title: String
        public var change: String
        /// What supports it, as counted by the server.
        public var evidence: String?
        /// The user sent it to a workspace.
        public var started: Bool
        /// Nil until started, and once that workspace is deleted.
        public var workspaceId: String?
    }

    public var state: State
    public var error: String?
    public var leftOut: LeftOut
    /// What the run that wrote them cost, for information.
    public var costUsd: Double?
    public var items: [Item]

    /// Why some aren't shown, and what asking cost.
    public var about: String {
        var parts: [String] = []
        if leftOut.named > 0 { parts.append("\(leftOut.named) left out: they named something from your PRs.") }
        if leftOut.repeated > 0 { parts.append("\(leftOut.repeated) left out: they were suggested before.") }
        if leftOut.unsupported > 0 {
            parts.append("\(leftOut.unsupported) left out: nothing in the report supports them.")
        }
        if leftOut.overLimit > 0 { parts.append("\(leftOut.overLimit) left out: a report shows at most 10.") }
        if let costUsd { parts.append("Asking cost $\(String(format: "%.2f", costUsd)).") }
        return parts.joined(separator: " ")
    }

    public var waiting: [Item] { items.filter { !$0.started } }

    /// The ticked ones a session can start with. One dismissed or started
    /// since it was ticked doesn't count.
    public func picked(_ ticked: Set<String>) -> [String] {
        waiting.map(\.id).filter(ticked.contains)
    }
}

public enum ReportSchedule: String, Codable, Sendable, CaseIterable {
    case off, weekly, biweekly

    public var label: String {
        switch self {
        case .off: return "Only when I ask"
        case .weekly: return "Every week"
        case .biweekly: return "Every two weeks"
        }
    }
}

extension YarvisClient {
    private static let reportsPath = sidecar("/api/verification-reports")
    private static func reportPath(_ id: String, _ rest: String = "") -> String {
        "\(reportsPath)/\(encodePathSegment(id))\(rest)"
    }

    public func verificationReports() async throws -> [ReportEntry] {
        struct List: Decodable { var reports: [ReportEntry] }
        return try await get(List.self, Self.reportsPath).reports
    }

    public func verificationReport(id: String) async throws -> VerificationReportDetail {
        try await get(VerificationReportDetail.self, Self.reportPath(id))
    }

    /// Makes a report on the days up to today and returns its id.
    public func makeVerificationReport() async throws -> String {
        struct Made: Decodable { var id: String }
        return try await post(Made.self, Self.reportsPath).id
    }

    public func markVerificationReportOpened(id: String) async throws {
        _ = try await send("POST", Self.reportPath(id, "/opened"))
    }

    /// Reads the comments a report couldn't, and adds them to it.
    public func readReportCommentsAgain(id: String) async throws {
        _ = try await send("POST", Self.reportPath(id, "/comments"))
    }

    /// Asks for a report's suggestions again, after a run that failed.
    public func retryReportSuggestions(id: String) async throws {
        _ = try await send("POST", Self.reportPath(id, "/suggestions"))
    }

    /// Opens a workspace on Yarvis's repo for the ticked suggestions and returns its id.
    @discardableResult
    public func startReportSession(id: String, suggestionIds: [String]) async throws -> String {
        struct Started: Decodable { var workspaceId: String }
        let body: JSONValue = .object(["suggestionIds": .array(suggestionIds.map(JSONValue.string))])
        return try await post(Started.self, Self.reportPath(id, "/session"), body: body).workspaceId
    }

    private struct ReportSettings: Decodable { var schedule: ReportSchedule }

    public func reportSchedule() async throws -> ReportSchedule {
        try await get(ReportSettings.self, Self.reportsPath + "/settings").schedule
    }

    public func saveReportSchedule(_ schedule: ReportSchedule) async throws -> ReportSchedule {
        let body: JSONValue = .object(["schedule": .string(schedule.rawValue)])
        let data = try await send("PUT", Self.reportsPath + "/settings", body: body)
        return try Self.decode(ReportSettings.self, data).schedule
    }
}
