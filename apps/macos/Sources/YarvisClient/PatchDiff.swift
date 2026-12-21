import Foundation

/// A PR file's two versions and the rows of its diff, built from the
/// provider's patch so the rows match what the provider shows.
public struct PatchDiff: Sendable, Equatable {
    /// Each version's lines, 1-based by index + 1. A line the patch doesn't
    /// show is "" unless the version was rebuilt in full.
    public var old: [String]
    public var new: [String]
    public var pairs: [DiffPair]
    /// True when both versions are whole files, so unchanged code between
    /// the patch's hunks can be shown. False when only the patch's lines are known.
    public var complete: Bool
}

/// The diff a patch describes. With `head` (the file's text at the PR's
/// head) the old file is rebuilt from it, so every unchanged line is there
/// to unfold. A head that doesn't match the patch, or none, gives only the
/// patch's own lines.
public func patchDiff(_ patch: String, head: String?, layout: DiffLayout) -> PatchDiff {
    let lines = parseUnifiedDiff(patch).filter { $0.kind != .hunk && $0.kind != .meta }
    if let head, let full = rebuiltDiff(lines, head: splitFileLines(head), layout: layout) { return full }
    return sparseDiff(lines, layout: layout)
}

/// Gathers a run of removed and added lines and lays it out in `layout`.
private struct ChangeRun {
    let layout: DiffLayout
    var dels: [Int] = []
    var ins: [Int] = []

    mutating func flush(into pairs: inout [DiffPair]) {
        switch layout {
        case .unified:
            pairs += dels.map { DiffPair(old: $0, new: nil, changed: true) }
            pairs += ins.map { DiffPair(old: nil, new: $0, changed: true) }
        case .split:
            for i in 0..<max(dels.count, ins.count) {
                pairs.append(DiffPair(old: i < dels.count ? dels[i] : nil,
                                      new: i < ins.count ? ins[i] : nil, changed: true))
            }
        }
        dels = []
        ins = []
    }
}

/// A patch's text without the "\r" a CRLF file leaves, as `splitFileLines` reads lines.
private func patchText(_ line: DiffLine) -> String {
    line.text.utf16.last == 13 ? String(line.text.utf16.dropLast()) ?? line.text : line.text
}

/// Walks the patch over the head's lines, copying the unchanged stretches
/// between hunks into the old file. Nil when the two disagree, as when the
/// head was read at another commit than the patch.
private func rebuiltDiff(_ lines: [DiffLine], head: [String], layout: DiffLayout) -> PatchDiff? {
    var old: [String] = []
    var pairs: [DiffPair] = []
    var run = ChangeRun(layout: layout)
    var nextNew = 1

    // Walking in step: the next old line is `old.count + 1` and the next new
    // line `nextNew`. A patch line must land exactly there once the gap
    // before it is copied, or the head isn't the file the patch was made from.

    /// Copies the head's next line as unchanged; false past the head's end.
    func copyUnchanged() -> Bool {
        guard nextNew <= head.count else { return false }
        run.flush(into: &pairs)
        old.append(head[nextNew - 1])
        pairs.append(DiffPair(old: old.count, new: nextNew, changed: false))
        nextNew += 1
        return true
    }

    /// Whether unchanged code the patch leaves out still comes before `line`.
    func gapBefore(_ line: DiffLine) -> Bool {
        if let o = line.oldLine, old.count + 1 < o { return true }
        if let n = line.newLine, nextNew < n { return true }
        return false
    }

    for line in lines {
        while gapBefore(line) {
            guard copyUnchanged() else { return nil }
        }
        let text = patchText(line)
        switch line.kind {
        case .context:
            guard let n = line.newLine, n == nextNew, n <= head.count, head[n - 1] == text,
                  line.oldLine == old.count + 1 else { return nil }
            run.flush(into: &pairs)
            old.append(text)
            pairs.append(DiffPair(old: old.count, new: n, changed: false))
            nextNew = n + 1
        case .removed:
            guard line.oldLine == old.count + 1 else { return nil }
            old.append(text)
            run.dels.append(old.count)
        case .added:
            guard let n = line.newLine, n == nextNew, n <= head.count, head[n - 1] == text else { return nil }
            run.ins.append(n)
            nextNew = n + 1
        case .hunk, .meta: // Filtered out by patchDiff.
            continue
        }
    }
    while copyUnchanged() {}
    run.flush(into: &pairs)
    return PatchDiff(old: old, new: head, pairs: pairs, complete: true)
}

/// Only the patch's lines, at their real line numbers.
private func sparseDiff(_ lines: [DiffLine], layout: DiffLayout) -> PatchDiff {
    var old: [String] = []
    var new: [String] = []
    func put(_ text: String, at n: Int, in out: inout [String]) {
        guard n >= 1 else { return }
        if out.count < n { out += Array(repeating: "", count: n - out.count) }
        out[n - 1] = text
    }
    var pairs: [DiffPair] = []
    var run = ChangeRun(layout: layout)
    for line in lines {
        let text = patchText(line)
        switch line.kind {
        case .context:
            guard let o = line.oldLine, let n = line.newLine else { continue }
            run.flush(into: &pairs)
            put(text, at: o, in: &old)
            put(text, at: n, in: &new)
            pairs.append(DiffPair(old: o, new: n, changed: false))
        case .removed:
            guard let o = line.oldLine else { continue }
            put(text, at: o, in: &old)
            run.dels.append(o)
        case .added:
            guard let n = line.newLine else { continue }
            put(text, at: n, in: &new)
            run.ins.append(n)
        case .hunk, .meta: // Filtered out by patchDiff.
            continue
        }
    }
    run.flush(into: &pairs)
    return PatchDiff(old: old, new: new, pairs: pairs, complete: false)
}
