import Foundation

/// A quick choice for how long an approval may cover later requests.
public struct GrantDuration: Equatable, Sendable, Identifiable {
    public let secs: Int
    public let label: String
    public var id: Int { secs }
}

/// The same choices and rules as the web's approvals list. Keep the durations
/// in step with `GRANT_DURATIONS` in `src/components/ApprovalsList.tsx`; the
/// server caps them at `MAX_GRANT`.
public enum SigningGrant {
    public static let durations: [GrantDuration] = [
        GrantDuration(secs: 60 * 60, label: "1 hour"),
        GrantDuration(secs: 4 * 60 * 60, label: "4 hours"),
        GrantDuration(secs: 8 * 60 * 60, label: "8 hours"),
    ]

    /// The quick choices an approval allows.
    public static func offered(for approval: Approval) -> [GrantDuration] {
        let max = approval.maxAllowForSecs ?? 0
        return durations.filter { $0.secs <= max }
    }

    /// The most minutes the custom field accepts; 0 when the approval covers
    /// only itself.
    public static func maxMinutes(for approval: Approval) -> Int {
        (approval.maxAllowForSecs ?? 0) / 60
    }

    /// Typed minutes as seconds to send, or nil unless they're a whole number
    /// from 1 to `maxMinutes`.
    public static func customSecs(_ typed: String, for approval: Approval) -> Int? {
        let trimmed = typed.trimmingCharacters(in: .whitespaces)
        guard !trimmed.isEmpty, trimmed.allSatisfy(\.isASCIIDigit), let minutes = Int(trimmed),
              minutes >= 1, minutes <= maxMinutes(for: approval)
        else { return nil }
        return minutes * 60
    }
}

private extension Character {
    var isASCIIDigit: Bool { ("0"..."9").contains(self) }
}
