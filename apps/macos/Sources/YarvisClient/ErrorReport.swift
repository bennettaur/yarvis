import Foundation

/// "Report this error": a failure written up as a GitHub issue on Yarvis's own
/// repo, the same report the web UI builds (`src/lib/errorReport.ts`). The
/// issue is public, so everything passes through `redactSecrets`, and the
/// user reads and edits it before anything is filed.
public enum ErrorReport {
    /// The repo reports are filed in. The server accepts it as a create target
    /// even when the user doesn't pull its issues.
    public static let owner = "bennettaur"
    public static let repo = "yarvis"
    /// How many of the server's newest log lines a report carries.
    public static let logLines = 40

    // Caps that keep a report well under GitHub's 65,536-character body limit.
    private static let detailChars = 8000
    private static let logLineChars = 500
    private static let titleChars = 100

    /// Each pattern and its replacement, applied in order; the same list as the
    /// web's `REDACTIONS`. Private keys and URL passwords go first, so the
    /// generic `name=value` rule can't half-match them.
    private static let redactions: [(NSRegularExpression, String)] = ([
        (#"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----"#, "[redacted private key]", false),
        (#"([a-z][a-z0-9+.-]*://)[^\s/:@]+:[^\s/@]+@"#, "$1[redacted]@", true),
        (#"\b(Bearer|Basic|token)\s+[A-Za-z0-9._~+/=-]{8,}"#, "$1 [redacted]", true),
        (#"\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|sk-[A-Za-z0-9_-]{16,}|xox[abposr]-[A-Za-z0-9-]{10,}|AKIA[0-9A-Z]{16}|AIza[0-9A-Za-z_-]{35}|glpat-[A-Za-z0-9_-]{20,})"#, "[redacted]", false),
        (#"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}"#, "[redacted]", false),
        (#"\b((?:api[_-]?key|apikey|access[_-]?token|refresh[_-]?token|id[_-]?token|token|secret|client[_-]?secret|password|passwd|pwd|otp|totp)["']?\s*[:=]\s*["']?)[^\s"'&,;}]+"#, "$1[redacted]", true),
        (#"\b(?!git@)[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b"#, "[email]", false),
        (#"(/Users/|/home/|[A-Z]:\\Users\\)[^/\\\s]+"#, "$1[user]", false),
    ] as [(String, String, Bool)]).map { pattern, replacement, ignoreCase in
        // swiftlint:disable:next force_try
        (try! NSRegularExpression(pattern: pattern, options: ignoreCase ? [.caseInsensitive] : []), replacement)
    }

    /// Removes what a public issue mustn't carry: tokens, keys, passwords,
    /// email addresses and the user's name in home folder paths. It works by
    /// pattern and can miss a secret with no recognizable shape, which is why
    /// the report is shown for review first.
    public static func redactSecrets(_ text: String) -> String {
        redactions.reduce(text) { out, rule in
            rule.0.stringByReplacingMatches(in: out, range: NSRange(out.startIndex..., in: out), withTemplate: rule.1)
        }
    }

    /// The issue's title and Markdown body, redacted. `logError` says why the
    /// log is missing when it couldn't be read.
    public static func build(view: String, message: String, detail: String?, appVersion: String, os: String,
                             logLines: [String], logError: String? = nil) -> (title: String, body: String) {
        let firstLine = message.split(separator: "\n", omittingEmptySubsequences: false).first
            .map { $0.trimmingCharacters(in: .whitespaces) } ?? ""
        let title = redactSecrets(clip("Error report: \(firstLine.isEmpty ? "Unknown error" : firstLine)", titleChars))

        var lines = [
            "## What happened", "",
            "_Describe what you were doing when the error appeared._", "",
            "## Error", "",
            "- **View:** \(view)",
            "- **App version:** \(appVersion)",
            "- **OS:** \(os)", "",
            "### Message", "",
            fenced(message),
        ]
        if let detail, !detail.isEmpty {
            lines += ["", "### Details", "", fenced(clip(detail, detailChars))]
        }
        lines += ["", "### Recent server log", ""]
        if let logError {
            lines.append("_Couldn't read the server log: \(logError)_")
        } else if logLines.isEmpty {
            lines.append("_The server logged nothing at info level or above._")
        } else {
            lines.append(fenced(logLines.map { clip($0, logLineChars) }.joined(separator: "\n")))
        }
        lines += ["", "_Filed from Yarvis's Report this error._"]
        return (title, redactSecrets(lines.joined(separator: "\n")))
    }

    private static func clip(_ text: String, _ max: Int) -> String {
        text.count > max ? String(text.prefix(max)) + "…" : text
    }

    /// A code block whose fence no backtick run inside `text` can close early.
    private static func fenced(_ text: String) -> String {
        var longest = 0, run = 0
        for char in text {
            run = char == "`" ? run + 1 : 0
            longest = max(longest, run)
        }
        let fence = String(repeating: "`", count: max(3, longest + 1))
        return "\(fence)\n\(text)\n\(fence)"
    }
}
