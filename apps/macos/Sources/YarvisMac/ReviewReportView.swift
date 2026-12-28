import SwiftUI
import YarvisClient

/// Posting one finding: to the PR as a line comment, or into the linked
/// Yarvis workspace's own review comments.
enum ReviewPostState: Equatable {
    case posting
    case postedToPr(onFile: Bool)
    case added
    case failed(String)
}

/// What the report view needs beyond the report: where links go, which run
/// wrote what, and how findings get posted and judged.
@MainActor
struct ReviewReportContext {
    let context: ReviewTabContext
    let model: ReviewVerificationModel
    let items: [ChecklistItem]
    let upstack: VerificationUpstack?
    /// The files the PR has. Kept, since building it walks the repo's whole tree and every link asks.
    let known: Set<String>

    init(context: ReviewTabContext, model: ReviewVerificationModel, items: [ChecklistItem], upstack: VerificationUpstack?) {
        self.context = context
        self.model = model
        self.items = items
        self.upstack = upstack
        let links = ReviewLinks(context: context)
        known = links.changed.union(links.tree)
    }

    var links: ReviewLinks { ReviewLinks(context: context) }

    /// "head", or "description" when the check isn't current only because the PR's description changed.
    func older(_ section: String?) -> String {
        let result = items.first { $0.section == section }?.result
        return "older \(result?.storyOutdated == true ? "description" : "head")"
    }

    /// The report may name any file; only one the PR has becomes a link.
    func canOpen(_ path: String) -> Bool {
        known.contains(path)
    }

    func open(_ path: String, _ line: Int?) {
        links.open(path, line: line)
    }

    func isViewed(_ path: String?) -> Bool {
        path.map { context.pr.viewed?.contains($0) ?? false } ?? false
    }

    /// The run whose answer for `section` the report shows.
    func runId(for section: String) -> String? {
        items.first { $0.section == section }?.result?.id
    }
}

/// The places on the page a link in the verdict line scrolls to.
enum ReviewPagePlace: Hashable { case needsAnswer, notCovered, checks }

/// The review on one page, each fact once: the verdict and what the PR is for,
/// the problems to settle, the few places to read, and what nothing covered.
/// The rest folds into counted rows. What goes where is decided in `reviewPage`.
///
/// The report is model-written from an outsider's code, so its text is shown
/// as plain text and its paths link only to files the PR has.
struct ReviewReportView<Tools: View, Checks: View>: View {
    let page: ReviewPage
    let report: VerificationReport?
    /// Nil until the claims have a result for this commit.
    let claimTests: ClaimTests?
    /// A session on the suggestions would run on an agent whose tools Yarvis can't limit.
    let preventionUnlimitedTools: Bool
    let ctx: ReviewReportContext
    let scroll: (ReviewPagePlace) -> Void
    /// Buttons at the end of the verdict line.
    @ViewBuilder let tools: Tools
    /// The checklist and its run controls, folded with the scores.
    @ViewBuilder let checks: Checks

    @State private var checksOpen: Bool?

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            header
            if !page.needsAnswer.isEmpty || page.anyResult { needsAnswer }
            if !page.reads.isEmpty || !page.moreReads.isEmpty { reads }
            if !page.notCovered.isEmpty { notCovered }
            if !claimTestsInFold { claimTestsPanel }
            VStack(alignment: .leading, spacing: 8) {
                Divider()
                problemFold("Low findings", page.low)
                problemFold("Follow-ups", page.followUps)
                problemFold("Disproved by the second opinion", page.disproved)
                problemFold("You rejected this before", page.rejected)
                claimsFold
                unclaimedFold
                tripwiresFold
                themesFold
                checksFold
                Divider()
            }
            ReviewPreventionStart(ids: preventionToSend(page, ticked: ctx.model.tickedPrevention),
                                  shown: shownPrevention(page).map(\.id), unlimitedTools: preventionUnlimitedTools, ctx: ctx)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    // MARK: Verdict

    private var header: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(alignment: .top, spacing: 10) {
                WrapLayout(spacing: 5) {
                    Text(page.verdict.label)
                        .font(.callout.weight(.semibold))
                        .padding(.horizontal, 8)
                        .padding(.vertical, 2)
                        .foregroundStyle(verdictColor)
                        .background(verdictColor.opacity(0.15), in: RoundedRectangle(cornerRadius: 5))
                        .accessibilityAddTraits(.isHeader)
                    if !page.reasons.isEmpty { why }
                    if !page.reasons.contains(where: { $0.kind == .ci }) {
                        Text(verbatim: page.ci.text).foregroundStyle((ReportTone(rawValue: page.ci.tone) ?? .muted).color)
                    }
                    if !page.ranAt.isEmpty { Text(verbatim: page.ranAt).foregroundStyle(.secondary) }
                }
                .font(.caption)
                Spacer(minLength: 0)
                tools
            }
            if let target = verdictFeedbackTarget(page, feedback: ctx.model.feedback, runId: ctx.runId(for:)) {
                // Keyed so a rejection being typed about one verdict isn't saved against the next.
                ReviewItemActions(ctx: ctx, target: target, feedbackOnly: true).id(page.verdict)
            }
            if let intent = page.intent, !intent.isEmpty { Text(verbatim: intent).textSelection(.enabled) }
        }
    }

    /// Why the verdict isn't ready, as counts that open the section naming each one.
    @ViewBuilder private var why: some View {
        Text("Why:").foregroundStyle(.secondary)
        ForEach(Array(page.reasons.enumerated()), id: \.offset) { i, reason in
            HStack(spacing: 5) {
                if i > 0 { Text("·").foregroundStyle(.tertiary).accessibilityHidden(true) }
                if let place = reason.listedIn {
                    Button {
                        scroll(place == .needsAnswer ? .needsAnswer : .notCovered)
                    } label: {
                        Text(verbatim: reason.text)
                    }
                    .buttonStyle(.link)
                } else {
                    Text(verbatim: reason.text)
                }
            }
        }
    }

    private var verdictColor: Color {
        switch page.verdict {
        case .changesNeeded: return .red
        case .ready: return .green
        case .readFirst: return .blue
        case .unknown: return .orange
        }
    }

    // MARK: Problems and reads

    private var needsAnswer: some View {
        VStack(alignment: .leading, spacing: 10) {
            ReviewSectionTitle("Needs an answer (\(page.needsAnswer.count))")
            if page.needsAnswer.isEmpty {
                Text(page.verdict != .ready
                    ? "Nothing found so far. That isn't a clean result until CI passes and every check has finished on this commit."
                    : page.notCovered.isEmpty ? "Nothing." : "Nothing found, but see what isn't covered below.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            ForEach(Array(page.needsAnswer.enumerated()), id: \.element.id) { i, item in
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Text("\(i + 1).").font(.callout).foregroundStyle(.secondary).monospacedDigit()
                        .frame(minWidth: 20, alignment: .trailing)
                    ReviewProblem(item: item, report: report, ctx: ctx)
                }
            }
        }
        .id(ReviewPagePlace.needsAnswer)
    }

    private var reads: some View {
        let flagged = page.moreReads.filter { $0.entry.flags?.isEmpty == false }.count
        let isCurrent = page.currentSections.contains("summary")
        return VStack(alignment: .leading, spacing: 10) {
            ReviewSectionTitle("Read these (\(page.reads.count))\(isCurrent ? "" : " · \(ctx.older("summary"))")")
            ForEach(keyed(page.reads, by: readKey)) { ReviewMustRead(entry: $0.item, raisedAbove: false, isCurrent: isCurrent, ctx: ctx) }
            CountedFold(title: "More places to read", count: page.moreReads.count,
                        detail: flagged > 0 ? "\(page.moreReads.count), \(flagged) with something that looks off" : nil) {
                ForEach(keyed(page.moreReads) { readKey($0.entry) }) { m in
                    ReviewMustRead(entry: m.item.entry, raisedAbove: m.item.raisedAbove, isCurrent: isCurrent, ctx: ctx)
                }
            }
        }
    }

    /// Never folded: a long file list scrolls in place instead.
    private var notCovered: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                ReviewSectionTitle("Not covered")
                Spacer()
                Button("Go to the checks") {
                    checksOpen = true
                    scroll(.checks)
                }
                .buttonStyle(.link)
                .font(.caption)
            }
            ForEach(page.notCovered) { gap in
                VStack(alignment: .leading, spacing: 2) {
                    Text(verbatim: gap.text).font(.caption).textSelection(.enabled)
                        .fixedSize(horizontal: false, vertical: true)
                    if gap.files.count > 8 {
                        ScrollView { gapFiles(gap.files) }.frame(height: 150)
                    } else if !gap.files.isEmpty {
                        gapFiles(gap.files)
                    }
                }
            }
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.orange.opacity(0.1), in: RoundedRectangle(cornerRadius: 6))
        .overlay(RoundedRectangle(cornerRadius: 6).stroke(Color.orange.opacity(0.4)))
        .id(ReviewPagePlace.notCovered)
    }

    private func gapFiles(_ files: [NotCovered.File]) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            ForEach(Array(files.enumerated()), id: \.offset) { _, f in
                HStack(spacing: 6) {
                    ReviewLocation(ctx: ctx, path: f.path, line: nil)
                    if let reason = f.reason { Text(verbatim: reason).font(.caption).foregroundStyle(.secondary) }
                }
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    // MARK: Folds

    private func problemFold(_ title: String, _ items: [PageItem]) -> some View {
        CountedFold(title: title, count: items.count) {
            ForEach(items) { ReviewProblem(item: $0, report: report, ctx: ctx) }
        }
    }

    private var claimsFold: some View {
        // Claims whose test showed them, so there is nothing left to read.
        let shownByTest = [("proved", "Proved"), ("unchanged", "Unchanged")]
        return CountedFold(title: report?.claims?.label ?? "Claims", count: page.claims.count,
                           detail: claimsDetail(page.claims)) {
            if report?.claims?.unclaimed != nil {
                Text("Replaces Claims. Proved: its test fails without the change and passes with it. Weaker proof: without the change it can't load. Unchanged: it passes both ways. Tested: a test checks it, but no run has shown it. Argued: only the code shows it. Unverified: the code can't show it, or the line given for it isn't there.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            claimList(page.claims.filter { c in !shownByTest.contains { $0.0 == c.proofOutcome } })
            ForEach(shownByTest, id: \.0) { outcome, label in
                let shown = page.claims.filter { $0.proofOutcome == outcome }
                CountedFold(title: label, count: shown.count) { claimList(shown) }
            }
            if claimTestsInFold { claimTestsPanel }
        }
    }

    private var claimTestsInFold: Bool { claimTests?.isInFold(of: page.claims) == true }

    @ViewBuilder private var claimTestsPanel: some View {
        if let claimTests, !claimTests.runnable.isEmpty { ReviewClaimTests(tests: claimTests, ctx: ctx) }
    }

    private func claimList(_ claims: [VerificationClaim]) -> some View {
        ForEach(keyed(claims) { "\($0.source):\($0.claim):\($0.path ?? ""):\($0.line ?? 0)" }) { c in
            ReviewClaimRow(claim: c.item, isCurrent: page.currentSections.contains("claims"), ctx: ctx)
        }
    }

    private var unclaimedFold: some View {
        let minor = page.unclaimed.filter { $0.minor == true }
        return CountedFold(title: page.unclaimedLabel, count: page.unclaimed.count) {
            Text(((report?.claims?.claimsNotMatched ?? 0) > 0
                ? "The code does this. Some of the PR's claims weren't checked, and one of those may cover it."
                : "The code does this and the PR doesn't say so.")
                + " Worth a closer look, but it doesn't count towards the verdict.")
                .font(.caption).foregroundStyle(.secondary)
            unclaimedList(page.unclaimed.filter { $0.minor != true })
            CountedFold(title: "Minor", count: minor.count) { unclaimedList(minor) }
        }
    }

    private func unclaimedList(_ items: [SeenBehaviour]) -> some View {
        ForEach(keyed(items) { "\($0.behaviour):\($0.path):\($0.line ?? 0)" }) { row in
            let u = row.item
            VStack(alignment: .leading, spacing: 3) {
                Text(verbatim: u.behaviour).font(.callout).textSelection(.enabled)
                ReviewLocation(ctx: ctx, path: u.path, line: u.line)
                ReviewItemActions(ctx: ctx, target: unclaimedTarget(u, label: page.unclaimedLabel),
                                  current: page.currentSections.contains("claims"))
            }
            .viewedDimmed(ctx.isViewed(u.path))
            .reviewFinding(ctx)
        }
    }

    private var tripwiresFold: some View {
        let tripwires = report?.malice?.tripwires ?? []
        let omitted = report?.malice?.tripwiresOmitted ?? 0
        return CountedFold(title: "Tripwires to confirm", count: tripwires.count + omitted) {
            ForEach(Array(tripwires.enumerated()), id: \.offset) { _, t in
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Text(verbatim: tripwireLabels[t.kind] ?? t.kind).font(.caption).foregroundStyle(.secondary)
                    ReviewLocation(ctx: ctx, path: t.path, line: t.line)
                    Text(verbatim: t.note).font(.caption).textSelection(.enabled)
                }
            }
            if omitted > 0 { Text("\(omitted) more not listed.").font(.caption).foregroundStyle(.secondary) }
        }
    }

    private var themesFold: some View {
        let unmapped = report?.changeMap?.unmapped ?? []
        let files = Set(page.themes.flatMap { $0.files.map(\.path) } + unmapped)
        return CountedFold(title: "Other files, by theme", count: files.count) {
            ForEach(keyed(page.themes, by: \.title)) { row in
                let t = row.item
                VStack(alignment: .leading, spacing: 4) {
                    HStack(spacing: 6) {
                        ReviewThemeChips(theme: t)
                        Text(verbatim: t.title).font(.callout.weight(.medium)).textSelection(.enabled)
                    }
                    .viewedDimmed(t.files.allSatisfy { ctx.isViewed($0.path) })
                    ReviewThemeDetail(theme: t, ctx: ctx)
                    ReviewItemActions(ctx: ctx, target: themeTarget(t), current: page.currentSections.contains("changeMap"))
                }
                .reviewFinding(ctx)
            }
            if !unmapped.isEmpty {
                HStack(alignment: .firstTextBaseline, spacing: 4) {
                    Text("In no theme:").font(.caption).foregroundStyle(.secondary)
                    ReviewWrapRow(unmapped.map { AnyView(ReviewLocation(ctx: ctx, path: $0, line: nil)) })
                }
            }
        }
    }

    private var checksFold: some View {
        // With nothing to show yet, running the checks is what the page is for.
        DisclosureGroup(isExpanded: Binding(get: { checksOpen ?? !page.anyResult }, set: { checksOpen = $0 })) {
            VStack(alignment: .leading, spacing: 14) {
                checks
                if let report { ReviewScores(page: page, report: report, ctx: ctx) }
            }
            .padding(.top, 6)
            .padding(.leading, 14)
            .frame(maxWidth: .infinity, alignment: .leading)
        } label: {
            FoldLabel(title: "Checks and scores", detail: "\(page.ran) of \(page.total) run")
        }
        .id(ReviewPagePlace.checks)
        // Kept as it first was, or the first result would close it on whoever just ran a check.
        .onAppear { if checksOpen == nil { checksOpen = !page.anyResult } }
    }
}

// MARK: Shared pieces

extension View {
    /// Struck through and dimmed once its file is viewed.
    func viewedDimmed(_ done: Bool) -> some View {
        strikethrough(done).opacity(done ? 0.5 : 1)
    }
}

private struct FoldLabel: View {
    let title: String
    let detail: String

    var body: some View {
        (Text(verbatim: title) + Text(verbatim: " (\(detail))").foregroundStyle(.secondary)).font(.callout)
    }
}

/// A row that opens in place. Its count is what it holds, so nothing folds away unseen.
private struct CountedFold<Content: View>: View {
    let title: String
    let count: Int
    /// What to show for the count, when a number alone says too little.
    var detail: String?
    @ViewBuilder let content: () -> Content
    @State private var isOpen = false

    var body: some View {
        if count > 0 {
            DisclosureGroup(isExpanded: $isOpen) {
                VStack(alignment: .leading, spacing: 12) { content() }
                    .padding(.top, 6)
                    .padding(.leading, 14)
                    .frame(maxWidth: .infinity, alignment: .leading)
            } label: {
                FoldLabel(title: title, detail: detail ?? "\(count)")
            }
        }
    }
}

/// A place the report names, as a link when the PR has the file.
struct ReviewLocation: View {
    let ctx: ReviewReportContext
    let path: String?
    let line: Int?
    var suffix: String?

    var body: some View {
        if let path, !path.isEmpty {
            ReviewPathLink(path: path, line: line, suffix: suffix, canOpen: ctx.canOpen(path)) { ctx.open(path, line) }
        }
    }
}

private func readKey(_ entry: VerificationMustRead) -> String {
    "\(entry.path)\(rangeSuffix(entry.lines)):\(entry.reason)"
}

private func changeKey(_ c: VerificationChange) -> String {
    "\(c.title):\(c.path ?? ""):\(c.line ?? 0)"
}

private func rangeSuffix(_ r: LineRange?) -> String {
    r.map { ":\($0.start)–\($0.end)" } ?? ""
}

/// A labelled line in an item: "Risk:", "Proof:", "Suggested fix:".
private struct Labelled: View {
    let label: String
    let text: String
    var color: Color = .primary

    var body: some View {
        (Text(verbatim: "\(label) ").foregroundStyle(.secondary) + Text(verbatim: text).foregroundStyle(color))
            .font(.caption)
            .textSelection(.enabled)
            .fixedSize(horizontal: false, vertical: true)
    }
}

/// Proofs and mitigations are the agent's reading of a checkout the PR's author
/// wrote, so the label says to confirm them rather than take them as checked.
private let claimHelp = "What the agent says it found. Open the file to confirm it: a test's name or a comment is not proof."

/// Proofs or mitigations under a label: what each shows, and where in the code.
private struct ReviewEvidenceList: View {
    let label: String
    let lines: [VerificationProof]
    let ctx: ReviewReportContext

    var body: some View {
        if !lines.isEmpty {
            VStack(alignment: .leading, spacing: 2) {
                Text(verbatim: label).foregroundStyle(.secondary).help(claimHelp)
                ForEach(Array(lines.enumerated()), id: \.offset) { _, p in
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        Text(verbatim: "• \(p.text)").textSelection(.enabled)
                        ReviewLocation(ctx: ctx, path: p.path, line: p.line)
                    }
                    .padding(.leading, 8)
                }
            }
            .font(.caption)
        }
    }
}

extension VerificationMitigation {
    fileprivate var asProof: VerificationProof {
        VerificationProof(text: text, path: path, line: line)
    }
}

private struct ReviewThemeChips: View {
    let theme: ChangeTheme

    var body: some View {
        Chip(text: theme.cohesion.capitalized,
             color: theme.cohesion == "outlier" ? .orange : theme.cohesion == "core" ? .blue : .secondary)
        Chip(text: theme.riskLabel, color: reportRiskColor(theme.risk),
             help: "How bad a mistake in this theme would be, before any proof. High: breaks users, data, money, security or a contract. Medium: breaks a feature. Low: an annoyance with a workaround. None: nothing a mistake could hurt.")
    }
}

/// What a theme changes, what shows its risk is handled, and its files.
private struct ReviewThemeDetail: View {
    let theme: ChangeTheme
    let ctx: ReviewReportContext

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Labelled(label: "Change:", text: theme.description)
            // A report from before themes carried proof says nothing either way, rather than "none found".
            if theme.risk != "none", let proofs = theme.proofs {
                if let why = theme.riskWhy, !why.isEmpty { Labelled(label: "Risk:", text: why) }
                if proofs.isEmpty {
                    Labelled(label: "Proof it's handled:", text: "None found", color: .orange)
                } else {
                    ReviewEvidenceList(label: "Proof it's handled:", lines: proofs, ctx: ctx)
                }
                if let missing = theme.unmitigated, !missing.isEmpty {
                    Labelled(label: "Not covered:", text: missing, color: .orange)
                }
            }
            ReviewWrapRow(theme.files.map { f in
                AnyView(ReviewLocation(ctx: ctx, path: f.path, line: f.lines?.start, suffix: rangeSuffix(f.lines)))
            })
        }
    }
}

/// The second opinion's verdict on a finding, with why.
private struct ReviewOpinionNote: View {
    let ctx: ReviewReportContext
    let opinion: FindingOpinion

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 6) {
                Chip(text: opinion.label,
                     color: opinion.verdict == "agree" ? .green : opinion.verdict == "disagree" ? .orange : .secondary)
                ReviewLocation(ctx: ctx, path: opinion.path, line: opinion.line)
                if opinion.sameModel == true {
                    Text("same model as this check").font(.caption).foregroundStyle(.secondary)
                }
            }
            Text(verbatim: opinion.reason).font(.caption).foregroundStyle(.secondary).textSelection(.enabled)
            if let quote = opinion.quote, !quote.isEmpty {
                Text(verbatim: quote).font(.caption.monospaced()).textSelection(.enabled)
            }
        }
    }
}

/// Why the session that wrote the PR left a finding, under the finding itself.
private struct ReviewSessionNote: View {
    let answer: SessionAnswer

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Chip(text: SessionAnswer.disagreesLabel, color: .orange)
            Text(verbatim: answer.reason).font(.caption).foregroundStyle(.secondary).textSelection(.enabled)
        }
    }
}

// MARK: One problem

/// One problem: its title and place, what goes wrong and the fix, who found it, and its actions.
private struct ReviewProblem: View {
    let item: PageItem
    let report: VerificationReport?
    let ctx: ReviewReportContext

    /// The opinion's reason shows without a click when it is why the item is folded, or left open.
    private var showsReason: Bool { item.folded || item.opinion?.verdict == "unsure" }

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            VStack(alignment: .leading, spacing: 4) {
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Chip(text: item.badge.uppercased(),
                         color: item.severity == "high" ? .red : item.severity == "medium" ? .orange : .secondary)
                    Text(verbatim: item.title).font(.callout.weight(.medium)).textSelection(.enabled)
                        .fixedSize(horizontal: false, vertical: true)
                }
                ReviewLocation(ctx: ctx, path: item.path, line: item.line)
                ForEach(Array(item.details.enumerated()), id: \.offset) { _, d in
                    if let label = d.label {
                        Labelled(label: label, text: d.text)
                    } else {
                        Text(verbatim: d.text).font(.caption).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                    }
                }
                ForEach(Array(item.claims.enumerated()), id: \.offset) { _, c in
                    Text(verbatim: "Claim \((claimStatusLabels[c.status] ?? c.status).lowercased()): \(c.claim)")
                        .font(.caption).foregroundStyle(.orange).textSelection(.enabled)
                    if let answer = c.sessionAnswer { ReviewSessionNote(answer: answer) }
                }
                notes
                if showsReason, let opinion = item.opinion { ReviewOpinionNote(ctx: ctx, opinion: opinion) }
                if let answer = item.sessionAnswer { ReviewSessionNote(answer: answer) }
                more
                if let suggestion = item.prevention { ReviewPrevention(suggestion: suggestion, ctx: ctx).id(suggestion.id) }
                actions
            }
            .reviewFinding(ctx)
            attention
        }
        .viewedDimmed(ctx.isViewed(item.path))
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var notes: some View {
        WrapLayout(spacing: 8) {
            Text(verbatim: item.foundBy.joined(separator: ", "))
            if item.noLine {
                Text("No line given").foregroundStyle(.orange)
                    .help("Yarvis couldn't find the code this quotes, so check it before acting on it.")
            }
            if !item.current { Text(ctx.older(item.target?.section)).foregroundStyle(.orange) }
            if let tests = item.tests { Text(tests).help("From the risk check's score of this change.") }
            if let opinion = item.opinion, !showsReason {
                Text(opinion.label).foregroundStyle(opinion.verdict == "disagree" ? Color.orange : .secondary)
            }
            if item.current, case .finding = item.source,
               let layer = changedUpstack(ctx.upstack, path: item.path, line: item.line) {
                Button("changed in #\(String(layer.number)) above") { openExternal(layer.url) }
                    .buttonStyle(.link)
                    .help("A PR stacked on this one changes this line; it may already be fixed there.")
            }
        }
        .font(.caption)
        .foregroundStyle(.secondary)
    }

    /// What only this kind of problem has, one click away.
    @ViewBuilder private var more: some View {
        let reason = showsReason ? nil : item.opinion
        switch item.source {
        case .theme(let theme):
            ReviewFold(title: "More") {
                HStack(spacing: 6) { ReviewThemeChips(theme: theme) }
                ReviewThemeDetail(theme: theme, ctx: ctx)
            }
        case .concern(let concern):
            let limits = mitigationsLimiting(concern.title, in: report?.risk?.mitigations ?? [])
            if !limits.isEmpty || reason != nil {
                ReviewFold(title: "More") {
                    ReviewEvidenceList(label: "Limited by:", lines: limits.map(\.asProof), ctx: ctx)
                    if let reason { ReviewOpinionNote(ctx: ctx, opinion: reason) }
                }
            }
        default:
            if let reason { ReviewFold(title: "More") { ReviewOpinionNote(ctx: ctx, opinion: reason) } }
        }
    }

    @ViewBuilder private var actions: some View {
        if let target = item.target {
            ReviewItemActions(ctx: ctx, target: target, current: item.current, folded: item.folded,
                              rejectedBefore: item.rejectedBefore)
        } else {
            switch item.source {
            case .risk:
                if let risk = report?.risk { ReviewScore(risk: risk, ctx: ctx, levelNamed: true) }
            case .evidence(_, let entry):
                if let url = entry?.url {
                    Button("Open on the PR") { openExternal(url) }.buttonStyle(.link).font(.caption).help(url)
                }
            case .mutation(let run):
                Button("Open mutation testing") {
                    ctx.context.openTab(ReviewTabSpec(kind: .mutation, prId: ctx.context.pr.prId))
                }
                .buttonStyle(.link).font(.caption)
                if let target = mutationTarget(run) { ReviewItemActions(ctx: ctx, target: target, feedbackOnly: true) }
            default: EmptyView()
            }
        }
    }

    @ViewBuilder private var attention: some View {
        if case .risk(let changes) = item.source, !changes.isEmpty {
            ReviewFold(title: "\(changes.count) \(changes.count == 1 ? "change" : "changes") scored 4 or 5") {
                ForEach(keyed(changes, by: changeKey)) { c in
                    ReviewAttentionChange(change: c.item, mitigations: report?.risk?.mitigations ?? [], isCurrent: item.current, ctx: ctx)
                }
            }
        }
    }
}

/// One verified, unclear or already raised claim, with the code behind it.
private struct ReviewClaimRow: View {
    let claim: VerificationClaim
    let isCurrent: Bool
    let ctx: ReviewReportContext

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Chip(text: claim.badge, color: claimColor(claim.status))
                Text(verbatim: claim.claim).font(.callout).fixedSize(horizontal: false, vertical: true)
            }
            WrapLayout(spacing: 8) {
                Text(verbatim: claim.source)
                ReviewLocation(ctx: ctx, path: claim.path, line: claim.line)
                ReviewLocation(ctx: ctx, path: claim.test?.path, line: claim.test?.line)
                if let covering = claim.coveredBy.flatMap(findingListLabel) { Text("see \(covering)") }
            }
            .font(.caption)
            .foregroundStyle(.secondary)
            if !claim.evidence.isEmpty { Text(verbatim: claim.evidence).font(.caption) }
            if let proof = claim.proof, proof.current { Text(verbatim: proof.reason).font(.caption) }
            if let answer = claim.sessionAnswer { ReviewSessionNote(answer: answer) }
            ForEach(Array((claim.behaviours ?? []).enumerated()), id: \.offset) { _, b in
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Text(verbatim: "Covers: \(b.behaviour)").font(.caption).foregroundStyle(.secondary)
                    ReviewLocation(ctx: ctx, path: b.path, line: b.line)
                }
            }
            ReviewItemActions(ctx: ctx, target: claimTarget(claim), current: isCurrent)
        }
        .textSelection(.enabled)
        .viewedDimmed(ctx.isViewed(claim.path))
        .reviewFinding(ctx)
    }

    private func claimColor(_ status: String) -> Color {
        switch status {
        case "verified": return .green
        case "partial": return .orange
        case "missing", "contradicted": return .red
        default: return .secondary
        }
    }
}

// MARK: Must-reads

/// A place to read: its question, its lines, and what already looks off or unclear in it.
private struct ReviewMustRead: View {
    let entry: VerificationMustRead
    /// Its lines hold a problem the page already lists.
    let raisedAbove: Bool
    let isCurrent: Bool
    let ctx: ReviewReportContext

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            VStack(alignment: .leading, spacing: 4) {
                Text(verbatim: entry.reason).font(.callout).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                if raisedAbove { Text("A problem above is about these lines.").font(.caption).foregroundStyle(.secondary) }
                ReviewLocation(ctx: ctx, path: entry.path, line: entry.lines?.start, suffix: rangeSuffix(entry.lines))
                // The diff is read at the current head, so it matches only current must-reads.
                if isCurrent { ReviewDiffSnippet(path: entry.path, lines: entry.lines, ctx: ctx) }
                ReviewItemActions(ctx: ctx, target: mustReadTarget(entry), current: isCurrent)
            }
            .reviewFinding(ctx)
            ForEach(keyed(entry.flags ?? []) { "\($0.note):\($0.line ?? 0)" }) { row in
                let flag = row.item
                VStack(alignment: .leading, spacing: 3) {
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        Chip(text: "LOOKS OFF", color: .orange,
                             help: "Something in this file that already looks wrong or unclear: check it, then post it, reject it or ask about it.")
                        Text(verbatim: flag.note).font(.caption).textSelection(.enabled)
                        if let line = flag.line { ReviewLocation(ctx: ctx, path: entry.path, line: line) }
                    }
                    ReviewItemActions(ctx: ctx, target: mustReadFlagTarget(flag, in: entry),
                                      current: isCurrent)
                }
                .reviewFinding(ctx)
                .padding(.leading, 8)
                .overlay(alignment: .leading) { Rectangle().fill(Color.orange.opacity(0.4)).frame(width: 1) }
            }
        }
        .viewedDimmed(ctx.isViewed(entry.path))
    }
}

/// Most diff rows a snippet shows before sending the reader to the file.
private let snippetMaxRows = 80

/// A must-read's part of the diff. Read only while open, so a closed report
/// loads nothing, and opening it again after a failure asks again.
private struct ReviewDiffSnippet: View {
    let path: String
    let lines: LineRange?
    let ctx: ReviewReportContext

    private enum Load {
        case rows([DiffLine])
        case tooLarge
        case failed
    }

    @State private var isOpen = false
    @State private var load: Load?

    var body: some View {
        DisclosureGroup("Show the diff", isExpanded: $isOpen) {
            Group {
                switch load {
                case nil: Text("Loading…").foregroundStyle(.secondary)
                case .failed?: Text("Couldn't load the diff.").foregroundStyle(.red)
                case .tooLarge?: Text("The diff is too large to show here.").foregroundStyle(.secondary)
                case .rows(let rows)? where rows.isEmpty: Text("No changes in these lines.").foregroundStyle(.secondary)
                case .rows(let rows)?: snippet(rows)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.top, 4)
        }
        .font(.caption)
        .task(id: "\(isOpen):\(ctx.context.pr.pr.headSha ?? ""):\(path)\(rangeSuffix(lines))") {
            guard isOpen else { return }
            load = nil
            let pr = ctx.context.pr
            do {
                let diff = try await ctx.context.client.reviewFileDiff(workspaceId: pr.workspaceId, prId: pr.prId, path: path)
                load = diff.tooLarge ? .tooLarge : .rows(rowsInRange(parseUnifiedDiff(diff.patch), lines: lines))
            } catch {
                if !Task.isCancelled { load = .failed }
            }
        }
    }

    private func snippet(_ rows: [DiffLine]) -> some View {
        ScrollView(.horizontal) {
            VStack(alignment: .leading, spacing: 0) {
                ForEach(rows.prefix(snippetMaxRows)) { row in
                    HStack(spacing: 8) {
                        Text(verbatim: row.newLine.map(String.init) ?? "").foregroundStyle(.tertiary)
                            .frame(width: 36, alignment: .trailing)
                        Text(verbatim: marker(row.kind) + row.text)
                            .foregroundStyle(row.kind == .hunk ? Color.secondary : .primary).fixedSize()
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(row.kind == .added ? Color.green.opacity(0.15) : row.kind == .removed ? .red.opacity(0.15) : .clear)
                }
                if rows.count > snippetMaxRows {
                    Text("\(rows.count - snippetMaxRows) more lines: open the file to read them.")
                        .foregroundStyle(.secondary).padding(.leading, 8)
                }
            }
            .font(.caption.monospaced())
            .textSelection(.enabled)
            .padding(.vertical, 4)
        }
        .background(Color.secondary.opacity(0.06), in: RoundedRectangle(cornerRadius: 4))
    }

    private func marker(_ kind: DiffLine.Kind) -> String {
        kind == .added ? "+" : kind == .removed ? "-" : " "
    }
}

// MARK: Scores

private func bandColor(_ band: Int) -> Color {
    band >= highImpactBand ? .red : band == 3 ? .orange : .green
}

private let bandHelp = "Impact, 1 to 5: how far a mistake in this change could spread. Scored the same way every time from what the change does, how much code uses it, and whether tests prove it. 4 and above needs a reviewer's attention."

/// The score: what the PR could break with nothing proven, and what is left
/// once its tests count. Older reports have only the second.
private struct ReviewScore: View {
    let risk: VerificationRisk
    let ctx: ReviewReportContext
    /// The item it is on already says the level.
    var levelNamed = false

    var body: some View {
        WrapLayout(spacing: 8) {
            if let impact = risk.impact {
                let potential = impact.potentialBand.flatMap { $0 != impact.band ? $0 : nil }
                if let potential {
                    Chip(text: "Potential \(potential)/5", color: bandColor(potential),
                         help: "The score if none of the PR's changes were proven by tests: how much could go wrong.")
                    Text("→").foregroundStyle(.secondary).accessibilityHidden(true)
                }
                Chip(text: "\(potential != nil ? "With its tests" : "Impact") \(impact.band)/5 · \(impactLabels[impact.band] ?? "")",
                     color: bandColor(impact.band),
                     help: potential != nil
                         ? "\(bandHelp) This counts the tests the PR has; other mitigations are listed under the risks they limit."
                         : bandHelp)
                ReviewItemActions(ctx: ctx, target: impactTarget(risk, impact), feedbackOnly: true)
                // The level shows, and is asked about, only when the agent judged it differently: otherwise the score says the same.
                if risk.level != riskLevel(forBand: impact.band) {
                    levelChip("The risk agent judged the PR riskier than its changes score, from something the score can't see, such as a failing CI check.")
                    ReviewItemActions(ctx: ctx, target: riskLevelTarget(risk), feedbackOnly: true)
                }
            } else {
                if !levelNamed { levelChip(nil) }
                ReviewItemActions(ctx: ctx, target: riskLevelTarget(risk), feedbackOnly: true)
            }
        }
    }

    private func levelChip(_ help: String?) -> some View {
        Chip(text: "\(risk.level) risk", color: reportRiskColor(risk.level), help: help)
    }
}

/// A change's kind, reach and proof as chips a reader can hover to learn what they mean.
private struct ReviewChangeTraits: View {
    let change: VerificationChange

    // What each trait means, copied from the definitions the risk agent
    // classifies by (`yarvis-review/agents/risk-reviewer.md`).
    private static let kindHelp = [
        "passive": "What it does: comments, formatting, docs or tests only. Behaviour can't change.",
        "reorganization": "What it does: code moved or split, with the same behaviour.",
        "addition": "What it does: new code that only a new flag, setting or endpoint reaches.",
        "removal": "What it does: deletes code.",
        "interface": "What it does: changes a signature, schema, API or config key other code relies on.",
        "logic": "What it does: an existing input now gets a different result or path.",
    ]
    private static let reachHelp = [
        "leaf": "Reach: used only in its own file, a test or a script.",
        "local": "Reach: used within its own module and at most one other.",
        "shared": "Reach: used from two to four other modules.",
        "core": "Reach: used from five or more modules, or something many features go through.",
    ]
    private static let evidenceHelp = [
        "proven": "Proof: a test that runs this would fail without the change.",
        "partial": "Proof: tests run some of it, but not all of what could break.",
        "unproven": "Proof: no test runs the changed lines.",
    ]

    var body: some View {
        WrapLayout(spacing: 4) {
            Chip(text: "\(change.band)/5", color: bandColor(change.band), help: bandHelp)
            Chip(text: change.kind, help: Self.kindHelp[change.kind])
            Chip(text: "reach: \(change.reach)", help: Self.reachHelp[change.reach])
            Chip(text: evidenceLabel(change.evidence), help: Self.evidenceHelp[change.evidence])
            if change.sensitive {
                Chip(text: "sensitive", help: "Touches secrets, permissions, what an agent may do, or deletes or migrates data. Raises the score by one.")
            } else if change.internal == true {
                Chip(text: "internal only", help: "A mistake can reach only staff, not clients. Lowers the score by one.")
            }
            if change.count > 1 { Chip(text: "×\(change.count)", help: "This entry stands for this many similar changes.") }
        }
    }
}

/// A change scored 4 or 5: what to confirm, what proves it, and what to add if nothing does.
private struct ReviewAttentionChange: View {
    let change: VerificationChange
    let mitigations: [VerificationMitigation]
    let isCurrent: Bool
    let ctx: ReviewReportContext

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(verbatim: change.title).font(.callout.weight(.medium)).textSelection(.enabled)
            ReviewLocation(ctx: ctx, path: change.path, line: change.line)
            ReviewChangeTraits(change: change)
            if !change.check.isEmpty { Labelled(label: "Confirm:", text: change.check) }
            if let proof = change.proof { ReviewEvidenceList(label: "Proof:", lines: [proof], ctx: ctx) }
            if let fix = change.fix, !fix.isEmpty { Labelled(label: "To prove it:", text: fix, color: .blue) }
            ReviewEvidenceList(label: "Limited by:",
                               lines: mitigationsLimiting(change.title, in: mitigations).map(\.asProof), ctx: ctx)
            ReviewItemActions(ctx: ctx, target: changeTarget(change), current: isCurrent)
        }
        .viewedDimmed(ctx.isViewed(change.path))
        .reviewFinding(ctx)
    }
}

/// The risk score and everything scored, less the changes already listed on a high-risk problem.
private struct ReviewScores: View {
    let page: ReviewPage
    let report: VerificationReport
    let ctx: ReviewReportContext

    var body: some View {
        if let risk = report.risk { scores(risk) }
        if let approach = report.approach, !page.needsAnswer.contains(where: { $0.source == .approach }) {
            VStack(alignment: .leading, spacing: 3) {
                Labelled(label: "\(approachLabels[approach.rating] ?? approach.rating):", text: approach.reason)
                ReviewItemActions(ctx: ctx, target: approachTarget(approach), current: page.currentSections.contains("approach"))
            }
            .reviewFinding(ctx)
        }
        if let claims = report.claims { tickets(claims) }
        if let second = report.secondOpinion {
            VStack(alignment: .leading, spacing: 2) {
                ForEach(second.summary, id: \.self) { text in
                    Text(verbatim: text).font(.caption)
                        .foregroundStyle(text == second.sameModelWarning ? Color.orange : .secondary)
                        .textSelection(.enabled)
                }
            }
        }
        if let repo = report.repoVerify {
            ReviewInstructedNote(label: "Repo verification", instructions: repo.instructions, commands: repo.commands ?? [],
                                 skipped: repo.skipped ?? [])
        }
        if let playbook = report.playbookVerify {
            ReviewInstructedNote(label: "Playbook verification", skipped: playbook.skipped ?? [])
        }
        if let coverage = report.coverage, coverage.isKnown { readFiles(coverage) }
    }

    @ViewBuilder private func scores(_ risk: VerificationRisk) -> some View {
        let isListedAbove = page.needsAnswer.contains { if case .risk = $0.source { return true } else { return false } }
        let unplaced = unplacedMitigations(report)
        VStack(alignment: .leading, spacing: 6) {
            if !isListedAbove {
                ReviewScore(risk: risk, ctx: ctx)
                if !risk.clientImpact.isEmpty { Labelled(label: "If it's wrong, users see:", text: risk.clientImpact) }
            }
            if let impact = risk.impact {
                Text(impactCountsText(impact.counts)
                    + (impact.raisedByVolume > 0
                        ? " · raised from \(impactLabels[impact.highestChangeBand] ?? "\(impact.highestChangeBand)") by the number of changes, so splitting the PR would lower it" : ""))
                    .font(.caption).foregroundStyle(.secondary)
            }
            ReviewEvidenceList(label: "Other mitigations in the PR:", lines: unplaced.map { m in
                VerificationProof(text: m.addresses.isEmpty ? m.text : "\(m.text) (limits: \(m.addresses))", path: m.path, line: m.line)
            }, ctx: ctx)
            if !isListedAbove {
                ForEach(keyed(attentionChanges(report), by: changeKey)) { c in
                    ReviewAttentionChange(change: c.item, mitigations: risk.mitigations,
                                          isCurrent: page.currentSections.contains("risk"), ctx: ctx)
                }
            }
            if let impact = risk.impact, !impact.changes.isEmpty { everyChange(impact) }
        }
    }

    private func everyChange(_ impact: VerificationImpact) -> some View {
        ReviewFold(title: "Every scored change (\(impact.changes.count))") {
            Text("Each change is scored 1 to 5 for how far a mistake in it could spread. Hover a label to see what it means."
                + (report.changeMap != nil ? " Grouped by the change map's themes." : ""))
                .font(.caption).foregroundStyle(.secondary)
            ForEach(Array(changesByTheme(impact, report.changeMap).enumerated()), id: \.offset) { _, group in
                if let theme = group.theme { Text(verbatim: theme).font(.caption).foregroundStyle(.secondary) }
                ForEach(Array(group.changes.enumerated()), id: \.offset) { _, c in
                    VStack(alignment: .leading, spacing: 2) {
                        HStack(spacing: 6) {
                            Text(verbatim: c.title).font(.caption).textSelection(.enabled)
                            ReviewLocation(ctx: ctx, path: c.path, line: c.line)
                        }
                        ReviewChangeTraits(change: c)
                    }
                }
            }
        }
    }

    /// What the claims were checked against.
    @ViewBuilder private func tickets(_ claims: VerificationClaims) -> some View {
        if claims.items.isEmpty { Text("No claims to check.").font(.caption).foregroundStyle(.secondary) }
        if let tickets = claims.tickets {
            if tickets.isEmpty {
                Text("Checked against the title and description; no tickets were read.").font(.caption).foregroundStyle(.secondary)
            } else {
                WrapLayout(spacing: 6) {
                    Text("Checked against the title, description and").foregroundStyle(.secondary)
                    ForEach(tickets, id: \.self) { t in
                        Button { openExternal(t.url) } label: { Text(verbatim: t.key) }.buttonStyle(.link).help(t.title)
                    }
                }
                .font(.caption)
            }
        }
    }

    /// What the checks read, when they read it all, and the bulk they only skimmed.
    @ViewBuilder private func readFiles(_ c: ReportCoverage) -> some View {
        let skimmed = c.skimmed ?? []
        let files = { (n: Int) in "\(n) \(n == 1 ? "file" : "files")" }
        if c.notExamined?.isEmpty != false {
            Text("At least one check read each of the \(files(c.examined ?? 0)) to read\(skimmed.isEmpty ? "" : ", and skimmed \(files(skimmed.count))").")
                .font(.caption).foregroundStyle(.secondary)
        }
        if !skimmed.isEmpty {
            ReviewFold(title: "Generated, skimmed: \(files(skimmed.count))") {
                Text("Lockfiles and generated, vendored or minified files. The checks read only their first page.")
                    .font(.caption).foregroundStyle(.secondary)
                ForEach(skimmed, id: \.self) { s in
                    HStack(spacing: 6) {
                        ReviewLocation(ctx: ctx, path: s.path, line: nil)
                        Text(verbatim: "(\(s.kind))").font(.caption).foregroundStyle(.secondary)
                    }
                }
            }
        }
    }
}

/// Under a repo or playbook check: which commit the repo's instructions came
/// from, how the commands they asked for ran, and the steps nobody could take.
private struct ReviewInstructedNote: View {
    let label: String
    var instructions: RepoInstructions?
    var commands: [RepoCommand] = []
    let skipped: [SkippedStep]

    var body: some View {
        if instructions != nil || !commands.isEmpty || !skipped.isEmpty {
            VStack(alignment: .leading, spacing: 4) {
                Text(label).font(.caption)
                if let instructions {
                    Text(verbatim: instructions.sentence).font(.caption).foregroundStyle(.secondary).textSelection(.enabled)
                }
                ForEach(Array(commands.enumerated()), id: \.offset) { _, c in
                    ReviewFold(title: "\(c.statusLabel) \(c.argv.joined(separator: " "))\(c.reason.map { " (\($0))" } ?? "")") {
                        if let why = c.why { Text(verbatim: why).font(.caption).foregroundStyle(.secondary) }
                        if let output = c.output, !output.isEmpty {
                            ScrollView {
                                Text(verbatim: output).font(.caption.monospaced()).textSelection(.enabled)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                            }
                            .frame(maxHeight: 190)
                        }
                    }
                }
                if !skipped.isEmpty {
                    ReviewFold(title: "\(skipped.count) \(skipped.count == 1 ? "step" : "steps") left for you") {
                        ForEach(Array(skipped.enumerated()), id: \.offset) { _, s in
                            Text(verbatim: "\(s.step) \(s.reason)").font(.caption).textSelection(.enabled)
                        }
                    }
                }
            }
        }
    }
}

/// Lays out views left to right, wrapping onto new lines.
struct ReviewWrapRow: View {
    let items: [AnyView]

    init(_ items: [AnyView]) {
        self.items = items
    }

    var body: some View {
        WrapLayout(spacing: 8) {
            ForEach(items.indices, id: \.self) { items[$0] }
        }
    }
}

/// Lays its views out in rows, wrapping at the width offered.
struct WrapLayout: Layout {
    var spacing: CGFloat

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let width = proposal.width ?? .infinity
        var x: CGFloat = 0, y: CGFloat = 0, rowHeight: CGFloat = 0, widest: CGFloat = 0
        for view in subviews {
            let size = size(of: view, in: width)
            if x > 0 && x + size.width > width {
                y += rowHeight + 4
                x = 0
                rowHeight = 0
            }
            x += size.width + spacing
            widest = max(widest, x - spacing)
            rowHeight = max(rowHeight, size.height)
        }
        return CGSize(width: min(widest, width), height: y + rowHeight)
    }

    /// A view wider than a row is held to it, so its text wraps instead of running off the side.
    private func size(of view: LayoutSubview, in width: CGFloat) -> CGSize {
        let ideal = view.sizeThatFits(.unspecified)
        return ideal.width <= width ? ideal : view.sizeThatFits(ProposedViewSize(width: width, height: nil))
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        let width = bounds.width
        var x = bounds.minX, y = bounds.minY, rowHeight: CGFloat = 0
        for view in subviews {
            let size = size(of: view, in: width)
            if x > bounds.minX && x + size.width > bounds.maxX {
                y += rowHeight + 4
                x = bounds.minX
                rowHeight = 0
            }
            view.place(at: CGPoint(x: x, y: y), proposal: ProposedViewSize(size))
            x += size.width + spacing
            rowHeight = max(rowHeight, size.height)
        }
    }
}

func reportRiskColor(_ level: String) -> Color {
    level == "high" ? .red : level == "medium" ? .orange : level == "none" ? .secondary : .green
}
