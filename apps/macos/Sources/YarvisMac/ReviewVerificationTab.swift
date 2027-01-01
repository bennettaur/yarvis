import SwiftUI
import YarvisClient

/// One PR's verification tab state beyond the checklist `ReviewPrModel`
/// holds: CI evidence, the stack above, mutation testing, the run choices and
/// what has been posted. Kept per PR across tab switches.
@MainActor @Observable
final class ReviewVerificationModel: ReviewTabModel {
    private let client: YarvisClient
    let workspaceId: String
    let prId: String
    let ref: PrRef

    private(set) var runConfig: VerificationRunConfig?
    /// Empty means the Settings choice.
    var harness = ""
    var model = ""
    var effort = ""
    /// The sections the reviewer ticked; nil follows the suggestions.
    var picked: [String]?
    /// Nil until typed; the checklist's last tickets show until then.
    var tickets: String?
    private(set) var starting = false
    var startError: String?
    var rowErrors: [String: String] = [:]
    private(set) var kept = KeptChecks()

    private(set) var startingClaimTests = false
    /// The run being stopped, which takes a moment to end.
    private(set) var stoppingClaimTests: String?
    private(set) var claimTestsFailure: ClaimTests.StartFailure?
    /// Why a run couldn't be stopped, by its id.
    private(set) var stopClaimTestsErrors: [String: String] = [:]

    /// Suggestions ticked to send to a session.
    private(set) var tickedPrevention: Set<String> = []
    private(set) var startingPrevention = false
    /// Why a session couldn't be started, and the suggestions it was for.
    private(set) var preventionFailure: (ids: [String], message: String)?
    private(set) var dismissingPrevention: Set<String> = []
    private(set) var dismissErrors: [String: String] = [:]

    private(set) var evidence: VerificationEvidence?
    private(set) var evidenceLoading = false
    private(set) var evidenceError: String?
    private(set) var upstack: VerificationUpstack?
    /// Side reads that failed, by what they read: without them the harness
    /// picker, the upstack note, the add-to-workspace buttons or the saved
    /// answers would just be missing.
    private(set) var sideErrors: [SideRead: String] = [:]

    enum SideRead: String, CaseIterable {
        case harnesses = "the harnesses"
        case upstack = "the PRs stacked on this one"
        case linked = "the workspace on this PR's branch"
        case feedback = "what you said about the report"
    }
    private(set) var mutation: MutationTestingState?
    private(set) var mutationError: String?
    private(set) var decisionChecks: DecisionChecksState?
    private(set) var decisionChecksError: String?
    /// Why the last start or cancel failed.
    private(set) var decisionChecksActionError: String?
    private(set) var startingDecisionChecks = false
    /// The Yarvis workspace on this PR's branch, which findings can be added to.
    private(set) var linked: WorkspaceForPr?
    private(set) var posts: [String: ReviewPostState] = [:]
    /// What the reviewer said about the report's items.
    private(set) var feedback: [ReportFeedback] = []

    /// The decision panel's submit in flight.
    private(set) var deciding = false
    private(set) var decisionError: String?
    private(set) var decisionDone: String?
    /// Comments a failed "request changes" already posted, and the head they were posted at.
    private(set) var requestPosted: (head: String, ids: Set<String>) = ("", [])
    private var tasks: [String: Task<Void, Never>] = [:]

    init(client: YarvisClient, workspaceId: String, prId: String, ref: PrRef) {
        self.client = client
        self.workspaceId = workspaceId
        self.prId = prId
        self.ref = ref
    }

    private func run(_ key: String, _ work: @escaping @MainActor () async -> Void) {
        tasks[key]?.cancel()
        tasks[key] = Task { await work() }
    }

    func loadOnce() {
        // Read on every visit, since Settings may have changed the harnesses since.
        run("config") { [self] in
            do {
                let next = try await client.verificationRunConfig()
                runConfig = next
                sideErrors[.harnesses] = nil
                if !harness.isEmpty && !next.harnesses.contains(where: { $0.id == harness }) { harness = "" }
            } catch {
                if !Task.isCancelled { sideErrors[.harnesses] = error.localizedDescription }
            }
        }
        if evidence == nil && !evidenceLoading { loadEvidence() }
        if upstack == nil {
            run("upstack") { [self] in
                do {
                    upstack = try await client.verificationUpstack(workspaceId: workspaceId, prId: prId)
                    sideErrors[.upstack] = nil
                } catch {
                    if !Task.isCancelled { sideErrors[.upstack] = error.localizedDescription }
                }
            }
        }
        if linked == nil {
            run("linked") { [self] in
                do {
                    linked = try await client.workspaceForPr(ref)
                    sideErrors[.linked] = nil
                } catch {
                    if !Task.isCancelled { sideErrors[.linked] = error.localizedDescription }
                }
            }
        }
        loadFeedback()
        loadMutation()
    }

    private func loadFeedback() {
        run("feedback") { [self] in
            do {
                feedback = try await client.verificationFeedback(workspaceId: workspaceId, prId: prId)
                sideErrors[.feedback] = nil
            } catch {
                if !Task.isCancelled { sideErrors[.feedback] = error.localizedDescription }
            }
        }
    }

    /// Saves each in turn, stopping at the first that fails.
    func saveFeedback(_ inputs: [FeedbackInput], _ pr: ReviewPrModel) async throws {
        defer { reloadAfterFeedback(inputs, pr) }
        for input in inputs { try await save(input) }
    }

    /// What the reviewer did is worth keeping, but failing to keep it mustn't undo the action.
    private func record(_ inputs: [FeedbackInput], _ pr: ReviewPrModel) async {
        guard !inputs.isEmpty else { return }
        for input in inputs { try? await save(input) }
        reloadAfterFeedback(inputs, pr)
    }

    private func save(_ input: FeedbackInput) async throws {
        let saved = try await client.saveVerificationFeedback(workspaceId: workspaceId, prId: prId, input)
        feedback = feedback.filter { $0.id != saved.id } + [saved]
    }

    /// The server decides what folds, so what was read from it is read again.
    private func reloadAfterFeedback(_ inputs: [FeedbackInput], _ pr: ReviewPrModel) {
        // Read after the save, since a read already running may miss it.
        loadFeedback()
        if inputs.contains(where: \.changesWhatFolds) {
            pr.loadChecklist(force: true)
            pr.loadDrafts(force: true)
        }
    }

    func ask(_ request: AskAboutLines, _ pr: ReviewPrModel, record input: FeedbackInput?) async throws -> String {
        let insight = try await client.askAboutLines(ref, request)
        // So the diff tabs show it beside the code.
        pr.loadInsights(force: true)
        Task { await record([input].compactMap { $0 }, pr) }
        return insight.answer
    }

    func stop() {
        for task in tasks.values { task.cancel() }
        tasks = [:]
        startingDecisionChecks = false
        evidenceLoading = false
        starting = false
        deciding = false
        startingClaimTests = false
        stoppingClaimTests = nil
        startingPrevention = false
        dismissingPrevention = []
    }

    func loadEvidence() {
        evidenceLoading = true
        run("evidence") { [self] in
            do {
                evidence = try await client.verificationEvidence(workspaceId: workspaceId, prId: prId)
                evidenceError = nil
            } catch {
                evidenceError = error.localizedDescription
            }
            evidenceLoading = false
        }
    }

    func loadMutation() {
        run("mutation") { [self] in
            do {
                mutation = try await client.mutationTesting(workspaceId: workspaceId, prId: prId)
                mutationError = nil
            } catch {
                if !Task.isCancelled { mutationError = error.localizedDescription }
            }
        }
    }

    /// A start refused before may be allowed after the setup or checkout changed.
    func claimTestsMayRunChanged() {
        claimTestsFailure = nil
        loadMutation()
    }

    func loadDecisionChecks() {
        run("decision-checks") { [self] in
            do {
                decisionChecks = try await client.decisionChecks(workspaceId: workspaceId, prId: prId)
                decisionChecksError = nil
            } catch {
                if !Task.isCancelled { decisionChecksError = error.localizedDescription }
            }
        }
    }

    func startDecisionChecks() {
        startingDecisionChecks = true
        decisionChecksActionError = nil
        run("start-decision-checks") { [self] in
            do {
                try await client.startDecisionChecks(workspaceId: workspaceId, prId: prId)
            } catch {
                if !Task.isCancelled { decisionChecksActionError = error.localizedDescription }
            }
            startingDecisionChecks = false
            loadDecisionChecks()
        }
    }

    func cancelDecisionChecks(runId: String) {
        decisionChecksActionError = nil
        run("cancel-decision-checks") { [self] in
            do {
                try await client.cancelAgentRun(id: runId)
            } catch {
                if !Task.isCancelled { decisionChecksActionError = error.localizedDescription }
            }
            loadDecisionChecks()
        }
    }

    /// `fresh` runs a check even where nothing it read has changed.
    func start(_ sections: [String], fresh: Bool, checklist: VerificationChecklist?, pr: ReviewPrModel) {
        guard !sections.isEmpty else { return }
        starting = true
        startError = nil
        kept = KeptChecks()
        for s in sections { rowErrors[s] = nil }
        let request = verificationRunRequest(typedTickets: tickets, savedTickets: checklist?.namedTickets ?? [],
                                             model: model, effort: effort, harness: harness)
        run("start") { [self] in
            do {
                let started = try await client.startVerification(
                    workspaceId: workspaceId, prId: prId, sections: sections, namedTickets: request.namedTickets,
                    choice: request.choice, harness: request.harness, fresh: fresh)
                kept = KeptChecks(headSha: checklist?.headSha, started: started.runs)
                for f in started.failed { rowErrors[f.section] = f.error }
                picked = pickedAfterStart(picked, started: Set(started.runs.map(\.section)))
            } catch {
                startError = error.localizedDescription
            }
            starting = false
            pr.loadChecklist(force: true)
        }
    }

    func startClaimTests(_ tests: ClaimTests, confirmRunTests: Bool, pr: ReviewPrModel) {
        guard !startingClaimTests else { return }
        startingClaimTests = true
        claimTestsFailure = nil
        run("claim-tests") { [self] in
            do {
                try await client.startClaimProof(workspaceId: workspaceId, prId: prId, headSha: tests.headSha,
                                                 claimsRunId: tests.claimsRunId, confirmRunTests: confirmRunTests)
            } catch {
                if !Task.isCancelled { claimTestsFailure = .init(tests, message: error.localizedDescription) }
                // It may have been refused because what the tests need changed since it was read.
                loadMutation()
            }
            startingClaimTests = false
            pr.loadChecklist(force: true)
        }
    }

    func stopClaimTests(runId: String, pr: ReviewPrModel) {
        stoppingClaimTests = runId
        stopClaimTestsErrors[runId] = nil
        run("stop-claim-tests") { [self] in
            do {
                try await client.cancelClaimProof(workspaceId: workspaceId, prId: prId)
            } catch {
                stoppingClaimTests = nil
                if !Task.isCancelled { stopClaimTestsErrors[runId] = error.localizedDescription }
            }
            pr.loadChecklist(force: true)
        }
    }

    func togglePrevention(_ id: String) {
        preventionFailure = nil
        tickedPrevention.formSymmetricDifference([id])
    }

    func dismissPrevention(_ id: String, pr: ReviewPrModel) {
        dismissingPrevention.insert(id)
        dismissErrors[id] = nil
        run("dismiss:\(id)") { [self] in
            do {
                try await client.dismissPreventionSuggestion(id: id)
            } catch {
                if !Task.isCancelled { dismissErrors[id] = error.localizedDescription }
            }
            dismissingPrevention.remove(id)
            pr.loadChecklist(force: true)
        }
    }

    func startPrevention(_ ids: [String], pr: ReviewPrModel) {
        guard !startingPrevention else { return }
        startingPrevention = true
        preventionFailure = nil
        run("start-prevention") { [self] in
            do {
                try await client.startPreventionSession(workspaceId: workspaceId, prId: prId, suggestionIds: ids)
            } catch {
                if !Task.isCancelled { preventionFailure = (ids, error.localizedDescription) }
            }
            startingPrevention = false
            // A start that failed may still have opened the workspace.
            pr.loadChecklist(force: true)
        }
    }

    func cancel(runId: String, section: String, pr: ReviewPrModel) {
        run("cancel:\(section)") { [self] in
            do {
                try await client.cancelAgentRun(id: runId)
            } catch {
                rowErrors[section] = error.localizedDescription
            }
            pr.loadChecklist(force: true)
        }
    }

    func postToPr(key: String, path: String, line: Int, body: String, _ pr: ReviewPrModel, record input: FeedbackInput?) {
        if let refusal = pr.reviewRefusal {
            posts[key] = .failed(refusal)
            return
        }
        posts[key] = .posting
        let (client, ref, seen) = (client, ref, pr.pr.seen)
        run("post:\(key)") { [self] in
            do {
                let result = try await client.postPrComment(ref, NewPrComment(path: path, line: line, body: body), seen: seen)
                posts[key] = .postedToPr(onFile: result.placement == .file)
                pr.loadDetail(force: true)
                pr.invalidateLastReview()
                await record([input].compactMap { $0 }, pr)
            } catch {
                posts[key] = .failed(error.localizedDescription)
            }
        }
    }

    func addToWorkspace(key: String, path: String, line: Int, body: String, _ pr: ReviewPrModel, record input: FeedbackInput?) {
        guard let linked else { return }
        posts[key] = .posting
        run("add:\(key)") { [self] in
            do {
                _ = try await client.addFindingToWorkspace(workspaceId: linked.id, workspaceRepoId: linked.workspaceRepoId,
                                                           path: path, line: line, body: body)
                posts[key] = .added
                await record([input].compactMap { $0 }, pr)
            } catch {
                posts[key] = .failed(error.localizedDescription)
            }
        }
    }

    func clearDecisionMessages() {
        decisionError = nil
        decisionDone = nil
    }

    /// The PR's threads, its vote in a stack and the last-review mark change with what was sent.
    private func refreshAfterDecision(_ pr: ReviewPrModel) {
        pr.loadDetail(force: true)
        pr.loadStack(force: true)
        pr.invalidateLastReview()
    }

    func approve(_ body: String, pr: ReviewPrModel, done: @escaping @MainActor () -> Void) {
        guard !deciding else { return }
        clearDecisionMessages()
        if let refusal = pr.reviewRefusal {
            decisionError = refusal
            return
        }
        deciding = true
        let (seen, text) = (pr.pr.seen, body.trimmingCharacters(in: .whitespacesAndNewlines))
        run("decide") { [self] in
            do {
                try await client.applyReviewAction(ref, .approve, body: text.isEmpty ? nil : text, seen: seen)
                refreshAfterDecision(pr)
                decisionDone = "Approved."
                done()
            } catch {
                decisionError = error.localizedDescription
            }
            deciding = false
        }
    }

    /// Posts the drafts with lines, then the verdict; a retry at the same head skips what went up.
    func requestChanges(_ chosen: [DraftComment], summary: String, pr: ReviewPrModel,
                        done: @escaping @MainActor () -> Void) {
        guard !deciding else { return }
        clearDecisionMessages()
        if let refusal = pr.reviewRefusal {
            decisionError = refusal
            return
        }
        deciding = true
        let head = pr.pr.headSha ?? ""
        let already = postedIds(head: head)
        let seen = pr.pr.seen
        // The runs the drafts came from; a check that finishes meanwhile would be a newer one.
        let items = pr.checklist.value?.items ?? []
        run("decide") { [self] in
            let outcome = await sendChangesRequest(client: client, ref: ref, chosen: chosen, summary: summary,
                                                            seen: seen, posted: already)
            requestPosted = (head, outcome.posted)
            if let error = outcome.error {
                decisionError = error
            } else {
                decisionDone = "Changes requested."
                done()
            }
            // Whatever went up shows on the PR, even when the rest didn't.
            refreshAfterDecision(pr)
            deciding = false
            // Its own task, so another decision doesn't cancel it.
            Task { await record(postedFeedback(outcome.landed, items: items), pr) }
        }
    }

    /// The drafts already posted at `head`; after a push, nothing posted at the old one counts.
    func postedIds(head: String) -> Set<String> {
        requestPosted.head == head ? requestPosted.ids : []
    }
}

/// The review page, with the checklist that runs each check folded into it and
/// the decision bar pinned below.
struct ReviewVerificationTab: View {
    let context: ReviewTabContext
    @State private var postingReport = false

    private var pr: ReviewPrModel { context.pr }

    private var model: ReviewVerificationModel {
        let pr = context.pr
        return context.workspace.tabModels.get(pr.prId) {
            ReviewVerificationModel(client: context.client, workspaceId: pr.workspaceId, prId: pr.prId, ref: pr.ref)
        }
    }

    var body: some View {
        let model = model
        let checklist = pr.checklist.value
        // Between the last check and the second opinion nothing runs, though more is to come.
        let anyRunning = checklist?.secondOpinionPending == true
            || checklist?.claimProof?.status == "running"
            || checklist?.items.contains { $0.latest?.status == "running" } ?? false
        let mutationRunning = model.mutation?.run?.status == "running"
        let inputs = checklist.map { decisionInputs(checklist: $0, evidence: model.evidence, upstack: model.upstack) }
        let page: ReviewPage? = checklist.map { self.page(model, $0, inputs) }
        GeometryReader { pane in
            VStack(spacing: 0) {
                ScrollViewReader { scroller in
                    ScrollView {
                        VStack(alignment: .leading, spacing: 14) {
                            if let checklist, let page {
                                content(model, checklist, page, inputs) { scroller.scrollTo($0, anchor: .top) }
                            } else if let error = pr.checklist.error {
                                ReviewErrorText(error)
                            } else {
                                ReviewWaiting("Loading the verification checklist…")
                            }
                            ReviewDecisionChecks(model: model, pr: pr, links: ReviewLinks(context: context))
                        }
                        .padding(16)
                        .frame(maxWidth: 900, alignment: .leading)
                        .frame(maxWidth: .infinity)
                    }
                }
                if let checklist, let page {
                    Divider()
                    // Capped by the pane, so an open form never covers the whole report.
                    ReviewDecisionPanel(context: context, model: model, page: page, report: checklist.report,
                                        evidence: inputs?.evidence, maxHeight: pane.size.height * 0.6)
                }
            }
        }
        .sheet(isPresented: $postingReport) { ReviewReportCommentSheet(client: context.client, pr: pr) }
        .onAppear {
            pr.loadChecklist()
            pr.loadViewed()
            pr.loadChangedFiles()
            pr.loadTree()
            pr.loadDetail()
            model.loadOnce()
        }
        // Whether the claims' tests may run depends on the setup and the checkout.
        .onChange(of: "\(context.setupKey):\(pr.pr.status):\(pr.pr.worktreeStatus)") { model.claimTestsMayRunChanged() }
        .recordsViewed(context, runIds: shownVerificationRuns(checklist?.items ?? []))
        .onChange(of: draftsKey(headSha: pr.pr.headSha, checklist: pr.checklist.value), initial: true) { pr.loadDrafts() }
        .onChange(of: claimsResultKey(pr.checklist.value), initial: true) { model.loadDecisionChecks() }
        .reviewPoll(context, while: anyRunning) { pr.loadChecklist(force: true) }
        .reviewPoll(context, while: mutationRunning) { model.loadMutation() }
        .reviewPoll(context, while: model.decisionChecks?.run?.status == "running") { model.loadDecisionChecks() }
    }

    private func page(_ model: ReviewVerificationModel, _ checklist: VerificationChecklist,
                      _ inputs: DecisionInputs?) -> ReviewPage {
        let (said, items) = (model.feedback, checklist.items)
        return reviewPage(ReviewPageInput(
            report: checklist.report, evidence: inputs?.evidence,
            evidenceNote: evidenceNote(model.evidence, error: model.evidenceError, headSha: checklist.headSha),
            items: checklist.items,
            defaultSections: checklist.defaultSections ?? VerificationSections.defaults, headSha: checklist.headSha,
            mutation: model.mutation?.run, upstack: inputs?.upstack, prevention: checklist.prevention ?? [],
            isRejected: { isRejected($0, feedback: said, items: items) }))
    }

    @ViewBuilder private func content(_ model: ReviewVerificationModel, _ checklist: VerificationChecklist, _ page: ReviewPage,
                                      _ inputs: DecisionInputs?, scroll: @escaping (ReviewPagePlace) -> Void) -> some View {
        let ctx = ReviewReportContext(context: context, model: model, items: checklist.items, upstack: inputs?.upstack)
        if let error = pr.checklist.error { ReviewErrorText(error) }
        ForEach([ReviewVerificationModel.SideRead.upstack, .linked, .feedback], id: \.self) { sideError(model, $0) }
        ReviewReportView(page: page, report: checklist.report, claimTests: ClaimTests(checklist),
                         preventionUnlimitedTools: checklist.preventionUnlimitedTools == true, ctx: ctx, scroll: scroll) {
            Button {
                copyReport(checklist, assessment: page.assessment, evidence: inputs?.evidence, mutation: model.mutation?.run)
            } label: {
                Image(systemName: "doc.on.doc")
            }
            .buttonStyle(.borderless)
            .help("Copy the whole report as Markdown, to paste into Claude")
            .accessibilityLabel("Copy the whole report as Markdown")
            if checklist.report != nil {
                Button("Post parts to PR…") { postingReport = true }
                    .controlSize(.small)
                    .help("Pick parts of the report to post to the PR as one comment")
            }
        } checks: {
            checks(model, checklist, page, ctx)
        }
    }

    @ViewBuilder private func sideError(_ model: ReviewVerificationModel, _ read: ReviewVerificationModel.SideRead) -> some View {
        if let error = model.sideErrors[read] { ReviewErrorText("Couldn't read \(read.rawValue): \(error)") }
    }

    // MARK: Checks

    @ViewBuilder private func checks(_ model: ReviewVerificationModel, _ checklist: VerificationChecklist, _ page: ReviewPage,
                                     _ ctx: ReviewReportContext) -> some View {
        let picked = model.picked ?? suggestedSections(checklist.items, defaults: checklist.defaultSections)
        runControls(model, checklist, picked: picked)
        sideError(model, .harnesses)
        if let error = model.startError { ReviewErrorText(error) }
        let kept = model.kept.sections(at: checklist.headSha)
        if !kept.isEmpty {
            HStack(spacing: 6) {
                Text(KeptChecks.text(kept.count)).foregroundStyle(.secondary)
                Button("Run anyway") { model.start(kept, fresh: true, checklist: checklist, pr: pr) }
                    .buttonStyle(.link)
                    .disabled(model.starting || !pr.pr.checkoutReady)
            }
            .font(.caption)
        }
        Text("Each check is an agent that reads every changed file's diff. Run the ones you want; each runs on its own, and the page shows each check's newest result. Beside them is what CI, code scanners and bots already reported on the PR.")
            .font(.caption).foregroundStyle(.secondary)
        HStack(spacing: 6) {
            if model.evidenceLoading && model.evidence == nil { Text("Reading CI checks and scanner results…").foregroundStyle(.secondary) }
            Spacer()
            Button(model.evidenceLoading ? "Re-reading CI results…" : "Re-read CI results") { model.loadEvidence() }
                .buttonStyle(.link)
                .disabled(model.evidenceLoading)
        }
        .font(.caption)
        ForEach(checklist.themes, id: \.self) { theme in
            let rows = checklist.items.filter { $0.theme == theme.id }
            let evidenceRows = (model.evidence?.items ?? []).filter { $0.theme == theme.id }
            if !rows.isEmpty || !evidenceRows.isEmpty {
                VStack(alignment: .leading, spacing: 4) {
                    ReviewSectionTitle(theme.label)
                    ForEach(rows, id: \.section) { checklistRow(model, checklist, $0, picked: picked) }
                    if theme.id == "correctness" { mutationRow(model, page, ctx) }
                    ForEach(evidenceRows, id: \.id) { ReviewEvidenceRow(item: $0, ctx: ctx) }
                }
            }
        }
        if let cost = checklist.preventionCostUsd {
            Text("Looking for ways to stop problems recurring: \(reportMoney(cost))").font(.caption).foregroundStyle(.secondary)
        }
        ticketsField(model, checklist)
        if let size = checklist.size {
            FileNoticesView(notices: fileNotices(binary: size.binary, truncated: size.truncated, skimmed: size.skimmed))
        }
    }

    private func runControls(_ model: ReviewVerificationModel, _ checklist: VerificationChecklist, picked: [String]) -> some View {
        HStack(spacing: 8) {
            if let config = model.runConfig, config.harnesses.count > 1 {
                Picker("Harness", selection: Bindable(model).harness) {
                    Text(config.harness.flatMap { id in config.harnesses.first { $0.id == id }?.name } ?? "Settings harness").tag("")
                    ForEach(config.harnesses, id: \.id) { Text($0.name).tag($0.id) }
                }
                .labelsHidden()
                .fixedSize()
                .help("Run the checks you start with another Claude Code, OpenCode or Pi harness than the one set in Settings. The second opinion keeps its own.")
            }
            Picker("Model", selection: Bindable(model).model) {
                Text("Each check's model").tag("")
                ForEach(["sonnet", "opus", "haiku"], id: \.self) { Text("Claude \($0.capitalized)").tag($0) }
            }
            .labelsHidden()
            .fixedSize()
            .help("Run the checks you start on one model instead of each check's own, set in Settings. The second opinion keeps its own.")
            Picker("Effort", selection: Bindable(model).effort) {
                Text("Each check's effort").tag("")
                ForEach(["low", "medium", "high", "xhigh", "max"], id: \.self) { Text("\($0) effort").tag($0) }
            }
            .labelsHidden()
            .fixedSize()
            .help("Run the checks you start at one effort instead of each check's own, set in Settings. The second opinion keeps its own.")
            Button(model.starting ? "Starting…" : "Run picked (\(picked.count))") {
                model.start(picked, fresh: false, checklist: checklist, pr: pr)
            }
            .disabled(model.starting || !pr.pr.checkoutReady || picked.isEmpty)
            .help(!pr.pr.checkoutReady ? "Waiting for the checkout" : picked.isEmpty ? "Pick at least one check" : "")
        }
    }

    private func copyReport(_ checklist: VerificationChecklist, assessment: ReviewAssessment, evidence: [EvidenceItem]?,
                            mutation: MutationRun?) {
        let p = pr.pr
        let input = ReportExportInput(
            title: pr.detail.value?.title ?? p.title, url: p.ref.webURL?.absoluteString ?? "", author: p.author,
            headRef: p.headRef, baseRef: p.baseRef, headSha: p.headSha, report: checklist.report, items: checklist.items,
            assessment: assessment, evidence: evidence, mutation: mutation)
        copyToPasteboard(verificationReportMarkdown(input))
    }

    private func ticketsField(_ model: ReviewVerificationModel, _ checklist: VerificationChecklist) -> some View {
        HStack(spacing: 6) {
            Text("More tickets for the change map and claims").font(.caption)
                .help("Issues the PR closes, its linked work items, and Jira keys in its title or branch are read anyway.")
            TextField("ABC-123, #45 or a ticket link", text: Binding(
                get: { model.tickets ?? checklist.namedTickets.joined(separator: ", ") },
                set: { model.tickets = $0 }))
                .textFieldStyle(.roundedBorder)
                .font(.caption)
        }
    }

    // MARK: Rows

    private func checklistRow(_ model: ReviewVerificationModel, _ checklist: VerificationChecklist, _ item: ChecklistItem,
                              picked: [String]) -> some View {
        let latest = item.latest
        let running = latest?.status == "running"
        let runningHere = running && latest?.live == true
        let isPicked = picked.contains(item.section)
        let rerun = latest.flatMap { $0.id != item.result?.id ? $0 : nil }
        return VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 8) {
                Toggle(isOn: Binding(get: { isPicked }, set: { on in
                    var next = picked.filter { $0 != item.section }
                    if on { next.append(item.section) }
                    model.picked = next
                })) {
                    Text(item.label).help(item.description)
                }
                .disabled(running)
                if runningHere {
                    ProgressView().controlSize(.mini)
                    Text("Running").font(.caption).foregroundStyle(.secondary)
                } else if running {
                    Text("Running in another Yarvis instance").font(.caption).foregroundStyle(.secondary)
                } else if checklist.secondOpinionPending == true, item.section == "secondOpinion" {
                    Text("Starts when the checks finish").font(.caption).foregroundStyle(.secondary)
                } else {
                    if rerun?.status == "failed" { Chip(text: "Last run failed", color: .red, help: rerun?.error) }
                    if rerun?.status == "cancelled" { Chip(text: "Last run cancelled") }
                    if let report = checklist.report, item.result != nil,
                       let chip = resultVerdict(section: item.section, report: report) {
                        Chip(chip)
                    }
                    if item.result != nil, let why = checklist.report?.check(item.section)?.notNeeded {
                        Text(verbatim: why).font(.caption).foregroundStyle(.secondary)
                    }
                    if let result = item.result, !result.current {
                        Chip(text: result.storyOutdated == true ? "older description" : "older head (\(reportSha(result.headSha)))",
                             color: .orange)
                    }
                    if let commit = item.result?.reusedFrom {
                        Text("reused from \(reportSha(commit))").font(.caption).foregroundStyle(.secondary)
                            .help("Nothing this check read has changed since that commit")
                    }
                    if let cost = item.result?.costUsd { Text(reportMoney(cost)).font(.caption).foregroundStyle(.secondary) }
                    if item.result == nil && latest == nil { Text("Not run").font(.caption).foregroundStyle(.secondary) }
                }
                Spacer()
                if item.section == "flow", item.result != nil {
                    Button("Open") { context.openTab(ReviewTabSpec(kind: .diagram, prId: pr.prId)) }
                }
                if runningHere, let id = latest?.id {
                    Button("Cancel") { model.cancel(runId: id, section: item.section, pr: pr) }
                } else if !running {
                    Button(item.result?.reusedFrom != nil ? "Run anyway" : latest != nil ? "Re-run" : "Run") {
                        model.start([item.section], fresh: true, checklist: checklist, pr: pr)
                    }
                    .disabled(!pr.pr.checkoutReady || model.starting)
                }
            }
            .controlSize(.small)
            if let error = model.rowErrors[item.section] { ReviewErrorText(error) }
        }
    }

    private func mutationRow(_ model: ReviewVerificationModel, _ page: ReviewPage, _ ctx: ReviewReportContext) -> some View {
        let state = model.mutation
        let run = state?.run
        let chip = run.flatMap { $0.status == "running" ? nil : mutationChip($0) }
        // A result that is a problem above asks there.
        let isListedAbove = page.needsAnswer.contains { if case .mutation = $0.source { return true } else { return false } }
        return HStack(spacing: 8) {
            Text("Mutation testing")
                .help("Small deliberate bugs in the changed code, run against the PR's tests, to see whether the tests notice.")
                .padding(.leading, 20)
            if run?.status == "running" {
                ProgressView().controlSize(.mini)
                Text("Running (\(run?.phase ?? ""))").font(.caption).foregroundStyle(.secondary)
            }
            if let chip { Chip(chip) }
            if let run, !run.isCurrentHead { Chip(text: "older head (\(reportSha(run.headSha)))", color: .orange) }
            if run == nil, model.mutationError == nil {
                Text("Not run\(state?.blocked.map { ": \($0.reason)" } ?? "")").font(.caption).foregroundStyle(.secondary)
            }
            if let error = model.mutationError { ReviewErrorText(error) }
            if !isListedAbove, let target = mutationTarget(run) { ReviewItemActions(ctx: ctx, target: target, feedbackOnly: true) }
            Spacer()
            Button("Open") { context.openTab(ReviewTabSpec(kind: .mutation, prId: pr.prId)) }
        }
        .controlSize(.small)
    }
}

/// What another tool already reported: CI checks, code scanning or bot
/// comments. Their text was written by the tool, so it is plain text.
private struct ReviewEvidenceRow: View {
    let item: EvidenceItem
    let ctx: ReviewReportContext
    @State private var expanded = false

    var body: some View {
        let total = item.entries.count + item.hiddenEntries
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 8) {
                Text(item.label).help(item.description).padding(.leading, 20)
                Chip(ReportChip(item.summary, ReportTone(rawValue: item.tone) ?? .muted))
                Text("reported on the PR").font(.caption).foregroundStyle(.secondary)
                Spacer()
                if total > 0 {
                    Button(expanded ? "Hide" : "Show \(total)") { expanded.toggle() }.buttonStyle(.link).font(.caption)
                }
            }
            if let note = item.note { Text(note).font(.caption).foregroundStyle(.secondary).padding(.leading, 20) }
            if expanded {
                VStack(alignment: .leading, spacing: 6) {
                    ForEach(Array(item.entries.enumerated()), id: \.offset) { _, e in
                        VStack(alignment: .leading, spacing: 2) {
                            HStack(spacing: 6) {
                                Text(e.severity).font(.caption2).foregroundStyle(severityColor(e.severity))
                                // Check names already lead their titles; a scanner's name doesn't.
                                if !e.title.hasPrefix(e.source) {
                                    Text(e.source).font(.caption).foregroundStyle(.secondary)
                                }
                                Text(e.title).font(.caption.weight(.medium))
                                if let path = e.path {
                                    ReviewPathLink(path: path, line: e.line, canOpen: ctx.canOpen(path)) { ctx.open(path, e.line) }
                                }
                                if e.url != nil {
                                    Button("Open") { openExternal(e.url) }.buttonStyle(.link).font(.caption).help(e.url ?? "")
                                }
                            }
                            if !e.detail.isEmpty { Text(e.detail).font(.caption).foregroundStyle(.secondary) }
                        }
                        .textSelection(.enabled)
                    }
                    if item.hiddenEntries > 0 {
                        Text("\(item.hiddenEntries) more not shown; see the PR.").font(.caption).foregroundStyle(.secondary)
                    }
                }
                .padding(.leading, 28)
            }
        }
        .controlSize(.small)
    }

    private func severityColor(_ severity: String) -> Color {
        switch severity {
        case "high": return .red
        case "medium": return .orange
        default: return .secondary
        }
    }
}
