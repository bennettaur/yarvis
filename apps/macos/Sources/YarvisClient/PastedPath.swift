import Foundation

/// One worktree a pasted path may point into.
public struct RepoWorktree: Sendable, Equatable {
    public var workspaceRepoId: String
    public var path: String
    public var primary: Bool

    public init(workspaceRepoId: String, path: String, primary: Bool) {
        self.workspaceRepoId = workspaceRepoId
        self.path = path
        self.primary = primary
    }
}

public struct PastedFile: Sendable, Equatable {
    public var worktree: RepoWorktree
    /// Relative to the worktree, as the file routes take it.
    public var path: String

    public init(worktree: RepoWorktree, path: String) {
        self.worktree = worktree
        self.path = path
    }
}

/// Finds the worktree file a pasted path names: a full path, one relative to
/// the worktree on screen, or one relative to the workspace folder, which is
/// where its agent session runs. Nil when it names nothing in a worktree. The
/// web's `locatePastedPath`.
///
/// This only picks which worktree to ask. Whether the file may be read is the
/// server's decision, symlinks included.
///
/// `files` is the listing of the worktree on screen. A repo can hold a folder
/// with its own name (`web/web/…`), and a listed file settles which one is meant.
public func locatePastedPath(_ pasted: String, worktrees: [RepoWorktree], viewed: RepoWorktree,
                             files: [String]) -> PastedFile? {
    var path = pasted.trimmingCharacters(in: .whitespacesAndNewlines)
    // Quotes and backticks a path often brings along when it's copied from chat or a shell.
    if path.count >= 2, let first = path.first, "\"'`".contains(first), path.last == first {
        path = path.dropFirst().dropLast().trimmingCharacters(in: .whitespacesAndNewlines)
    }
    if path.hasPrefix("./") { path.removeFirst(2) }
    guard !path.isEmpty, !path.hasPrefix("~"),
          !path.split(separator: "/").contains("..") else { return nil }

    // The longest match wins, since a worktree can sit inside another one.
    func inside(_ nameOf: (RepoWorktree) -> String) -> PastedFile? {
        let match = worktrees
            .filter { path.hasPrefix(nameOf($0) + "/") }
            .max { nameOf($0).count < nameOf($1).count }
        guard let match else { return nil }
        let relative = String(path.dropFirst(nameOf(match).count + 1))
        return relative.isEmpty ? nil : PastedFile(worktree: match, path: relative)
    }

    if path.hasPrefix("/") { return inside(\.path) }
    if files.contains(path) { return PastedFile(worktree: viewed, path: path) }
    return inside { ($0.path as NSString).lastPathComponent } ?? PastedFile(worktree: viewed, path: path)
}
