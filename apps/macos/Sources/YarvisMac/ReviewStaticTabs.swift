import SwiftUI
import YarvisClient

/// A scrolling page for one of the PR's info tabs, with the detail's
/// loading and error states handled once.
private struct DetailPage<Content: View>: View {
    let context: ReviewTabContext
    @ViewBuilder let content: (PrDetail) -> Content

    var body: some View {
        let detail = context.pr.detail
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                if let value = detail.value {
                    content(value)
                } else if let error = detail.error {
                    Text(error).foregroundStyle(.red).textSelection(.enabled)
                } else {
                    ProgressView().controlSize(.small)
                }
            }
            .frame(maxWidth: 820, alignment: .leading)
            .padding(16)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .onAppear { context.pr.loadDetail() }
    }
}

struct ReviewDescriptionTab: View {
    let context: ReviewTabContext

    var body: some View {
        DetailPage(context: context) { detail in
            ReviewSectionTitle("Description")
            let body = detail.body.trimmingCharacters(in: .whitespacesAndNewlines)
            if body.isEmpty {
                Text("No description.").foregroundStyle(.secondary)
            } else {
                MarkdownText(body).textSelection(.enabled)
            }
            ReviewSectionTitle("Comments")
            let general = detail.reviewThreads.filter { $0.path == nil || $0.line == nil }
            if general.isEmpty {
                Text("No general comments.").foregroundStyle(.secondary)
            }
            ForEach(keyedThreads(general), id: \.key) { _, thread in
                PrThreadView(context: context, thread: thread, showsLocation: true)
            }
            if detail.reviewThreadsTruncated == true {
                Text("Not every comment thread could be loaded. The rest are on the provider's site.")
                    .font(.caption).foregroundStyle(.orange)
            }
        }
    }
}

struct ReviewReviewersTab: View {
    let context: ReviewTabContext

    var body: some View {
        DetailPage(context: context) { detail in
            ReviewSectionTitle("Reviewers")
            PrReviewersList(reviewers: detail.reviewers)
        }
    }

    static func color(_ state: ReviewerState) -> Color {
        switch state {
        case .approved: return .green
        case .changesRequested: return .red
        case .commented: return .blue
        case .pending: return .orange
        case .dismissed: return .secondary
        }
    }
}

/// A PR's reviewers and where each stands. Also the PRs page's Reviewers section.
struct PrReviewersList: View {
    let reviewers: [PrReviewer]

    var body: some View {
        if reviewers.isEmpty {
            Text("No reviewers requested.").foregroundStyle(.secondary)
        }
        ForEach(sortReviewers(reviewers), id: \.login) { reviewer in
            HStack {
                Circle().fill(ReviewReviewersTab.color(reviewer.state)).frame(width: 8, height: 8)
                Text(reviewer.login)
                Spacer()
                Chip(text: reviewer.state.label, color: ReviewReviewersTab.color(reviewer.state))
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 6)
            .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: 6))
        }
    }
}

struct ReviewChecksTab: View {
    let context: ReviewTabContext

    var body: some View {
        DetailPage(context: context) { detail in
            HStack {
                ReviewSectionTitle("Checks")
                PrChecksCount(checks: detail.checks)
            }
            PrChecksList(detail: detail, ref: context.pr.ref, client: context.client)
        }
    }

    static func color(_ check: PrCheck) -> Color {
        switch checkTone(check) {
        case .running: return .orange
        case .passed: return .green
        case .failed: return .red
        }
    }
}

/// "12 checks" and a button copying them all.
struct PrChecksCount: View {
    let checks: [PrCheck]

    var body: some View {
        if !checks.isEmpty {
            Text("\(checks.count) checks").font(.caption).foregroundStyle(.secondary)
            CopyButton(text: checksClipboardText(checks), help: "Copy every check")
        }
    }
}

/// A PR's checks, each linking to its run. Also the PRs page's Checks section.
/// A failed GitHub Actions check can show its log in place.
struct PrChecksList: View {
    let detail: PrDetail
    let ref: PrRef
    let client: YarvisClient
    @State private var openLog: Int?

    var body: some View {
        if detail.checksUnavailable == true {
            Text("This GitHub token can't read this pull request's checks. A fine-grained token can't be given "
                + "the Checks permission, so open the PR on GitHub to see them.")
                .foregroundStyle(.secondary)
        } else if detail.checks.isEmpty {
            Text("No checks reported.").foregroundStyle(.secondary)
        }
        ForEach(Array(detail.checks.enumerated()), id: \.offset) { _, check in
            HStack(spacing: 8) {
                Text(checkGlyph(check)).foregroundStyle(ReviewChecksTab.color(check)).frame(width: 14)
                if let url = check.url, clipboardSafeURL(url) != nil {
                    Button(check.name) { openExternal(url) }
                        .buttonStyle(.link)
                        .help(url)
                } else {
                    Text(check.name)
                }
                Spacer()
                Text(checkOutcome(check)).font(.caption).foregroundStyle(.secondary)
                if let url = clipboardSafeURL(check.url) { CopyButton(text: url, help: "Copy the check's link") }
                if let runId = checkLogRunId(ref, check) {
                    Button(openLog == runId ? "Hide log" : "View log") {
                        openLog = openLog == runId ? nil : runId
                    }
                    .controlSize(.small)
                    .help("Show the failing step's output")
                }
            }
            if let runId = checkLogRunId(ref, check), openLog == runId {
                CheckLogView(ref: ref, checkRunId: runId, client: client)
            }
        }
    }
}

/// The failing step's output of one failed check, read through the server,
/// which trims it to the step's last lines and redacts credentials.
struct CheckLogView: View {
    let ref: PrRef
    let checkRunId: Int
    let client: YarvisClient
    @State private var log: FailedJobLog?
    @State private var error: String?

    var body: some View {
        Group {
            if let error {
                Text(error).font(.caption).foregroundStyle(.red).textSelection(.enabled)
            } else if let log {
                if let text = log.log {
                    VStack(alignment: .leading, spacing: 4) {
                        HStack(spacing: 6) {
                            Text((log.step.map { "Step “\($0)”" } ?? "End of the job's log")
                                + (log.truncated ? " · last lines only" : ""))
                                .font(.caption).foregroundStyle(.secondary)
                            CopyButton(text: text, help: "Copy the log")
                        }
                        ScrollView {
                            Text(text)
                                .font(.system(.caption, design: .monospaced))
                                .textSelection(.enabled)
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .padding(6)
                        }
                        .frame(maxHeight: 320)
                        .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: 6))
                    }
                } else {
                    Text(log.unavailable ?? "No log to show.").font(.caption).foregroundStyle(.secondary)
                }
            } else {
                HStack(spacing: 6) {
                    ProgressView().controlSize(.small)
                    Text("Reading the log…").font(.caption).foregroundStyle(.secondary)
                }
            }
        }
        .padding(.leading, 22)
        .task(id: checkRunId) {
            do {
                log = try await client.checkLog(ref, checkRunId: checkRunId)
                error = nil
            } catch {
                self.error = error.localizedDescription
            }
        }
    }
}

struct ReviewCommentsTab: View {
    let context: ReviewTabContext
    @State private var showResolved = false

    var body: some View {
        DetailPage(context: context) { detail in
            let threads = detail.reviewThreads
            let resolved = threads.filter(\.isResolved).count
            HStack(spacing: 12) {
                ReviewSectionTitle("Comments")
                Text("\(threads.count - resolved) open · \(resolved) resolved")
                    .font(.caption).foregroundStyle(.secondary)
                if resolved > 0 {
                    Button(showResolved ? "Hide resolved" : "Show resolved") { showResolved.toggle() }
                        .controlSize(.small)
                }
            }
            conversation(detail)
            let shown = showResolved ? threads : threads.filter { !$0.isResolved }
            let grouped = groupThreadsByPath(shown)
            if shown.isEmpty {
                Text(threads.isEmpty ? "No review threads." : "Every thread is resolved.").foregroundStyle(.secondary)
            }
            ForEach(keyedThreads(grouped.general), id: \.key) { _, thread in
                PrThreadView(context: context, thread: thread, showsLocation: true)
            }
            ForEach(grouped.files, id: \.path) { group in
                VStack(alignment: .leading, spacing: 8) {
                    Button(group.path) { context.openTab(.diff(prId: context.pr.prId, path: group.path)) }
                        .buttonStyle(.link)
                        .font(.callout.monospaced())
                    ForEach(keyedThreads(group.threads), id: \.key) { _, thread in
                        if let line = thread.line {
                            Button("Go to line \(line) →") {
                                context.openTab(.diff(prId: context.pr.prId, path: group.path, revealLine: line))
                            }
                            .buttonStyle(.link)
                            .font(.caption)
                        }
                        PrThreadView(context: context, thread: thread)
                    }
                }
            }
            if detail.reviewThreadsTruncated == true {
                Text("This PR has more threads than were loaded; open it on the provider to see them all.")
                    .font(.caption).foregroundStyle(.orange)
            }
        }
    }

    @ViewBuilder
    private func conversation(_ detail: PrDetail) -> some View {
        let comments = detail.conversation ?? []
        if !comments.isEmpty {
            ReviewSectionTitle("Conversation")
            if detail.conversationTruncated == true {
                Text("Showing the latest \(comments.count); open the PR on the provider for the rest.")
                    .font(.caption).foregroundStyle(.orange)
            }
            ForEach(comments) { comment in
                VStack(alignment: .leading, spacing: 4) {
                    Text(comment.author).font(.caption.weight(.semibold))
                    MarkdownText(comment.body).textSelection(.enabled)
                }
                .padding(8)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: 6))
            }
        }
    }
}
