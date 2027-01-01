import Testing
@testable import YarvisClient

private func thread(_ id: String, path: String? = "a.ts", line: Int? = 5, side: DiffSide = .right,
                    resolved: Bool = false, outdated: Bool = false, bodies: [String] = ["hi"]) -> PrThread {
    PrThread(id: id, path: path, line: line, side: side, isResolved: resolved, isOutdated: outdated,
             comments: bodies.enumerated().map { PrComment(id: "\(id)-\($0.offset)", author: "sam", body: $0.element, createdAt: "") })
}

private func insight(_ id: String, path: String = "a.ts", end: Int, sha: String = "h1") -> PrInsight {
    PrInsight(id: id, path: path, startLine: end, endLine: end, headSha: sha, question: "q", answer: "a",
              postedAt: nil, createdAt: "", placement: nil)
}

@Suite struct ReviewCommentLogicTests {
    @Test func describesLines() {
        #expect(describeLines(line: 4, side: .right) == "line 4")
        #expect(describeLines(line: 9, side: .right, startLine: 4) == "lines 4–9")
        #expect(describeLines(line: 3, side: .left) == "line 3 (old)")
        #expect(describeLines(line: 9, side: .left, startLine: 4) == "lines 4–9 (old)")
        #expect(describeLines(line: 9, side: .right, startLine: 3, startSide: .left) == "old line 3 to new line 9")
        #expect(describeLines(line: 4, side: .right, startLine: 4) == "line 4")
        #expect(!needsLineLabel(side: .right, startLine: nil))
        #expect(needsLineLabel(side: .left, startLine: nil))
        #expect(needsLineLabel(side: .right, startLine: 2))
    }

    @Test func findsAnOpenCommentBoxInOneFileOrAnywhere() {
        let threads = [thread("a"), thread("b", path: "b.ts"), thread("gone", path: "c.ts", outdated: true),
                       thread("general", path: nil, line: nil)]
        func open(in path: String?, composing: Set<String> = [], replying: Set<String> = []) -> Bool {
            hasOpenCommentBox(in: path, composing: composing, replying: replying, threads: threads)
        }
        #expect(!open(in: "a.ts") && !open(in: nil))
        #expect(open(in: "a.ts", composing: ["a.ts"]) && open(in: "a.ts", replying: ["a"]))
        #expect(!open(in: "a.ts", composing: ["b.ts"], replying: ["b", "general"]))
        // An outdated thread isn't drawn in the file's diff.
        #expect(!open(in: "c.ts", replying: ["gone"]))
        #expect(open(in: nil, composing: ["b.ts"]) && open(in: nil, replying: ["general"]))
        // A reply box left open on a thread that has since been deleted.
        #expect(!open(in: nil, replying: ["deleted"]))
    }

    @Test func extendsTheComposer() {
        let at5 = CommentTarget(side: .right, line: 5)
        #expect(extendTarget(at5, to: 9) == CommentTarget(side: .right, line: 9, startLine: 5))
        #expect(extendTarget(at5, to: 2) == CommentTarget(side: .right, line: 5, startLine: 2))
        #expect(extendTarget(at5, to: 5) == at5)
        let range = CommentTarget(side: .right, line: 9, startLine: 5)
        #expect(extendTarget(range, to: 7) == range)
        #expect(extendTarget(range, to: 12) == CommentTarget(side: .right, line: 12, startLine: 5))
    }

    @Test func aDragCoversItsLinesEitherWay() {
        #expect(CodeLineRange(side: .right, anchor: 4, head: 9).lines == 4...9)
        let up = CodeLineRange(side: .left, anchor: 9, head: 4)
        #expect(up.lines == 4...9)
        #expect(up.contains(side: .left, line: 4))
        #expect(!up.contains(side: .right, line: 4))
        #expect(!up.contains(side: .left, line: 10))
    }

    @Test func aPressInsideTheSelectionActsOnAllOfIt() {
        let selection = CodeLineRange(side: .right, anchor: 8, head: 3)
        #expect(CodeLineRange(side: .right, line: 5).acting(in: selection) == selection)
        let outside = CodeLineRange(side: .right, line: 9)
        #expect(outside.acting(in: selection) == outside)
        let otherSide = CodeLineRange(side: .left, line: 5)
        #expect(otherSide.acting(in: selection) == otherSide)
        // Dragging picks new lines, even from inside the selection.
        let drag = CodeLineRange(side: .right, anchor: 5, head: 6)
        #expect(drag.acting(in: selection) == drag)
        #expect(drag.acting(in: nil) == drag)
    }

    @Test func aRowTakesCommentsOnTheSideOfEachLineItShows() {
        let (context, removed, added) = (DiffPair(old: 4, new: 5, changed: false), DiffPair(old: 4, new: nil, changed: true),
                                         DiffPair(old: nil, new: 5, changed: true))
        #expect(gutterSides(context, layout: .unified) == [.right])
        #expect(gutterSides(removed, layout: .unified) == [.left])
        #expect(gutterSides(added, layout: .unified) == [.right])
        #expect(gutterSides(context, layout: .split) == [.left, .right])
        #expect(gutterSides(removed, layout: .split) == [.left])
        #expect(gutterSides(added, layout: .split) == [.right])
    }

    @Test func aDragSkipsRowsWithoutItsSide() {
        var drag = CodeLineRange(side: .right, line: 5)
        drag.drag(over: DiffPair(old: 6, new: nil, changed: true), layout: .unified)
        #expect(drag.lines == 5...5)
        drag.drag(over: DiffPair(old: 7, new: 6, changed: false), layout: .unified)
        #expect(drag.lines == 5...6)
        var old = CodeLineRange(side: .left, line: 6)
        old.drag(over: DiffPair(old: 7, new: 6, changed: false), layout: .unified)
        #expect(old.lines == 6...6)
        old.drag(over: DiffPair(old: 7, new: 6, changed: false), layout: .split)
        #expect(old.lines == 6...7)
    }

    @Test func aDragIsShadedInsteadOfTheSelectionAndComposer() {
        func shaded(_ line: Int, drag: CodeLineRange?) -> Bool {
            isLineShaded(side: .right, line: line, drag: drag, selection: CodeLineRange(side: .right, line: 2),
                         composing: CommentTarget(side: .right, line: 8, startLine: 7))
        }
        #expect([2, 7, 8].allSatisfy { shaded($0, drag: nil) })
        #expect(!shaded(5, drag: nil))
        let drag = CodeLineRange(side: .right, anchor: 5, head: 4)
        #expect([4, 5].allSatisfy { shaded($0, drag: drag) })
        #expect(![2, 7, 8].contains { shaded($0, drag: drag) })
        // A press inside the selection comments on all of it, so all of it stays shaded.
        #expect((3...8).allSatisfy {
            isLineShaded(side: .right, line: $0, drag: CodeLineRange(side: .right, line: 5),
                         selection: CodeLineRange(side: .right, anchor: 3, head: 8), composing: nil)
        })
    }

    @Test func theBasesAreSentOnlyWithContentReadAtThePrsHead() {
        let pr = SeenCommits(headSha: "b", baseSha: "c", mergeBaseSha: "d")
        #expect(pr.at(head: "b") == pr)
        #expect(pr.at(head: nil) == pr)
        #expect(pr.at(head: "a") == SeenCommits(headSha: "a"))
    }

    @Test func theComposerOpensOnTheDraggedLinesOrGrowsWithShift() {
        let open = CommentTarget(side: .right, line: 6)
        #expect(composerTarget(open, side: .right, lines: 9...12, extend: false)
            == CommentTarget(side: .right, line: 12, startLine: 9))
        #expect(composerTarget(nil, side: .left, lines: 3...3, extend: false) == CommentTarget(side: .left, line: 3))
        #expect(composerTarget(open, side: .right, lines: 9...9, extend: true)
            == CommentTarget(side: .right, line: 9, startLine: 6))
        #expect(composerTarget(open, side: .right, lines: 2...4, extend: true)
            == CommentTarget(side: .right, line: 6, startLine: 2))
        // The other side starts a new comment.
        #expect(composerTarget(open, side: .left, lines: 9...9, extend: true) == CommentTarget(side: .left, line: 9))
    }

    @Test func aCommentStaysAtTheCommitItWasOpenedAt() {
        let (old, newer) = (SeenCommits(headSha: "aaaaaaaa1"), SeenCommits(headSha: "bbbbbbbb2"))
        let atOld = CommentTarget(side: .right, line: 6, seen: old)
        #expect(composerTarget(atOld, side: .right, lines: 9...9, extend: true, seen: old)
            == CommentTarget(side: .right, line: 9, startLine: 6, seen: old))
        #expect(composerTarget(atOld, side: .right, lines: 9...9, extend: true, seen: newer)
            == CommentTarget(side: .right, line: 9, seen: newer))
        #expect(composerLabel(atOld, shownHead: old.headSha) == nil)
        #expect(composerLabel(atOld, shownHead: newer.headSha) == "Commenting on line 6 at aaaaaaa")
        // The code on screen can't be suggested over an older commit's lines.
        let github = PrRef.github(owner: "o", repo: "r", number: 1)
        #expect(suggestionText(ref: github, target: atOld, shownHead: old.headSha, lineText: { _ in "a" }) == "a")
        #expect(suggestionText(ref: github, target: atOld, shownHead: newer.headSha, lineText: { _ in "a" }) == nil)
    }

    @Test func aComposerContainsTheLinesItCovers() {
        let range = CommentTarget(side: .right, line: 9, startLine: 5)
        #expect(range.contains(side: .right, line: 5))
        #expect(range.contains(side: .right, line: 9))
        #expect(!range.contains(side: .right, line: 4))
        #expect(!range.contains(side: .left, line: 7))
        let single = CommentTarget(side: .left, line: 3)
        #expect(single.contains(side: .left, line: 3))
        #expect(!single.contains(side: .left, line: 2))
    }

    @Test func suggestsTheNewFileLinesOnGitHubOnly() {
        let github = PrRef.github(owner: "o", repo: "r", number: 1)
        let azure = PrRef.azure(org: "o", project: "p", repo: "r", prId: 1)
        let lines = [1: "a", 2: "c"]
        let range = CommentTarget(side: .right, line: 2, startLine: 1)
        #expect(suggestionText(ref: github, target: range, shownHead: nil, lineText: { lines[$0] }) == "a\nc")
        #expect(suggestionText(ref: azure, target: range, shownHead: nil, lineText: { lines[$0] }) == nil)
        #expect(suggestionText(ref: github, target: CommentTarget(side: .left, line: 2), shownHead: nil, lineText: { lines[$0] }) == nil)
        // A line the diff isn't showing can't be suggested over.
        #expect(suggestionText(ref: github, target: CommentTarget(side: .right, line: 3, startLine: 2), shownHead: nil, lineText: { lines[$0] }) == nil)
    }

    @Test func appendsASuggestionOnItsOwnLine() {
        #expect(appendingSuggestion("", lines: "x") == "```suggestion\nx\n```\n")
        #expect(appendingSuggestion("try this:", lines: "x") == "try this:\n```suggestion\nx\n```\n")
        // Code with its own fence gets a longer one around it.
        #expect(appendingSuggestion("", lines: "```ts") == "````suggestion\n```ts\n````\n")
    }

    @Test func providerLinksOnlyForProviderHosts() {
        #expect(threadProviderName("https://github.com/o/r/pull/1#x") == "GitHub")
        #expect(threadProviderName("https://api.github.com/x") == "GitHub")
        #expect(threadProviderName("https://dev.azure.com/o/p") == "Azure DevOps")
        #expect(threadProviderName("https://acme.visualstudio.com/p") == "Azure DevOps")
        #expect(threadProviderName("https://github.com.evil.example/x") == nil)
        #expect(threadProviderName("javascript:alert(1)") == nil)
        #expect(threadProviderName("not a url") == nil)
    }

    @Test func comparesBodiesLikeTheProvider() {
        #expect(comparableBody("  a\r\nb \n") == "a\nb")
    }

    @Test func replyPendingUntilALaterCommentMatches() {
        let reply = PostedReply(id: 0, threadId: "t", body: "+1", afterCount: 1)
        // An earlier "+1" doesn't count.
        #expect(replyIsPending(reply, threads: ["t": thread("t", bodies: ["+1"])]))
        #expect(!replyIsPending(reply, threads: ["t": thread("t", bodies: ["+1", "+1\r\n"])]))
        #expect(replyIsPending(reply, threads: [:]))
    }

    @Test func overridesStayUntilTheServerAgrees() {
        let threads = ["a": thread("a", resolved: true), "b": thread("b", resolved: false)]
        #expect(pendingOverrides(["a": true, "b": true, "c": false], threads: threads) == ["b": true, "c": false])
    }

    @Test func pendingCommentsClearWhenTheirLineCarriesThem() {
        let posted = [
            PostedLineComment(id: 0, target: CommentTarget(side: .right, line: 5), body: "nice"),
            PostedLineComment(id: 1, target: CommentTarget(side: .left, line: 5), body: "nice"),
        ]
        let pending = pendingLineComments(posted, threads: [thread("t", line: 5, bodies: ["nice\n"])])
        #expect(pending.map(\.id) == [1])
    }

    @Test func postedCommentsShowOnlyOnTheCommitTheyWerePostedOn() {
        let target = CommentTarget(side: .right, line: 5, seen: SeenCommits(headSha: "old"))
        let posted = [PostedLineComment(id: 0, target: target, body: "nice")]
        #expect(commentsOnScreen(posted, shownHead: "old") == posted)
        #expect(commentsOnScreen(posted, shownHead: "new").isEmpty)
    }

    @Test func splitsInlineFromOutdated() {
        let threads = [thread("a"), thread("b", outdated: true), thread("c", line: nil), thread("d", path: "b.ts")]
        let split = splitThreads(threads, path: "a.ts")
        #expect(split.inline.map(\.id) == ["a"])
        #expect(split.outdated.map(\.id) == ["b", "c"])
    }

    @Test func anchorsAreUniqueAndOrdered() {
        let anchors = commentAnchors(
            threads: [thread("a", line: 9), thread("b", line: 3, side: .right), thread("c", line: 9)],
            pending: [ZoneAnchor(side: .left, line: 3)], composer: ZoneAnchor(side: .right, line: 1))
        #expect(anchors == [ZoneAnchor(side: .right, line: 1), ZoneAnchor(side: .left, line: 3),
                            ZoneAnchor(side: .right, line: 3), ZoneAnchor(side: .right, line: 9)])
    }

    @Test func insightsHangUnderTheirEndLine() {
        let list = [insight("1", end: 8), insight("2", end: 3), insight("3", end: 8)]
        #expect(insightLines(list, asking: 5) == [3, 5, 8])
        #expect(insightLines([], asking: nil) == [])
        #expect(insightsAtLine(list, line: 8).map(\.id) == ["1", "3"])
        #expect(insightsByPath(list + [insight("4", path: "b.ts", end: 1)])["b.ts"]?.map(\.id) == ["4"])
        #expect(insightIsStale(insight("x", end: 1, sha: "old"), currentSha: "new"))
        #expect(!insightIsStale(insight("x", end: 1, sha: "old"), currentSha: ""))
    }

    @Test func linesTextIsInclusive() {
        let content = "one\ntwo\nthree\nfour"
        #expect(linesText(content, start: 2, end: 3) == "two\nthree")
        #expect(linesText(content, start: 4, end: 4) == "four")
        #expect(linesText(content, start: 3, end: 1) == "three")
        #expect(linesText(content, start: 9, end: 10) == "")
        // As shown: a CRLF file's lines go without their "\r".
        #expect(linesText("a\r\nb\r\nc", start: 1, end: 2) == "a\nb")
        #expect(linesText("a\nb\n", start: 2, end: 3) == "b")
    }

    @Test func outdatedLabel() {
        #expect(outdatedThreadsLabel([thread("a")]) == "1 outdated thread")
        #expect(outdatedThreadsLabel([thread("a"), thread("b")]) == "2 outdated threads")
    }
}
