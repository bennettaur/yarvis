import Testing
@testable import YarvisClient

@Suite struct PastedPathTests {
    private let web = RepoWorktree(workspaceRepoId: "r1", path: "/ws/web", primary: true)
    private let stacked = RepoWorktree(workspaceRepoId: "r1", path: "/ws/web-api", primary: false)
    private let nested = RepoWorktree(workspaceRepoId: "r1", path: "/ws/web/.claude/worktrees/x", primary: false)
    private let server = RepoWorktree(workspaceRepoId: "r2", path: "/ws/server", primary: true)

    private func locate(_ pasted: String, files: [String] = [], viewed: RepoWorktree? = nil) -> PastedFile? {
        locatePastedPath(pasted, worktrees: [web, stacked, nested, server], viewed: viewed ?? web, files: files)
    }

    @Test func aFullPathNamesItsWorktree() {
        #expect(locate("/ws/server/docs/plan.md") == PastedFile(worktree: server, path: "docs/plan.md"))
        #expect(locate("/ws/web-api/plan.md") == PastedFile(worktree: stacked, path: "plan.md"))
        #expect(locate("/ws/web/.claude/worktrees/x/plan.md") == PastedFile(worktree: nested, path: "plan.md"))
    }

    @Test func aRelativePathStartsAtTheWorktreeOnScreenOrTheWorkspaceFolder() {
        #expect(locate("./docs/plan.md") == PastedFile(worktree: web, path: "docs/plan.md"))
        #expect(locate("docs/plan.md", viewed: stacked) == PastedFile(worktree: stacked, path: "docs/plan.md"))
        #expect(locate("server/docs/plan.md") == PastedFile(worktree: server, path: "docs/plan.md"))
        #expect(locate("web/plan.md") == PastedFile(worktree: web, path: "plan.md"))
        #expect(locate("web/plan.md", files: ["web/plan.md"]) == PastedFile(worktree: web, path: "web/plan.md"))
    }

    @Test func aRelativePathReachesANestedWorktreeOnlyByItsWholePath() {
        #expect(locate("x/plan.md") == PastedFile(worktree: web, path: "x/plan.md"))
        #expect(locate("web/.claude/worktrees/x/plan.md") == PastedFile(worktree: nested, path: "plan.md"))
    }

    @Test func quotesAndSpacesAroundAPathAreDropped() {
        #expect(locate(" `docs/my plan.md` \n") == PastedFile(worktree: web, path: "docs/my plan.md"))
    }

    @Test(arguments: ["", "/ws/plan.md", "/ws/web", "/ws/web/", "/etc/hosts", "~/notes.md", "../plan.md",
                      "/ws/web/../plan.md"])
    func nothingOutsideTheWorktreesIsFound(pasted: String) {
        #expect(locate(pasted) == nil)
    }
}
