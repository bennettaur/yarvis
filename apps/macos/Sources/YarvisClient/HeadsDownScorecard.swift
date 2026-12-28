import Foundation

// What heads-down passes used, and how the mode has been doing week by week,
// worded as the web's `lib/headsDown.ts` and `WeeklyScorecard.tsx`.

public struct TokenUsage: Codable, Sendable, Equatable {
    /// Includes `cacheReadTokens`.
    public var inputTokens: Int
    public var outputTokens: Int
    public var cacheReadTokens: Int
    /// An estimate from list prices. Nil when a model has no price in Yarvis.
    public var costUsd: Double?
    public var models: [String]
    public var steps: Int
    /// The slowest turn's. Nil when no turn got an answer.
    public var firstTokenMs: Double?
    /// The most on any one step.
    public var toolsOffered: Int

    /// Such as "1.2M tokens · ~$0.84".
    public var summary: String {
        let tokens = "\(Self.compact(inputTokens + outputTokens)) tokens"
        guard let costUsd else { return tokens }
        return "\(tokens) · " + (costUsd < 0.01 ? "under $0.01" : "~$" + String(format: "%.2f", costUsd))
    }

    /// The split behind `summary`, for its tooltip.
    public var detail: String {
        let firstToken = firstTokenMs.map { String(format: ", first token within %.1fs", $0 / 1000) } ?? ""
        return "\(Self.compact(inputTokens)) in (\(Self.compact(cacheReadTokens)) from cache), \(Self.compact(outputTokens)) out\n"
            + "\(models.joined(separator: ", ")): \(steps) step\(steps == 1 ? "" : "s"), up to \(toolsOffered) tools offered\(firstToken)"
    }

    static func compact(_ n: Int) -> String {
        n.formatted(.number.notation(.compactName).precision(.fractionLength(0...1)).locale(Locale(identifier: "en_US")))
    }
}

/// How heads-down mode has done, by week.
public struct HeadsDownScorecard: Decodable, Sendable, Equatable {
    public struct Week: Decodable, Sendable, Equatable {
        /// The week's Monday where the server is, as YYYY-MM-DD.
        public var start: String
        public var passes: Int
        public var failedPasses: Int
        /// Passes that ran to their end and changed nothing.
        public var idlePasses: Int
        public var calls: Int
        public var invalidCalls: Int
        public var questions: Int
        public var repeatQuestions: Int
        public var answers: Int
        public var medianAnswerSeconds: Double?
        /// The decision model's verdicts on calls that asked the user: approve, or leave it to them.
        public var modelApproved: Int
        public var modelAsked: Int
        /// Of the calls it approved, those the user has answered, and those they denied.
        public var modelApprovedAnswered: Int
        public var modelApprovedDenied: Int
        public var streamsClosed: Int
        /// Nil when it isn't known for every pass of the week.
        public var tokens: Int?
    }

    public struct Tool: Decodable, Sendable, Equatable {
        public struct Week: Decodable, Sendable, Equatable {
            public var answered: Int
            public var denied: Int
        }

        public var tool: String
        /// One per week of the scorecard.
        public var weeks: [Week]
    }

    /// Oldest first; the last is the week so far.
    public var weeks: [Week]
    /// The user's answers to each tool's approvals. Most denied first.
    public var tools: [Tool]

    /// A table's row: its name, what hovering it says, and a value per week.
    public struct Row: Sendable, Equatable, Identifiable {
        public var id: String
        public var label: String
        public var hint: String?
        public var values: [String]
    }

    public func headings(calendar: Calendar = .current) -> [String] {
        weeks.enumerated().map { i, week in
            if i == weeks.count - 1 { return "This week" }
            let parts = week.start.split(separator: "-").compactMap { Int($0) }
            guard parts.count == 3,
                  let date = calendar.date(from: DateComponents(year: parts[0], month: parts[1], day: parts[2]))
            else { return week.start }
            return date.formatted(Date.FormatStyle(locale: calendar.locale ?? .current, calendar: calendar,
                                                   timeZone: calendar.timeZone).month(.abbreviated).day())
        }
    }

    public var rows: [Row] {
        func row(_ label: String, _ hint: String? = nil, _ value: (Week) -> String) -> Row {
            Row(id: label, label: label, hint: hint, values: weeks.map(value))
        }
        return [
            row("Passes") { String($0.passes) },
            row("Failed") { Self.share($0.failedPasses, $0.passes) },
            row("Changed nothing",
                "Finished, but only looked things up or its actions were refused. An MCP call that reported an error may still count as a change.") {
                Self.share($0.idlePasses, $0.passes)
            },
            row("Invalid tool calls", "A tool it didn't have, or arguments the tool doesn't take") {
                Self.share($0.invalidCalls, $0.calls)
            },
            row("Asked you again", "Questions and approvals it had already put to you") {
                Self.share($0.repeatQuestions, $0.questions)
            },
            row("Your usual time to answer", "Half your answers came sooner") { week in
                week.medianAnswerSeconds.map { "\(Self.duration($0)) (\(week.answers) answered)" } ?? "–"
            },
            row("Decision model approved",
                "With auto mode on trial or on, of the calls that still asked you. It left the rest to you.") {
                Self.share($0.modelApproved, $0.modelApproved + $0.modelAsked)
            },
            row("You denied those", "Of the calls it approved, counting only the ones you've answered") {
                Self.share($0.modelApprovedDenied, $0.modelApprovedAnswered)
            },
            row("Work streams done") { week in
                guard let tokens = week.tokens, tokens > 0 else { return String(week.streamsClosed) }
                let perMillion = Double(week.streamsClosed) / (Double(tokens) / 1_000_000)
                return "\(week.streamsClosed) (\(String(format: "%.1f", perMillion)) per 1M tokens)"
            },
        ]
    }

    /// "Approvals you denied", by the tool's own name; the hint is its full registry id.
    public var toolRows: [Row] {
        tools.map { tool in
            let parts = tool.tool.split(separator: ":", maxSplits: 2, omittingEmptySubsequences: false)
            let name = tool.tool.hasPrefix("mcp:") && parts.count == 3 ? String(parts[2]) : tool.tool
            return Row(id: tool.tool, label: name, hint: tool.tool, values: tool.weeks.map { Self.share($0.denied, $0.answered) })
        }
    }

    /// "3 of 12 (25%)", or a dash when there was nothing to count.
    static func share(_ count: Int, _ total: Int) -> String {
        total == 0 ? "–" : "\(count) of \(total) (\(Int((Double(count) / Double(total) * 100).rounded()))%)"
    }

    /// "42s", "7m", "2h 5m".
    static func duration(_ seconds: Double) -> String {
        let whole = Int(seconds.rounded())
        if whole < 60 { return "\(whole)s" }
        let minutes = Int((Double(whole) / 60).rounded())
        return minutes < 60 ? "\(minutes)m" : "\(minutes / 60)h \(minutes % 60)m"
    }
}

extension YarvisClient {
    public func headsDownScorecard() async throws -> HeadsDownScorecard {
        try await get(HeadsDownScorecard.self, Self.sidecar("/api/heads-down/scorecard"))
    }
}
