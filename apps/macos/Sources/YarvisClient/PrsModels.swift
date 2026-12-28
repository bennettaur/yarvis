import Foundation

// The PRs page's lists, from the web's `src/lib/pr/types.ts` and the
// server's `/api/github` and `/api/azure` routes.

/// The provider a PR list is read from.
public enum PrProvider: String, Codable, Sendable, CaseIterable, Identifiable {
    case github, azure

    public var id: String { rawValue }

    public var label: String {
        switch self {
        case .github: return "GitHub"
        case .azure: return "Azure DevOps"
        }
    }
}

extension PrRef {
    public var prProvider: PrProvider {
        switch self {
        case .github: return .github
        case .azure: return .azure
        }
    }
}

/// Which list the PRs page shows. Reviewing is GitHub-only.
public enum PrsTab: String, Codable, Sendable, CaseIterable, Identifiable {
    case mine, review, reviewing, filters

    public var id: String { rawValue }

    public var label: String {
        switch self {
        case .mine: return "My PRs"
        case .review: return "Needs review"
        case .reviewing: return "Reviewing"
        case .filters: return "Filters"
        }
    }
}

/// A PR the user has started reviewing: opened here, commented on, or reviewed.
public struct PrInvolvement: Codable, Sendable, Equatable {
    public var summary: PrSummary
    public var merged: Bool
    /// The user's submitted review verdicts, oldest first.
    public var myReviewStates: [ReviewerState]

    public init(summary: PrSummary, merged: Bool, myReviewStates: [ReviewerState]) {
        self.summary = summary
        self.merged = merged
        self.myReviewStates = myReviewStates
    }
}

/// The Reviewing list, split into work still owed and work that has landed.
public struct ReviewingList: Codable, Sendable, Equatable {
    public var inProgress: [PrInvolvement]
    public var complete: [PrInvolvement]
}

/// `GET /api/github/config`.
public struct GithubPrConfig: Codable, Sendable, Equatable {
    /// The GitHub search behind Needs review.
    public var reviewQuery: String
    public var reviewingLookbackDays: Int
}

public struct GithubFilter: Codable, Sendable, Equatable, Identifiable {
    public var id: String
    public var name: String
    public var query: String
    public var createdAt: String
}

/// "mine" or "review".
public enum AzureScope: String, Codable, Sendable, CaseIterable {
    case mine, review

    /// As the Filters tab's picker names it.
    public var label: String {
        switch self {
        case .mine: return "Created by me"
        case .review: return "Needs my review"
        }
    }
}

public struct AzureFilter: Codable, Sendable, Equatable, Identifiable {
    public var id: String
    public var name: String
    public var scope: AzureScope
    public var project: String?
    public var createdAt: String
}

public struct StarredPr: Sendable, Equatable {
    public var ref: PrRef
    public var title: String?
    public var url: String?
}

/// One changed file as the provider lists it. GitHub sends the patch with
/// the list; Azure sends none until the file is asked for.
public struct PrFile: Codable, Sendable, Equatable, Hashable {
    public var filename: String
    /// "added", "removed", "modified", "renamed", or a provider's own word.
    public var status: String
    public var additions: Int
    public var deletions: Int
    public var patch: String?

    public init(filename: String, status: String, additions: Int, deletions: Int, patch: String? = nil) {
        self.filename = filename
        self.status = status
        self.additions = additions
        self.deletions = deletions
        self.patch = patch
    }
}

/// A PR's changed files and the commit they were read at. `headSha` is nil
/// when a push landed mid-read, or the provider didn't name one;
/// `incomplete` when GitHub stopped listing before the last file.
public struct PrFileSet: Codable, Sendable, Equatable {
    public var headSha: String?
    public var files: [PrFile]
    public var incomplete: Bool
    /// True when `headSha` is nil because the server is too old to send it,
    /// which no reload helps.
    public var outdatedServer: Bool?
}

/// `GET /api/pr/review-mark`: the last review wherever it was made, and how
/// far the PR has moved since.
public struct ProviderReviewMark: Codable, Sendable, Equatable {
    public struct Since: Codable, Sendable, Equatable {
        public var exists: Bool
        /// Nil when the provider couldn't count them.
        public var commits: Int?
        public var rewritten: Bool

        public init(exists: Bool, commits: Int?, rewritten: Bool) {
            self.exists = exists
            self.commits = commits
            self.rewritten = rewritten
        }
    }

    public var mark: ReviewMark?
    public var headSha: String?
    public var since: Since?

    public init(mark: ReviewMark?, headSha: String?, since: Since?) {
        self.mark = mark
        self.headSha = headSha
        self.since = since
    }
}

/// Whether GitHub's credentials work.
public enum GithubProbe: Sendable, Equatable {
    case working
    /// No token is saved.
    case noToken
    /// GitHub refused the token, with its explanation.
    case refused(String)
}

/// Whether Azure DevOps's credentials work, or the server's reason they
/// don't ("missing_token", "missing_org_url", "invalid_org_url",
/// "unauthorized", "unknown").
public enum AzureProbe: Sendable, Equatable {
    case working
    case unavailable(reason: String)
}
