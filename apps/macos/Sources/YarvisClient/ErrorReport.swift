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
    private static let messageChars = 4000
    private static let detailChars = 8000
    private static let logLineChars = 500
    private static let titleChars = 100

    private struct Rule {
        let regex: NSRegularExpression
        let replacement: String

        init(_ pattern: String, _ replacement: String, ignoringCase: Bool = false) {
            // The patterns are literals, checked by the tests.
            // swiftlint:disable:next force_try
            regex = try! NSRegularExpression(pattern: pattern, options: ignoringCase ? [.caseInsensitive] : [])
            self.replacement = replacement
        }
    }

    /// Applied in order; the same list as the web's `REDACTIONS`. Private keys
    /// and URL passwords go first, so the generic `name=value` rule can't
    /// half-match them. `REDACTIONS` says why each pattern starts where it does:
    /// one that can start anywhere in a long run takes minutes on a huge error,
    /// and one the engine gives up on leaves every later secret in.
    /// The engine runs a repeated set in constant space but not a repeated `\s`, hence `[\s]*`.
    private static let rules: [Rule] = [
        // With no END line, everything after BEGIN may be the key.
        Rule(#"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?(?:-----END [A-Z ]*PRIVATE KEY-----|\z)"#, "[redacted private key]"),
        // An END line still here has no BEGIN, so everything before it may be the key.
        Rule(#"\A[\s\S]*-----END [A-Z ]*PRIVATE KEY-----"#, "[redacted private key]"),
        Rule(#"(://)[^\s/:@]+:[^\s/@]+@"#, "$1[redacted]@"),
        Rule(#"\b(Bearer|Basic|token)\s[\s]*[A-Za-z0-9._~+/=-]{8}[A-Za-z0-9._~+/=-]*"#, "$1 [redacted]", ignoringCase: true),
        Rule(#"\b(?:gh[pousr]_[A-Za-z0-9]{20}[A-Za-z0-9]*|github_pat_[A-Za-z0-9_]{20}[A-Za-z0-9_]*|sk-[A-Za-z0-9_-]{16}[A-Za-z0-9_-]*|xox[abposr]-[A-Za-z0-9-]{10}[A-Za-z0-9-]*|AKIA[0-9A-Z]{16}|AIza[0-9A-Za-z_-]{35}|glpat-[A-Za-z0-9_-]{20}[A-Za-z0-9_-]*)"#, "[redacted]"),
        Rule(#"(?<![A-Za-z0-9_-])(?=[A-Za-z0-9_-]+\.[A-Za-z0-9_-]{8}[A-Za-z0-9_-]*\.[A-Za-z0-9_-]{8})([A-Za-z0-9_-]*?)\beyJ[A-Za-z0-9_-]{8}[A-Za-z0-9_-]*\.[A-Za-z0-9_-]{8}[A-Za-z0-9_-]*\.[A-Za-z0-9_-]{8}[A-Za-z0-9_-]*"#, "$1[redacted]"),
        Rule(#"\b((?:set-)?cookie[\s]*:[\s]*)[^\n]+"#, "$1[redacted]", ignoringCase: true),
        Rule(#"([?&](?:sig|signature|key|api[_-]?key|access[_-]?token|token|code|session|auth)=)[^&\s#"']+"#, "$1[redacted]", ignoringCase: true),
        Rule(#"(?<![A-Za-z0-9])((?:api[_-]?key|apikey|access[_-]?token|refresh[_-]?token|id[_-]?token|token|secret|secret[_-]?access[_-]?key|client[_-]?secret|password|passwd|pwd|otp|totp)["']?[\s]*[:=][\s]*["']?)[^\s"'&,;}]+"#, "$1[redacted]", ignoringCase: true),
        // `(?<!\w)` keeps the git remote exception off an address like `andré.git@host`,
        // whose run of address characters starts after the `é`.
        Rule(#"(?<![A-Za-z0-9._%+-])(?!(?<!\w)[.%+-]*git@)(?:[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2}[A-Za-z]*\b)+"#, "[email]"),
        Rule(#"(/Users/|/home/|[A-Z]:\\Users\\)[^/\\\s]+"#, "$1[user]"),
    ]

    /// Removes what a public issue mustn't carry: tokens, keys, passwords,
    /// email addresses and the user's name in home folder paths. It works by
    /// pattern and can miss a secret with no recognizable shape, which is why
    /// the report is shown for review first.
    public static func redactSecrets(_ text: String) -> String {
        rules.reduce(text) { out, rule in
            rule.regex.stringByReplacingMatches(in: out, range: NSRange(out.startIndex..., in: out),
                                                withTemplate: rule.replacement)
        }
    }

    /// The issue's title and Markdown body, redacted. `logError` says why the
    /// log is missing when it couldn't be read.
    public static func build(view: String, message: String, detail: String?, appVersion: String, os: String,
                             logLines: [String], logError: String? = nil) -> (title: String, body: String) {
        // Redacted whole, since only a later line may show that the first is in a key.
        let firstLine = redactSecrets(message).split(separator: "\n", omittingEmptySubsequences: false).first
            .map { $0.trimmingCharacters(in: .whitespaces) } ?? ""
        let title = safe("Error report: \(firstLine.isEmpty ? "Unknown error" : firstLine)", titleChars)

        let parts = safeParts([(message, messageChars), (detail ?? "", detailChars)]
            + withKeyStart(logLines).map { ($0, logLineChars) })

        var lines = [
            "## What happened", "",
            "_Describe what you were doing when the error appeared._", "",
            "## Error", "",
            "- **View:** \(view)",
            "- **App version:** \(appVersion)",
            "- **OS:** \(os)", "",
            "### Message", "",
            fenced(parts[0]),
        ]
        if let detail, !detail.isEmpty {
            lines += ["", "### Details", "", fenced(parts[1])]
        }
        lines += ["", "### Recent server log", ""]
        if let logError {
            lines.append("_Couldn't read the server log: \(logError)_")
        } else if logLines.isEmpty {
            lines.append("_The server logged nothing at info level or above._")
        } else {
            lines.append(fenced(parts.dropFirst(2).joined(separator: "\n")))
        }
        lines += ["", "_Filed from Yarvis's Report this error._"]
        return (title, redactSecrets(lines.joined(separator: "\n")))
    }

    /// Redacted, then clipped: clipping first could cut a token below the
    /// length its pattern needs and leave its start in a public issue.
    private static func safe(_ text: String, _ max: Int) -> String {
        clip(redactSecrets(text), max)
    }

    /// Consecutive pieces of the report, each redacted and clipped to its own
    /// cap. A private key can run over several log lines, and only the first says
    /// BEGIN, so a piece that starts inside a key is redacted as if it said so too.
    private static func safeParts(_ parts: [(text: String, max: Int)]) -> [String] {
        var insideKey = false
        return parts.map { text, max in
            let whole = insideKey ? keyStart + text : text
            insideKey = endsInsideKey(whole)
            return safe(whole, max)
        }
    }

    /// Whether a private key starts in `text` and hasn't ended by the end of it.
    private static func endsInsideKey(_ text: String) -> Bool {
        keyMarkers(text).last?.hasPrefix("-----BEGIN") ?? false
    }

    /// The log lines, with a BEGIN put back when they open inside a private key.
    /// The report holds only the newest lines, so a key's BEGIN can be older than them.
    private static func withKeyStart(_ logLines: [String]) -> [String] {
        guard let first = logLines.first,
              keyMarkers(logLines.joined(separator: "\n")).first?.hasPrefix("-----END") == true
        else { return logLines }
        return [keyStart + first] + logLines.dropFirst()
    }

    private static let keyStart = "-----BEGIN PRIVATE KEY-----"

    private static func keyMarkers(_ text: String) -> [Substring] {
        text.matches(of: /-----(?:BEGIN|END) [A-Z ]*PRIVATE KEY-----/).map(\.output)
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
