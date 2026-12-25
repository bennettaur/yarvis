import Foundation

/// How much of the user's Chrome browsing is stored (`/api/browser-history`).
/// Recording is turned on in the Chrome extension, so the app only sees how
/// much there is, sets how long it is kept, and deletes it.
public struct BrowserHistoryStatus: Codable, Sendable, Equatable {
    public static let maxRetentionDays = 365

    public var retentionDays: Int
    /// Page visits stored.
    public var count: Int
    /// When the oldest of them started; nil with none stored.
    public var oldestAt: String?

    public init(retentionDays: Int, count: Int, oldestAt: String? = nil) {
        self.retentionDays = retentionDays
        self.count = count
        self.oldestAt = oldestAt
    }

    /// The typed limit as a number of days, or nil when the server would refuse it.
    public static func retentionDays(from draft: String) -> Int? {
        guard let days = Int(draft.trimmingCharacters(in: .whitespaces)),
              (1...maxRetentionDays).contains(days) else { return nil }
        return days
    }

    /// The line above the limit, as on the web.
    public func stored(locale: Locale = .current, timeZone: TimeZone = .current) -> String {
        guard count > 0, let oldestAt, let date = parseISODate(oldestAt) else { return "No pages stored." }
        var day = Date.FormatStyle(date: .numeric, time: .omitted, locale: locale)
        day.timeZone = timeZone
        return "\(count) page \(count == 1 ? "visit" : "visits") stored, since \(date.formatted(day))."
    }
}

extension YarvisClient {
    private static let browserHistoryPath = sidecar("/api/browser-history")

    public func browserHistory() async throws -> BrowserHistoryStatus {
        try await get(BrowserHistoryStatus.self, Self.browserHistoryPath)
    }

    public func saveBrowserHistoryRetention(days: Int) async throws -> BrowserHistoryStatus {
        try Self.decode(BrowserHistoryStatus.self,
                        await send("PUT", Self.browserHistoryPath,
                                   body: .object(["retentionDays": .number(Double(days))])))
    }

    public func deleteBrowserHistory() async throws -> BrowserHistoryStatus {
        try Self.decode(BrowserHistoryStatus.self, await send("DELETE", Self.browserHistoryPath))
    }
}
