import AppKit
import SwiftUI
import YarvisClient

/// One PR on the PRs page: a header with its status and actions over the
/// description, reviewers, stack, checks and changed files.
struct PrsDetailView: View {
    let model: PrsModel
    let detail: PrsDetailModel
    @AppStorage("prs.fileListCollapsed") private var fileListCollapsed = false
    @FocusState private var keysFocused: Bool
    /// How often the open PR is read again, for new checks and reviews.
    private static let livePollInterval: Duration = .seconds(60)

    var body: some View {
        VStack(spacing: 0) {
            PrsDetailHeader(model: model, detail: detail)
            Divider()
            HSplitView {
                if !fileListCollapsed {
                    PrsFileList(detail: detail, collapse: { fileListCollapsed = true })
                        .frame(minWidth: 200, idealWidth: 260, maxWidth: 420)
                }
                PrsDetailBody(model: model, detail: detail, showFileList: fileListCollapsed ? {
                    fileListCollapsed = false
                } : nil)
                .frame(minWidth: 420)
            }
        }
        .focusable()
        .focusEffectDisabled()
        .focused($keysFocused)
        .onKeyPress(phases: .down, action: handleKey)
        .onAppear {
            detail.start(recordView: model.detailRecordsView)
            keysFocused = true
        }
        // A click in the file list leaves focus here, so the keys go on working.
        .onChange(of: detail.selectedFile) { _, _ in keysFocused = true }
        .task(id: detail.ref.key) {
            while !Task.isCancelled {
                try? await Task.sleep(for: Self.livePollInterval)
                // The provider's rate limit is shared, so a Mac in the background doesn't spend it.
                if !Task.isCancelled && NSApplication.shared.isActive { detail.refreshLive() }
            }
        }
    }

    /// J/K walk the files, N jumps to the next unviewed one, V marks the
    /// picked file viewed, Esc goes back. Never while a comment box has the
    /// keyboard, where those keys are typing (and Esc cancels the comment).
    private func handleKey(_ press: KeyPress) -> KeyPress.Result {
        guard !isEditingText(), press.modifiers.isDisjoint(with: [.command, .control, .option]) else { return .ignored }
        if press.key == .escape {
            model.closeDetail()
            return .handled
        }
        switch press.characters.lowercased() {
        case "j": detail.stepFile(by: 1)
        case "k": detail.stepFile(by: -1)
        case "n": detail.jumpToNextUnviewed()
        case "v": detail.toggleSelectedViewed()
        default: return .ignored
        }
        return .handled
    }
}

private struct PrsDetailHeader: View {
    let model: PrsModel
    let detail: PrsDetailModel
    @State private var starPending = false
    @State private var starError: String?
    @State private var openingReview = false
    @State private var reviewError: String?

    var body: some View {
        let status = derivePrUiStatus(detail.detail.value, fallbackState: detail.summary.state,
                                      fallbackDraft: detail.summary.draft)
        let starred = model.isStarred(detail.summary)
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 10) {
                Button("← Back") { model.closeDetail() }
                    .keyboardShortcut("[", modifiers: .command)
                    .help("Back to the list (Esc or ⌘[)")
                Button {
                    toggleStar()
                } label: {
                    Text("★").foregroundStyle(starred ? Color.yellow : Color.secondary.opacity(0.5))
                }
                .buttonStyle(.plain)
                .disabled(starPending)
                .help(starred ? "Unstar" : "Star")
                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 6) {
                        if detail.title.isEmpty {
                            Text("Loading…").italic().foregroundStyle(.secondary)
                        } else {
                            Text(detail.title).font(.headline).lineLimit(1).help(detail.title)
                        }
                        Text("#\(detail.ref.number)").foregroundStyle(.secondary)
                    }
                    HStack(spacing: 6) {
                        Text("\(detail.ref.displayRepo) · \(authorLabel)").lineLimit(1)
                        // With no title yet, the title's place already says Loading….
                        if detail.detail.loading && !detail.title.isEmpty {
                            Text("Loading…").foregroundStyle(.indigo)
                        }
                    }
                    .font(.caption)
                    .foregroundStyle(.secondary)
                }
                Spacer()
                Chip(text: status.label, color: ReviewPrBarView.color(status))
                Button(openingReview ? "Opening…" : reviewError != nil ? "Couldn't open — retry" : "Open in review workspace") {
                    openReview()
                }
                .disabled(openingReview)
                .help(reviewError ?? "Open this PR in a review workspace: a local checkout with tabs")
                .controlSize(.small)
            }
            ReviewPrActionsRow(pr: detail, bar: detail.bar, status: status)
            ReviewConflictBanner(pr: detail, bar: detail.bar)
            PrSinceReviewNote(model: model, detail: detail)
            PrNewCommitsNote(detail: detail)
            if let error = starError ?? detail.bar.actionError {
                Text(error).font(.caption).foregroundStyle(.red).textSelection(.enabled)
            }
            if let error = detail.recordViewError {
                Text(error).font(.caption).foregroundStyle(.orange).textSelection(.enabled)
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 10)
    }

    private var authorLabel: String {
        if let author = detail.detail.value?.author, !author.isEmpty { return author }
        return detail.summary.author.isEmpty ? "—" : detail.summary.author
    }

    private func toggleStar() {
        starPending = true
        starError = nil
        var pr = detail.summary
        pr.title = detail.title
        Task {
            do { try await model.toggleStar(pr) } catch { starError = error.localizedDescription }
            starPending = false
        }
    }

    private func openReview() {
        openingReview = true
        reviewError = nil
        Task {
            do {
                try await model.openInReviewWorkspace(detail.summary, title: detail.title)
            } catch {
                reviewError = error.localizedDescription
            }
            openingReview = false
        }
    }
}

/// A line under the header when the PR was pushed to since the diff on
/// screen was read, and the button that loads the new commits.
private struct PrNewCommitsNote: View {
    let detail: PrsDetailModel

    var body: some View {
        if detail.newCommitsText != nil || detail.loadLatestError != nil {
            HStack(spacing: 8) {
                if let text = detail.newCommitsText {
                    Text(text)
                    if let label = detail.loadLatestLabel {
                        Button(detail.loadingLatest ? "Loading…" : label) { detail.loadLatest() }
                            .disabled(detail.loadingLatest)
                    }
                }
                if let error = detail.loadLatestError {
                    Text(error).foregroundStyle(.red).textSelection(.enabled)
                }
                Spacer(minLength: 0)
            }
            .font(.caption)
            .controlSize(.small)
            .padding(6)
            .background(Color.orange.opacity(0.1), in: RoundedRectangle(cornerRadius: 6))
        }
    }
}

/// A line under the header when the PR moved on from the user's last review,
/// pointing at the review workspace tab that shows what changed.
private struct PrSinceReviewNote: View {
    let model: PrsModel
    let detail: PrsDetailModel
    @State private var opening = false
    @State private var error: String?

    var body: some View {
        if let text = sinceReviewNoteText(detail.reviewMark.value) {
            let viaProvider = detail.reviewMark.value?.mark?.source == "provider"
            HStack(spacing: 8) {
                Text(text + (viaProvider ? " (your last review was on \(detail.ref.providerName))" : ""))
                Button(opening ? "Opening…" : "See what changed in a review workspace") { open() }
                    .disabled(opening)
                if let error { Text(error).foregroundStyle(.red) }
                Spacer(minLength: 0)
            }
            .font(.caption)
            .controlSize(.small)
            .padding(6)
            .background(Color.blue.opacity(0.1), in: RoundedRectangle(cornerRadius: 6))
        }
    }

    private func open() {
        opening = true
        error = nil
        Task {
            do {
                try await model.openInReviewWorkspace(detail.summary, title: detail.title, tab: .sinceReview)
            } catch {
                self.error = error.localizedDescription
            }
            opening = false
        }
    }
}

private struct PrsDetailBody: View {
    let model: PrsModel
    let detail: PrsDetailModel
    /// Set while the file list is folded away, to bring it back.
    let showFileList: (() -> Void)?
    @State private var reviewersOpen = true
    @State private var stackOpen = true
    @State private var checksOpen = false

    var body: some View {
        ScrollViewReader { proxy in
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    if let error = detail.detail.error {
                        HStack(spacing: 8) {
                            Text(error).foregroundStyle(.red).textSelection(.enabled)
                            Button("Retry") { detail.refreshProvider() }.controlSize(.small)
                        }
                    }
                    description
                    section("Reviewers", summary: detail.detail.value.map { reviewersSummary($0.reviewers) },
                            open: $reviewersOpen) {
                        if let value = detail.detail.value { PrReviewersList(reviewers: value.reviewers) }
                    }
                    if let stack = detail.shownStack, isStacked(stack) {
                        section("Stack", summary: stackSummary(stack, current: detail.ref), open: $stackOpen) {
                            PrStackList(model: model, stack: stack, current: detail.ref)
                        }
                    }
                    section("Checks", summary: detail.detail.value.map(checksLine),
                            open: $checksOpen) {
                        if let value = detail.detail.value {
                            HStack { PrChecksCount(checks: value.checks) }
                            PrChecksList(detail: value, ref: detail.ref, client: detail.client)
                        }
                    }
                    HStack(spacing: 8) {
                        if let showFileList {
                            Button("›", action: showFileList).help("Show file list")
                        }
                        ReviewSectionTitle("Files")
                    }
                    .help("J/K: next or previous file · N: next unviewed · V: mark viewed")
                    PrsFileDiffs(detail: detail)
                }
                .padding(20)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .task(id: detail.jumpRequest) { await landPrFileJump(detail, proxy: proxy) }
        }
    }

    @ViewBuilder
    private var description: some View {
        if let value = detail.detail.value {
            VStack(alignment: .leading, spacing: 8) {
                ReviewSectionTitle("Description")
                let body = value.body.trimmingCharacters(in: .whitespacesAndNewlines)
                if body.isEmpty {
                    Text("No description.").foregroundStyle(.secondary)
                } else {
                    MarkdownText(body).textSelection(.enabled)
                }
            }
            VStack(alignment: .leading, spacing: 8) {
                ReviewSectionTitle("Comments")
                let general = value.reviewThreads.filter { $0.path == nil || $0.line == nil || $0.isOutdated }
                if general.isEmpty {
                    Text("No general comments.").foregroundStyle(.secondary)
                }
                ForEach(keyedThreads(general), id: \.key) { _, thread in
                    PrThreadView(pr: detail, thread: thread, showsLocation: true)
                }
                if value.reviewThreadsTruncated == true {
                    Text("Not every comment thread could be loaded. The rest are on the provider's site.")
                        .font(.caption).foregroundStyle(.secondary)
                }
            }
        } else if detail.detail.error == nil {
            ProgressView().controlSize(.small)
        }
    }

    private func checksLine(_ value: PrDetail) -> String {
        [checksSummary(value.checks), detail.detailIsNewer ? "for the new commits, not this diff" : ""]
            .filter { !$0.isEmpty }.joined(separator: " · ")
    }

    private func section<Content: View>(_ title: String, summary: String?, open: Binding<Bool>,
                                        @ViewBuilder content: @escaping () -> Content) -> some View {
        DisclosureGroup(isExpanded: open) {
            VStack(alignment: .leading, spacing: 8) { content() }
                .padding(.top, 6)
                .frame(maxWidth: .infinity, alignment: .leading)
        } label: {
            HStack(spacing: 6) {
                ReviewSectionTitle(title)
                if let summary, !summary.isEmpty {
                    Text("· \(summary)").font(.caption).foregroundStyle(.secondary)
                }
            }
        }
    }
}

/// A stack of PRs, top (furthest from the trunk) first, as stacks are drawn
/// everywhere else, with the branch the bottom targets underneath.
private struct PrStackList: View {
    let model: PrsModel
    let stack: PrStack
    let current: PrRef

    var body: some View {
        let topDown = Array(stack.entries.reversed())
        VStack(alignment: .leading, spacing: 2) {
            ForEach(Array(topDown.enumerated()), id: \.offset) { _, entry in
                row(entry, isCurrent: entry.hasPullRequest && entry.ref.key == current.key)
            }
            HStack(spacing: 6) {
                Text("└").frame(width: 14)
                Text(stack.entries.first?.baseRef.isEmpty == false ? stack.entries[0].baseRef : stack.trunk)
                    .font(.caption.monospaced())
            }
            .font(.caption)
            .foregroundStyle(.secondary)
        }
        .frame(maxWidth: 760, alignment: .leading)
    }

    private func row(_ entry: StackEntry, isCurrent: Bool) -> some View {
        let glance = stackEntryGlance(entry)
        return HStack(alignment: .top, spacing: 6) {
            Text(glance.icon).font(.caption2).foregroundStyle(prGlanceColor(glance)).frame(width: 14)
            Button {
                model.open(PrSummary(stackEntry: entry), heldStack: stack)
            } label: {
                VStack(alignment: .leading, spacing: 1) {
                    HStack(spacing: 4) {
                        if entry.hasPullRequest {
                            Text("#\(entry.number)").font(.caption.monospaced()).foregroundStyle(.secondary)
                        }
                        Text(entry.title.isEmpty ? entry.headRef : entry.title)
                            .font(.caption)
                            .foregroundStyle(entry.hasPullRequest ? .primary : .secondary)
                            .lineLimit(1)
                    }
                    HStack(spacing: 8) {
                        Text(glance.label).foregroundStyle(prGlanceColor(glance))
                        Text(entry.headRef).font(.caption2.monospaced()).lineLimit(1)
                        if entry.needsUpdate == true {
                            Text("needs restack").foregroundStyle(.orange)
                                .help("The layer below has moved since this branch")
                        }
                        if isCurrent { Text("you are here").foregroundStyle(.indigo) }
                    }
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .disabled(!entry.hasPullRequest || isCurrent)
            .help(entry.hasPullRequest ? "Review #\(entry.number) in yarvis" : "This branch has no PR yet")
            if let url = URL(string: entry.url), !entry.url.isEmpty {
                Button("↗") { openWebLink(url) }
                    .buttonStyle(.plain)
                    .foregroundStyle(.secondary)
                    .help("Open #\(entry.number) on GitHub")
            }
        }
        .padding(.horizontal, 6)
        .padding(.vertical, 3)
        .background(isCurrent ? Color.indigo.opacity(0.12) : .clear, in: RoundedRectangle(cornerRadius: 4))
    }
}
