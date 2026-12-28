import Foundation
import Testing
@testable import YarvisClient

// Built at runtime so the repo holds no string a secret scanner would flag.
private let githubToken = "ghp_" + String(repeating: "a1", count: 18)
private let apiKey = "sk-ant-" + String(repeating: "x", count: 24)
private let jwt = "eyJ\(String(repeating: "h", count: 12)).\(String(repeating: "p", count: 12)).\(String(repeating: "s", count: 12))"

@Suite struct ErrorReportTests {
    @Test(arguments: [
        ("token is \(githubToken) here", githubToken),
        ("key \(apiKey)", apiKey),
        ("Authorization: Bearer abcdefgh12345678", "abcdefgh12345678"),
        ("session \(jwt)", jwt),
        ("password=\"hunter2hunter2\"", "hunter2hunter2"),
        ("{\"api_key\": \"abc123def456\"}", "abc123def456"),
        ("https://me:s3cretpw@example.com/x", "s3cretpw"),
        ("signed in as someone@example.com", "someone@example.com"),
        ("/Users/someone/dev/yarvis", "someone"),
        ("OPENAI_API_KEY=abcdef123456", "abcdef123456"),
        ("GITHUB_TOKEN: abcdef123456", "abcdef123456"),
        ("https://x.blob.core.windows.net/c?sv=1&sig=abcDEF123%2B", "abcDEF123"),
        ("Cookie: session=abc123def456", "abc123def456"),
        ("-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA\n-----END RSA PRIVATE KEY-----", "MIIEpAIBAAKCAQEA"),
        (String(repeating: "a", count: 500) + "://me:s3cretpw@host", "s3cretpw"),
        ("a://b:c@d://me:s3cretpw@host", "s3cretpw"),
        ("x-amz-api-key: abc123def456", "abc123def456"),
        ("my-app_token=abc123def456", "abc123def456"),
        ("...-someone@example.com", "someone@example.com"),
        ("first.last+tag@mail.example.com", "first.last"),
        ("a@b.com-someone@example.org", "someone@example.org"),
        ("x@someone@example.com", "someone@example.com"),
        ("andré.git@example.com", "example.com"),
        ("foo.git@example.com", "foo.git@"),
        ("andre\u{301}.git@example.com", "example.com"),
        ("MIIEpA\n-----END PRIVATE KEY-----\nIBAAKC\n-----END PRIVATE KEY-----", "IBAAKC"),
        ("-----BEGIN PRIVATE KEY-----\nMIIEpA\nIBAAKC", "IBAAKC"),
        ("password=-----BEGIN RSA PRIVATE KEY-----\nMIIEpA", "MIIEpA"),
    ])
    func removesSecrets(input: String, secret: String) {
        #expect(!ErrorReport.redactSecrets(input).contains(secret))
    }

    @Test(arguments: ["d", "a-", "a_", "a.", "a+", "a@", "Ab9_-", "-eyJ", "eyJaaaaaaaa-"])
    func removesSecretsAfterAHugeRunWithNoSpaces(part: String) {
        let run = String(repeating: part, count: 100_000 / part.count)
        let secrets = "\(githubToken) https://me:s3cretpw@example.com x-api_key=abc123def456 someone@example.com"
        var out = ""
        let took = ContinuousClock().measure { out = ErrorReport.redactSecrets("\(run) \(secrets)") }
        #expect(took < .seconds(5))
        for secret in [githubToken, "s3cretpw", "abc123def456", "someone@"] {
            #expect(!out.contains(secret))
        }
    }

    /// Long enough that the regex engine gives up on a pattern that backtracks.
    @Test(arguments: ["-eyJ", "a.aaaaaaaa.\(String(repeating: "d", count: 400_000))", "eyJaaaaaaaa."])
    func removesAJWTAfterAHugeRun(part: String) {
        let run = String(repeating: part, count: max(1, 400_000 / part.count))
        var out = ""
        let took = ContinuousClock().measure { out = ErrorReport.redactSecrets("\(run) \(jwt)") }
        #expect(took < .seconds(5))
        #expect(!out.contains(jwt))
    }

    /// Each token's own rule has to get past a very long run that matches it.
    @Test(arguments: ["ghp_", "github_pat_", "sk-", "xoxb-", "glpat-", "Bearer ", "token="])
    func removesATokenAfterAHugeOneOfItsKind(start: String) {
        let secret = String(repeating: "a1", count: 18)
        let huge = start + String(repeating: "a", count: 1_000_000)
        #expect(!ErrorReport.redactSecrets("\(huge) \(start)\(secret)").contains(secret))
    }

    @Test(arguments: ["Bearer", "token", "Cookie"].map { $0 + String(repeating: " ", count: 1_000_000) }
        + [String(repeating: "a_", count: 3_000_000)])
    func removesASecretAfterAHugeRunItsRuleStartsOn(run: String) {
        #expect(!ErrorReport.redactSecrets("\(run) Bearer abcdefgh12345678").contains("abcdefgh12345678"))
        #expect(!ErrorReport.redactSecrets("\(run) token=abc123def456").contains("abc123def456"))
        #expect(!ErrorReport.redactSecrets("\(run)\nCookie: id=abc123def456").contains("abc123def456"))
    }

    @Test func removesAnEmailAfterAHugeOne() {
        let huge = "a@b." + String(repeating: "c", count: 1_000_000)
        #expect(ErrorReport.redactSecrets("\(huge) me@example.com") == "[email] [email]")
    }

    @Test(arguments: [
        ("a GitHub app token", "ghs_"), ("a GitHub fine-grained token", "github_pat_"), ("a Slack token", "xoxb-"),
        ("an AWS key", "AKIA"), ("a Google key", "AIza"), ("a GitLab token", "glpat-"),
    ])
    func removesEveryKindOfToken(kind: String, start: String) {
        let length = start == "AKIA" ? 16 : 35
        let secret = start + String(String(repeating: "A1", count: 18).prefix(length))
        #expect(ErrorReport.redactSecrets("key \(secret) next") == "key [redacted] next", "\(kind)")
    }

    @Test(arguments: [
        ("://me:s3cretpw@host", "s3cretpw"),
        ("-api_key=abc123def456", "abc123def456"),
        (".someone@example.com", "someone@"),
    ])
    func removesASecretJoinedToTheEndOfAHugeRun(tail: String, secret: String) {
        let text = String(repeating: "a-b.", count: 25_000) + tail
        #expect(!ErrorReport.redactSecrets(text).contains(secret))
    }

    @Test func keepsTheTextAroundWhatItRemoves() {
        #expect(ErrorReport.redactSecrets("/Users/someone/dev/yarvis/src") == "/Users/[user]/dev/yarvis/src")
        #expect(ErrorReport.redactSecrets("password=hunter2hunter2 next") == "password=[redacted] next")
        #expect(ErrorReport.redactSecrets("id-\(jwt) next") == "id-[redacted] next")
    }

    @Test func keepsTheTextAfterAPrivateKeyThatEnds() {
        let key = "-----BEGIN PRIVATE KEY-----\nMIIEpA\n-----END PRIVATE KEY-----"
        #expect(ErrorReport.redactSecrets("a \(key) b \(key) c")
            == "a [redacted private key] b [redacted private key] c")
    }

    @Test func removesAHugePrivateKeyWithNoEndAndManyStarts() {
        let start = "-----BEGIN PRIVATE KEY-----"
        let huge = "a " + start + String(repeating: "MIIE\n", count: 200_000)
        let many = String(repeating: start, count: 4_000)
        let took = ContinuousClock().measure {
            #expect(ErrorReport.redactSecrets(huge) == "a [redacted private key]")
            #expect(ErrorReport.redactSecrets(many) == "[redacted private key]")
        }
        #expect(took < .seconds(5))
    }

    @Test func removesAPrivateKeySplitOverLogLines() {
        let report = ErrorReport.build(view: "Chat", message: "x", detail: nil, appVersion: "0.1.0", os: "macOS",
                                       logLines: ["before -----BEGIN RSA PRIVATE KEY-----", "MIIEpA", "IBAAKC",
                                                  "-----END RSA PRIVATE KEY----- after", "next line"])
        #expect(!report.body.contains("MIIEpA"))
        #expect(!report.body.contains("IBAAKC"))
        #expect(report.body.contains("before [redacted private key]"))
        #expect(report.body.contains("[redacted private key] after\nnext line"))
    }

    @Test func removesAPrivateKeyWhoseStartIsOlderThanTheLogLines() {
        let report = ErrorReport.build(view: "Chat", message: "kept message", detail: "kept detail",
                                       appVersion: "0.1.0", os: "macOS",
                                       logLines: ["MIIEpA", "-----END PRIVATE KEY----- after", "next line"])
        #expect(!report.body.contains("MIIEpA"))
        for part in ["[redacted private key] after\nnext line", "kept message", "kept detail"] {
            #expect(report.body.contains(part))
        }
    }

    @Test func removesAPrivateKeyWhoseStartIsMissingFromTheMessageOrDetail() {
        let report = ErrorReport.build(view: "Chat", message: "MIIEpA\n-----END PRIVATE KEY----- kept message",
                                       detail: "IBAAKC\n-----END PRIVATE KEY----- kept detail",
                                       appVersion: "0.1.0", os: "macOS", logLines: [])
        #expect(report.title == "Error report: [redacted private key] kept message")
        for part in ["MIIEpA", "IBAAKC"] { #expect(!report.body.contains(part)) }
        #expect(report.body.contains("[redacted private key] kept detail"))
    }

    @Test func removesAPrivateKeyCutOffInTheMessageOrRunningIntoTheLog() {
        let report = ErrorReport.build(view: "Chat", message: "bad key -----BEGIN PRIVATE KEY-----MIIEpA",
                                       detail: "IBAAKC", appVersion: "0.1.0", os: "macOS", logLines: ["AQEAxy"])
        #expect(report.title == "Error report: bad key [redacted private key]")
        for part in ["MIIEpA", "IBAAKC", "AQEAxy"] { #expect(!report.body.contains(part)) }
        #expect(report.body.contains("Filed from Yarvis's Report this error."))
    }

    @Test func leavesOrdinaryTextAlone() {
        #expect(ErrorReport.redactSecrets("-git@github.com:me/x") == "-git@github.com:me/x")
        let line = "2026-12-18T10:00:00Z INFO [chat] turn finished max_tokens=4096 in 812ms"
        #expect(ErrorReport.redactSecrets(line) == line)
        #expect(ErrorReport.redactSecrets("git@github.com:bennettaur/yarvis.git") == "git@github.com:bennettaur/yarvis.git")
    }

    @Test func namesTheViewVersionOsErrorAndLog() {
        let report = ErrorReport.build(view: "Chat", message: "Provider returned 500", detail: "at runTurn",
                                       appVersion: "0.1.0", os: "macOS 15.1",
                                       logLines: ["2026-12-18T10:00:00Z ERROR [chat] provider failed"])
        #expect(report.title == "Error report: Provider returned 500")
        for part in ["**View:** Chat", "**App version:** 0.1.0", "**OS:** macOS 15.1", "at runTurn",
                     "ERROR [chat] provider failed"] {
            #expect(report.body.contains(part))
        }
    }

    @Test func redactsTheTitleAndEverySection() {
        let report = ErrorReport.build(view: "Chat", message: "bad token \(githubToken)", detail: "Bearer \(apiKey)",
                                       appVersion: "0.1.0", os: "macOS", logLines: ["request with \(jwt)"])
        for secret in [githubToken, apiKey, jwt] {
            #expect(!report.title.contains(secret))
            #expect(!report.body.contains(secret))
        }
    }

    @Test func fencesBackticksSoTheyCantCloseTheBlock() {
        let report = ErrorReport.build(view: "Chat", message: "has ``` inside", detail: nil,
                                       appVersion: "0.1.0", os: "macOS", logLines: [])
        #expect(report.body.contains("````\nhas ``` inside\n````"))
    }

    @Test func leavesNoStartOfATokenTheTitleCutThrough() {
        let report = ErrorReport.build(view: "Chat", message: String(repeating: "x", count: 80) + " " + githubToken,
                                       detail: nil, appVersion: "0.1.0", os: "macOS", logLines: [])
        #expect(!report.title.contains("ghp_"))
    }

    @Test func saysWhyTheLogIsMissing() {
        let report = ErrorReport.build(view: "Chat", message: "x", detail: nil, appVersion: "0.1.0", os: "macOS",
                                       logLines: [], logError: "server unreachable")
        #expect(report.body.contains("Couldn't read the server log: server unreachable"))
    }

    @Test func staysUnderGithubsBodyLimit() {
        let report = ErrorReport.build(view: "Chat", message: "x", detail: String(repeating: "d", count: 100_000),
                                       appVersion: "0.1.0", os: "macOS",
                                       logLines: Array(repeating: String(repeating: "l", count: 5_000), count: 40))
        #expect(report.body.count < 65_536)
    }
}
