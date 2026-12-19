import Testing
@testable import YarvisClient

private func numbered(_ count: Int, changing: [Int: String] = [:]) -> [String] {
    (1...count).map { changing[$0] ?? "line \($0)" }
}

/// Line 5 of a ten-line file changed, and line 9 removed.
private let patch = """
@@ -3,5 +3,5 @@
 line 3
 line 4
-line 5
+line five
 line 6
 line 7
@@ -8,3 +8,2 @@
 line 8
-line 9
 line 10
"""

private let head = (numbered(10, changing: [5: "line five"]).enumerated().filter { $0.offset != 8 }.map(\.element))
    .joined(separator: "\n") + "\n"

@Suite struct PatchDiffTests {
    @Test func theHeadRebuildsTheOldFileInFull() {
        let diff = patchDiff(patch, head: head, layout: .unified)
        #expect(diff.complete)
        #expect(diff.old == numbered(10))
        #expect(diff.new == splitFileLines(head))
        // Every line of both versions shows once, in order.
        #expect(diff.pairs.compactMap(\.old) == Array(1...10))
        #expect(diff.pairs.compactMap(\.new) == Array(1...9))
        #expect(diff.pairs.filter(\.changed) == [
            DiffPair(old: 5, new: nil, changed: true), DiffPair(old: nil, new: 5, changed: true),
            DiffPair(old: 9, new: nil, changed: true),
        ])
        // The lines before the first hunk and between hunks are unchanged.
        #expect(diff.pairs.first == DiffPair(old: 1, new: 1, changed: false))
        #expect(diff.pairs.last == DiffPair(old: 10, new: 9, changed: false))
    }

    @Test func aSplitDiffPutsARemovedLineBesideItsReplacement() {
        let diff = patchDiff(patch, head: head, layout: .split)
        #expect(diff.pairs.filter(\.changed) == [
            DiffPair(old: 5, new: 5, changed: true), DiffPair(old: 9, new: nil, changed: true),
        ])
    }

    @Test func withoutTheHeadOnlyThePatchsLinesAreKnown() {
        let diff = patchDiff(patch, head: nil, layout: .unified)
        #expect(!diff.complete)
        #expect(diff.pairs.compactMap(\.new) == [3, 4, 5, 6, 7, 8, 9])
        #expect(diff.old[4] == "line 5")
        #expect(diff.old[0] == "")
        #expect(diff.new[4] == "line five")
    }

    @Test func aHeadFromAnotherCommitFallsBackToThePatch() {
        let other = numbered(10, changing: [4: "moved on"]).joined(separator: "\n")
        #expect(!patchDiff(patch, head: other, layout: .unified).complete)
        #expect(!patchDiff(patch, head: "short\n", layout: .unified).complete)
    }

    @Test func anAddedFileIsAllNewLines() {
        let diff = patchDiff("@@ -0,0 +1,2 @@\n+a\n+b", head: "a\nb\n", layout: .unified)
        #expect(diff.complete)
        #expect(diff.old.isEmpty)
        #expect(diff.pairs == [DiffPair(old: nil, new: 1, changed: true), DiffPair(old: nil, new: 2, changed: true)])
    }

    @Test func aCRLFFileMatchesItsHead() {
        let diff = patchDiff("@@ -1,2 +1,2 @@\n a\r\n-b\r\n+c\r", head: "a\r\nc\r\n", layout: .unified)
        #expect(diff.complete)
        #expect(diff.old == ["a", "b"])
    }

    @Test func aMissingFinalNewlineNoteIsNotALine() {
        let diff = patchDiff("@@ -1 +1 @@\n-a\n\\ No newline at end of file\n+b", head: "b", layout: .unified)
        #expect(diff.complete)
        #expect(diff.pairs.count == 2)
    }
}
