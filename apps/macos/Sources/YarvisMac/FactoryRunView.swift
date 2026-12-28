import SwiftUI
import YarvisClient

/// One run's page: where it is, what waits on the user, the criteria, each
/// step and review, and a timeline. Text a session or reviewer wrote is
/// always labelled as theirs, and shown as plain text.
struct FactoryRunView: View {
    @State private var model: FactoryRunModel

    init(runId: String, factory: FactoryModel) {
        _model = State(initialValue: FactoryRunModel(runId: runId, factory: factory))
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 20) {
                HStack(spacing: 10) {
                    Button("← Factory") { model.factory.openRunId = nil }.buttonStyle(.link)
                    // Always laid out, so a refresh doesn't move the cards under the pointer.
                    ProgressView().controlSize(.small).opacity(model.refreshing ? 1 : 0)
                }
                if let detail = model.detail {
                    FactoryRunBody(model: model, detail: detail)
                } else if let error = model.loadError {
                    Text(error).foregroundStyle(.red).textSelection(.enabled)
                }
            }
            .padding(24)
            .frame(maxWidth: 900, alignment: .leading)
            .frame(maxWidth: .infinity)
        }
        .task { await model.follow() }
    }
}

private struct FactoryRunBody: View {
    let model: FactoryRunModel
    let detail: FactoryRunDetail
    @State private var outcomes: [String: FactoryCardOutcome] = [:]

    private var run: FactoryRun { detail.run }
    private var many: Bool { run.hasManyTickets }

    var body: some View {
        header
        if many || !detail.openRequests.isEmpty {
            ArmedWhileUnchanged(shown: FactoryCardsShown(requests: detail.openRequests, outcomes: outcomes, run: run,
                                                         errors: [model.actionError, model.loadError])) { armed in
                // One view, so the wait runs once rather than for each part.
                VStack(alignment: .leading, spacing: 20) {
                    FactoryRequestList(requests: detail.openRequestsForRun,
                                       factory: model.factory, armed: armed, outcomes: $outcomes) { await model.reload() }
                    if many {
                        ForEach(run.tickets) { ticket in
                            FactoryTicketSection(model: model, detail: detail, ticket: ticket, armed: armed, outcomes: $outcomes)
                        }
                    }
                }
            }
        }
        if run.isLive { FactoryTellRun(model: model) }
        if !run.mergedTickets.isEmpty { FactoryReportProblem(model: model, run: run) }
        if run.hasCriteriaToShow { FactoryCriteria(run: run) }
        // With several tickets, a ticket's own steps show under it.
        FactorySteps(steps: run.steps.filter { !many || $0.ticketId == nil }, app: model.factory.app)
        FactoryCriteriaReviews(reviews: run.criteriaReviews)
        if !many { FactoryPrReviews(reviews: run.prReviews, offset: 0) }
        if let metrics = detail.metrics { FactoryMetrics(metrics: metrics) }
        FactoryTimeline(entries: detail.timeline)
    }

    private var header: some View {
        VStack(alignment: .leading, spacing: 6) {
            FlowLayout(spacing: 8) {
                Text(run.statusLabel).fontWeight(.medium).foregroundStyle(run.status.tone.color)
                if run.isPaused { FactoryTag("Paused", tint: .orange) }
                if run.sourceKind == "github_issue", let url = run.sourceUrl {
                    Button(run.fullTicketRef) { openExternal(url) }.buttonStyle(.link)
                } else {
                    Text(run.fullTicketRef).foregroundStyle(.secondary)
                }
                if let line = run.lineName { FactoryTag(line) }
                if !many, let mode = run.builderIsolation { FactoryIsolationTag(mode: mode) }
                if run.tooBig { FactoryTag("Too big for one PR", tint: .orange) }
            }
            .font(.caption)
            Text(run.sourceTitle).font(.title2.bold()).textSelection(.enabled)
            HStack(spacing: 8) {
                if !many {
                    if let url = run.prUrl { FactoryPrLink(url: url, number: run.prNumber) }
                    if run.workStreamId != nil {
                        Button("Ship stream" + (run.shipStage.map { ": \(shipStageLabel($0))" } ?? "")) {
                            model.factory.app.section = .headsDown
                        }
                    }
                    if run.status == .prOpen, let sha = run.shippedHeadSha { FactoryReviewedAt(sha: sha) }
                }
                Spacer()
                actions
            }
            if !many, let error = run.error {
                Text(error).font(.caption).foregroundStyle(.red).textSelection(.enabled)
            }
            ErrorLine(text: model.actionError)
            ErrorLine(text: model.loadError)
        }
    }

    @ViewBuilder private var actions: some View {
        let id = run.id
        Group {
            if run.status == .queued {
                Button("Move up") { model.act { try await $0.moveFactoryRun(id: id, up: true) } }
                Button("Move down") { model.act { try await $0.moveFactoryRun(id: id, up: false) } }
            }
            if run.canPauseOrResume {
                let paused = run.isPaused
                Button(paused ? "Resume this run" : "Pause this run") {
                    model.act { try await $0.setFactoryRunPaused(id: id, !paused) }
                }
            }
            if run.isLive {
                Button("Cancel", role: .destructive) { model.act { try await $0.cancelFactoryRun(id: id) } }
            }
        }
        .disabled(model.busy)
    }
}

/// One ticket of a run with several: where it is, what it waits on the user
/// for, its PR, and its own steps and reviews.
private struct FactoryTicketSection: View {
    let model: FactoryRunModel
    let detail: FactoryRunDetail
    let ticket: FactoryTicket
    let armed: Bool
    @Binding var outcomes: [String: FactoryCardOutcome]

    private var run: FactoryRun { detail.run }

    var body: some View {
        let open = detail.openRequests(for: ticket)
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 8) {
                Text(ticket.name).font(.headline)
                Text(ticket.label(open: open, in: run.tickets)).fontWeight(.medium).foregroundStyle(ticket.tone.color)
                if let mode = ticket.builderIsolation { FactoryIsolationTag(mode: mode) }
                if ticket.status == .prOpen, let sha = ticket.shippedHeadSha { FactoryReviewedAt(sha: sha) }
                Spacer()
                if let url = ticket.trackerUrl { Button("Tracker item") { openExternal(url) }.buttonStyle(.link) }
                if let url = ticket.prUrl { FactoryPrLink(url: url, number: ticket.prNumber) }
                if ticket.shipStage != nil {
                    Button("Ship stream") { model.factory.app.section = .headsDown }
                }
                if run.canRetry(ticket) {
                    Button("Build it again") {
                        let (runId, ticketId) = (run.id, ticket.id)
                        model.act { try await $0.retryFactoryTicket(runId: runId, ticketId: ticketId) }
                    }
                    .disabled(model.busy || !armed)
                }
            }
            .font(.caption)
            if let title = ticket.titleLine {
                VStack(alignment: .leading, spacing: 2) {
                    Text(title)
                    if let scope = ticket.scope, !scope.isEmpty { Text(scope) }
                }
                .font(.callout)
                .foregroundStyle(.secondary)
                .textSelection(.enabled)
            }
            if let error = ticket.error {
                Text(error).font(.caption).foregroundStyle(.red).textSelection(.enabled)
            }
            FactoryRequestList(requests: open, factory: model.factory, armed: armed, outcomes: $outcomes) { await model.reload() }
            FactorySteps(steps: run.steps.filter { $0.ticketId == ticket.id }, app: model.factory.app)
            FactoryPrReviews(reviews: run.prReviews.filter { $0.ticketId == ticket.id }, offset: run.criteriaBefore(ticket))
        }
        .headsDownCard(tint: open.isEmpty ? nil : .orange)
        .accessibilityElement(children: .contain)
        .accessibilityLabel(ticket.replaced ? "\(ticket.name), earlier ticket"
            : ticket.number == nil ? "\(ticket.name) ticket" : ticket.name)
    }
}

/// The user's note for a live run. A refine or build step with no question
/// open gets it now; otherwise it waits for the next step that talks to a session.
private struct FactoryTellRun: View {
    @Bindable var model: FactoryRunModel

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("Tell the run something").font(.headline)
            BorderedEditor(text: $model.note)
                .accessibilityLabel("Note for the run")
            HStack(alignment: .firstTextBaseline) {
                Button("Send") { Task { await model.sendNote() } }
                    .disabled(model.sendingNote || model.note.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                if let result = model.noteResult { Text(result).foregroundStyle(.secondary) }
                if let error = model.noteError { Text(error).foregroundStyle(.red).textSelection(.enabled) }
            }
            .font(.caption)
        }
    }
}

/// The user's report of a problem with work that has merged, which queues a run to fix it.
private struct FactoryReportProblem: View {
    @Bindable var model: FactoryRunModel
    let run: FactoryRun

    var body: some View {
        let merged = run.mergedTickets
        VStack(alignment: .leading, spacing: 6) {
            Text("Report a problem").font(.headline)
            if run.hasManyTickets {
                Picker("Ticket with the problem", selection: Binding(
                    get: { model.problem.ticket(merged)?.id ?? "" }, set: { model.problem.ticketId = $0 })) {
                    ForEach(merged) { Text($0.name).tag($0.id) }
                }
                .labelsHidden()
                .fixedSize()
            }
            TextField("What's wrong, in a line", text: $model.problem.title)
                .textFieldStyle(.roundedBorder)
                .accessibilityLabel("What's wrong")
            BorderedEditor(text: $model.problem.details, placeholder: "How to see it, and what should happen instead")
                .accessibilityLabel("Details of the problem")
            HStack(alignment: .firstTextBaseline) {
                Button("Queue a fix") { Task { await model.reportProblem() } }
                    .disabled(model.reportingProblem || !model.problem.isReady)
                if let result = model.problemResult { Text(result).foregroundStyle(.secondary) }
                if let error = model.problemError { Text(error).foregroundStyle(.red).textSelection(.enabled) }
            }
            .font(.caption)
        }
    }
}

private struct FactoryCriteria: View {
    let run: FactoryRun

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let passed = run.gateALabel { Text(passed) }
            if let passed = run.gateBLabel { Text(passed) }
            Text(run.criteriaHeading).foregroundStyle(.secondary)
            ForEach(run.criteriaGroups.filter { !$0.criteria.isEmpty }, id: \.start) { group in
                if let name = group.name { Text(name).fontWeight(.medium) }
                ForEach(Array(group.criteria.enumerated()), id: \.offset) { i, criterion in
                    HStack(alignment: .firstTextBaseline, spacing: 6) {
                        Text("\(group.start + i).").foregroundStyle(.secondary)
                        Text(criterion).textSelection(.enabled)
                    }
                }
            }
            if let notes = run.refineNotes, !notes.isEmpty {
                (Text("The planner's notes: ").foregroundStyle(.secondary) + Text(notes)).textSelection(.enabled)
            }
            if !run.checksAfterMerge.isEmpty {
                Text("What the planner says to check once everything has merged:").foregroundStyle(.secondary)
                ForEach(Array(run.checksAfterMerge.enumerated()), id: \.offset) { _, check in
                    FactoryBullet(lead: nil, text: check)
                }
            }
        }
        .font(.callout)
        .headsDownCard()
    }
}

private struct FactorySteps: View {
    let steps: [FactoryStep]
    let app: AppModel

    var body: some View {
        if !steps.isEmpty {
            VStack(alignment: .leading, spacing: 4) {
                Text("Steps").font(.headline)
                ForEach(steps) { step in
                    HStack(alignment: .firstTextBaseline, spacing: 8) {
                        line(step).textSelection(.enabled)
                        if let id = step.workspaceId {
                            Button("Open workspace") { app.openWorkspace(id: id) }.buttonStyle(.link)
                        }
                    }
                }
                .font(.callout)
            }
        }
    }

    private func line(_ step: FactoryStep) -> Text {
        Text(step.title).fontWeight(.medium) + Text(" \(step.statusLabel)")
            + Text(verbatim: (step.reported.map { " (\($0))" } ?? "") + (step.summaryLine.map { ": \($0)" } ?? ""))
                .foregroundStyle(.secondary)
    }
}

/// A reviewer asking for a person: the ask is the app's and only the reason
/// is the model's, so only the reason carries the label.
private struct FactoryNeedsHuman: View {
    let who: String
    let reason: String?

    var body: some View {
        (Text("The \(who) wants a person to look").foregroundStyle(.orange)
            + Text(reason.map { _ in " — the \(who)'s words: " } ?? "").foregroundStyle(.secondary)
            + Text(reason ?? "").foregroundStyle(.orange))
            .textSelection(.enabled)
    }
}

private struct FactoryBullet: View {
    let lead: String?
    let text: String

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 6) {
            Text("•").foregroundStyle(.secondary)
            (Text(verbatim: lead.map { "\($0) " } ?? "").foregroundStyle(.secondary) + Text(showInvisible(text))).textSelection(.enabled)
        }
    }
}

/// What the criteria checker said each round. Failed attempts show only that
/// they failed: the run's error text stays on the agent run.
private struct FactoryCriteriaReviews: View {
    let reviews: [CriteriaReview]

    var body: some View {
        ForEach(reviews) { review in
            VStack(alignment: .leading, spacing: 4) {
                Text(verbatim: "\(review.title), round \(review.round)").fontWeight(.medium) + Text(": \(review.outcome)")
                    + Text(review.checkoutDirty == true ? " (the planner's checkout had uncommitted changes)" : "")
                        .foregroundStyle(.orange)
                if review.needsHuman == true { FactoryNeedsHuman(who: "checker", reason: review.needsHumanReason) }
                if let evidence = review.evidence, !evidence.isEmpty {
                    Text(review.evidenceHeading).foregroundStyle(.secondary)
                    ForEach(evidence, id: \.n) { FactoryBullet(lead: nil, text: review.line($0)) }
                }
                ForEach(Array((review.problems ?? []).enumerated()), id: \.offset) { _, problem in
                    FactoryBullet(lead: review.lead(problem), text: problem.detail)
                }
            }
            .font(.callout)
        }
    }
}

/// What the PR reviewer said each time. `offset` is how many of the page's
/// criteria come before the reviewed ticket's.
private struct FactoryPrReviews: View {
    let reviews: [FactoryPrReview]
    let offset: Int

    var body: some View {
        ForEach(reviews) { review in
            VStack(alignment: .leading, spacing: 4) {
                Text("PR review of #\(String(review.prNumber)), round \(review.round)").fontWeight(.medium)
                    + Text(verbatim: ": \(review.outcome)" + (review.costText.map { " · \($0)" } ?? ""))
                    + Text(review.diffTruncated == true ? " (Diff cut short)" : "").foregroundStyle(.orange)
                if let flag = review.appFlag { Text(flag).foregroundStyle(.orange) }
                ForEach(review.ledgerNotes ?? [], id: \.self) {
                    Text(verbatim: $0).foregroundStyle(.orange).textSelection(.enabled)
                }
                if review.needsHuman == true { FactoryNeedsHuman(who: "reviewer", reason: review.needsHumanReason) }
                if let results = review.criteriaResults, !results.isEmpty {
                    Text("The reviewer's evidence, criterion by criterion:").foregroundStyle(.secondary)
                    ForEach(results, id: \.n) {
                        FactoryBullet(lead: nil, text: criterionLine($0.n + offset, met: $0.met, evidence: $0.evidence))
                    }
                }
                ForEach(Array((review.findings ?? []).enumerated()), id: \.offset) { _, finding in
                    FactoryBullet(lead: finding.lead(offset: offset), text: finding.detail)
                }
                FactoryFoldedList(title: review.minorExtrasTitle, items: review.minorExtras)
                FactoryFoldedList(title: review.askedForTitle, items: review.askedFor(offset: offset))
                if let note = review.commentsNote {
                    Text(verbatim: note).foregroundStyle(.secondary).textSelection(.enabled)
                }
            }
            .font(.callout)
        }
    }
}

/// A list that starts closed, and isn't there when it is empty.
private struct FactoryFoldedList: View {
    let title: String
    let items: [String]

    var body: some View {
        if !items.isEmpty {
            DisclosureGroup {
                VStack(alignment: .leading, spacing: 4) {
                    ForEach(Array(items.enumerated()), id: \.offset) { _, item in FactoryBullet(lead: nil, text: item) }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
            } label: {
                Text(title).foregroundStyle(.secondary)
            }
        }
    }
}

private struct FactoryMetrics: View {
    let metrics: FactoryRunMetrics

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("Metrics").font(.headline)
            Grid(alignment: .leadingFirstTextBaseline, horizontalSpacing: 14, verticalSpacing: 3) {
                ForEach(metrics.rows(), id: \.label) { row in
                    GridRow {
                        Text(row.label).foregroundStyle(.secondary)
                        Text(row.value).textSelection(.enabled)
                    }
                }
            }
            Text(metrics.footnote).foregroundStyle(.secondary)
        }
        .font(.caption)
    }
}

private struct FactoryTimeline: View {
    let entries: [FactoryTimelineEntry]

    var body: some View {
        if !entries.isEmpty {
            VStack(alignment: .leading, spacing: 4) {
                Text("Timeline").font(.headline)
                ForEach(entries) { entry in
                    (Text("\(relativeTime(entry.at)) ").foregroundStyle(.secondary) + Text(entry.text)
                        + Text(verbatim: entry.detail.map { ": \($0)" } ?? "").foregroundStyle(.secondary)
                        + Text(entry.undelivered ? " (not delivered yet)" : "").foregroundStyle(.orange))
                        .textSelection(.enabled)
                }
                .font(.callout)
            }
        }
    }
}

private struct FactoryTag: View {
    let text: String
    let tint: Color

    init(_ text: String, tint: Color = .secondary) {
        self.text = text
        self.tint = tint
    }

    var body: some View {
        Text(text)
            .foregroundStyle(tint)
            .padding(.horizontal, 6)
            .background(tint.opacity(0.15), in: Capsule())
    }
}

private struct FactoryIsolationTag: View {
    let mode: String

    var body: some View {
        FactoryTag("Builder: \(mode)").help("How the builder was isolated from your credentials")
    }
}

private struct FactoryReviewedAt: View {
    let sha: String

    var body: some View {
        Text("Reviewed at \(sha.prefix(7))").foregroundStyle(.secondary)
    }
}
