import SwiftUI
import YarvisClient

/// The Factory page: the form that queues a ticket, the requests waiting on
/// the user, and the board of runs by line and stage. Opening a run, or a
/// shaping run, shows its page.
struct FactoryView: View {
    @Bindable var model: FactoryModel

    var body: some View {
        if let id = model.openRunId {
            FactoryRunView(runId: id, factory: model).id(id)
        } else if let id = model.openShapingId {
            ShapingRunView(runId: id, factory: model).id(id)
        } else {
            FactoryBoardPage(model: model)
        }
    }
}

extension FactoryTone {
    var color: Color {
        switch self {
        case .waiting: return .secondary
        case .working: return .orange
        case .good: return .green
        case .bad: return .red
        case .over: return .secondary
        }
    }
}

struct FactoryPrLink: View {
    let url: String
    let number: Int?

    var body: some View {
        Button("PR #\(number.map(String.init) ?? "")") { openExternal(url) }
            .buttonStyle(.link)
    }
}

private struct FactoryBoardPage: View {
    @Bindable var model: FactoryModel
    @State private var outcomes: [String: FactoryCardOutcome] = [:]

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 20) {
                header
                ShapingSection(model: model)
                intro
                lineCounts
                FactoryQueueCard(model: model)
                if !model.requests.isEmpty {
                    // The next request takes the place of the one just answered, buttons included.
                    ArmedWhileUnchanged(shown: model.cardsShown(outcomes),
                                        delay: model.walk == nil ? approvalArmingDelay : popupArmingDelay) { armed in
                        FactoryRequestList(requests: model.shownRequests, factory: model, armed: armed, outcomes: $outcomes,
                                           walk: $model.walk, total: model.requests.count) {
                            await model.refresh()
                        }
                    }
                }
                ErrorLine(text: model.actionError)
                ErrorLine(text: model.surroundingsError)
                ErrorLine(text: model.loadError)
                if let runs = model.runs {
                    if runs.isEmpty {
                        Text("Nothing queued yet.").foregroundStyle(.secondary)
                    } else {
                        FactoryBoard(model: model, runs: runs)
                    }
                }
                FactoryStageTimes(lines: model.timing?.lines ?? [])
                FactoryFeedSkips(lines: model.fedLines, skips: model.skips)
            }
            .padding(24)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .task { await model.follow() }
    }

    private var header: some View {
        HStack(spacing: 12) {
            Text("Factory").font(.title2.bold())
            // Always laid out, so a refresh doesn't move the cards under the pointer.
            ProgressView().controlSize(.small).opacity(model.refreshing ? 1 : 0)
            Spacer()
            if let config = model.config {
                Text("Time limit (min)").foregroundStyle(.secondary)
                TextField("Time limit (min)", text: $model.timeLimit.text)
                    .labelsHidden()
                    .textFieldStyle(.roundedBorder)
                    .frame(width: 60)
                    .onSubmitOrBlur(model.timeLimit.text) { Task { await model.saveTimeLimit() } }
                Button(config.paused ? "Resume factory" : "Pause factory") { Task { await model.togglePaused() } }
                    .disabled(model.busy)
            }
        }
    }

    private var intro: some View {
        Text("Queue a GitHub issue, or describe work that has no issue, and the factory builds it: a planner writes acceptance criteria, your line approves them or asks you to, then a builder writes the code in a workspace of its own and opens a draft PR. A PR reviewer checks it against the criteria and sends fixes back, then a ship stream carries it. It stays a draft until you mark it ready and merge it, unless its line merges its own PRs."
            + (model.config?.paused == true ? " Paused: queued tickets wait until you resume." : ""))
            .foregroundStyle(.secondary)
            .fixedSize(horizontal: false, vertical: true)
            .frame(maxWidth: 900, alignment: .leading)
    }

    @ViewBuilder private var lineCounts: some View {
        if let summary = model.inFlight {
            FlowLayout(spacing: 14) {
                Text(summary.text).foregroundStyle(summary.isOver ? .orange : .primary)
                ForEach(summary.lines) { line in
                    Text(line.text).foregroundStyle(line.isOver ? .orange : .secondary)
                }
            }
            .font(.caption)
        } else if model.hasNoLines {
            Text("Add a factory line in Settings → Repositories → Factory lines before queueing. A line says which repos it builds in, with which harness, and how many at once.")
                .foregroundStyle(.orange)
        }
        if model.unreadableLines > 0 {
            Text("This version of the app can't read \(model.unreadableLines) of your factory lines.")
                .foregroundStyle(.orange)
        }
    }
}

/// The form that queues a ticket.
private struct FactoryQueueCard: View {
    @Bindable var model: FactoryModel

    var body: some View {
        let lines = model.lines ?? []
        let repos = model.form.repos(lines, model.repos)
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .bottom, spacing: 10) {
                field("Line") {
                    Picker("Line", selection: Binding(get: { model.form.line(lines)?.id ?? "" }, set: { model.form.lineId = $0 })) {
                        ForEach(lines) { Text($0.name).tag($0.id) }
                    }
                }
                field("Repo") {
                    Picker("Repo", selection: Binding(get: { model.form.repo(lines, model.repos)?.id ?? "" },
                                                      set: { model.form.repoId = $0 })) {
                        ForEach(repos) { Text($0.fullName).tag($0.id) }
                    }
                }
                field("Ticket") {
                    Picker("Ticket", selection: $model.form.kind) {
                        ForEach(FactoryQueueForm.Kind.allCases, id: \.self) { Text($0.label).tag($0) }
                    }
                }
                switch model.form.kind {
                case .issue:
                    field("Issue number") {
                        TextField("123", text: $model.form.number).frame(width: 100).onSubmit(queue)
                    }
                case .description:
                    field("Title") {
                        TextField("What to build", text: $model.form.title).frame(minWidth: 180).onSubmit(queue)
                    }
                }
                Button("Queue", action: queue)
                    .buttonStyle(.borderedProminent)
                    .disabled(!model.canQueue)
            }
            if model.form.kind == .description {
                field("Description") {
                    BorderedEditor(text: $model.form.description,
                                   placeholder: "What it should do, and how you'll know it works", minHeight: 96)
                }
                Text("On a repo that isn't private, the title and the plan written from it are public once the PR opens.")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
        .textFieldStyle(.roundedBorder)
        .headsDownCard()
        .frame(maxWidth: 900, alignment: .leading)
    }

    private func queue() {
        guard model.canQueue else { return }
        Task { await model.queue() }
    }

    private func field(_ label: String, @ViewBuilder _ content: () -> some View) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(label).font(.caption).foregroundStyle(.secondary)
            content().labelsHidden()
        }
    }
}

/// One swimlane per line, one column per stage, each run a card in its
/// stage's column saying what it waits on.
private struct FactoryBoard: View {
    let model: FactoryModel
    let runs: [FactoryRun]

    private static let columnWidth: CGFloat = 128

    var body: some View {
        let open = Dictionary(grouping: model.requests, by: \.runId)
        let slow = Dictionary(grouping: model.timing?.slow ?? [], by: \.runId)
        ScrollView(.horizontal) {
            VStack(alignment: .leading, spacing: 14) {
                columns { Text($0.label).font(.caption.weight(.medium)).foregroundStyle(.secondary) }
                    .padding(.horizontal, 8)
                ForEach(factoryLanes(runs, lines: model.lines ?? [])) { lane in
                    VStack(alignment: .leading, spacing: 4) {
                        Text(lane.name).font(.caption.weight(.semibold))
                        columns { column in
                            VStack(spacing: 6) {
                                ForEach(lane.runs.filter { $0.column == column }) { run in
                                    FactoryRunCard(model: model, run: run, open: open[run.id] ?? [], slow: slow[run.id] ?? [],
                                                   moves: factoryMoves(run, in: runs))
                                }
                            }
                        }
                        .padding(8)
                        .frame(minHeight: 48, alignment: .top)
                        .background(.quaternary.opacity(0.3), in: RoundedRectangle(cornerRadius: 8))
                    }
                    .accessibilityElement(children: .contain)
                    .accessibilityLabel("\(lane.name) line")
                }
            }
        }
    }

    private func columns(@ViewBuilder _ content: @escaping (FactoryColumn) -> some View) -> some View {
        HStack(alignment: .top, spacing: 8) {
            ForEach(FactoryColumn.allCases) { column in
                content(column).frame(width: Self.columnWidth, alignment: .topLeading)
            }
        }
    }
}

private struct FactoryRunCard: View {
    let model: FactoryModel
    let run: FactoryRun
    let open: [FactoryRequest]
    /// Where the run, or a ticket of it, is taking longer than usual.
    let slow: [FactorySlowStay]
    /// Set on a queued run, which moves within its priority.
    let moves: (up: Bool, down: Bool)?

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Button { model.openRunId = run.id } label: {
                VStack(alignment: .leading, spacing: 2) {
                    Text(run.ticketRef).foregroundStyle(.secondary)
                    Text(run.sourceTitle).lineLimit(2)
                    Text(run.waitingOn(open))
                        .fontWeight(open.isEmpty ? .regular : .medium)
                        .foregroundStyle(open.isEmpty ? run.status.tone.color : .orange)
                    ForEach(Array(slow.enumerated()), id: \.offset) { _, stay in
                        Text("Slower than usual: \(stay.note())").foregroundStyle(.orange)
                    }
                }
                .multilineTextAlignment(.leading)
                .frame(maxWidth: .infinity, alignment: .leading)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .help(run.sourceTitle)
            if run.hasManyTickets {
                Divider()
                ForEach(run.currentTickets) { ticket in
                    Text(verbatim: "\(ticket.shortName): ").foregroundStyle(.secondary)
                        + Text(ticket.label(open: open.filter { $0.ticketId == ticket.id }, in: run.tickets))
                            .foregroundStyle(ticket.tone.color)
                    if let url = ticket.prUrl { FactoryPrLink(url: url, number: ticket.prNumber) }
                }
            } else if let url = run.prUrl {
                FactoryPrLink(url: url, number: run.prNumber)
            }
            if let moves {
                HStack(spacing: 6) {
                    Spacer()
                    Button { Task { await model.move(run, up: true) } } label: { Image(systemName: "arrow.up") }
                        .accessibilityLabel("Move up")
                        .disabled(model.busy || !moves.up)
                    Button { Task { await model.move(run, up: false) } } label: { Image(systemName: "arrow.down") }
                        .accessibilityLabel("Move down")
                        .disabled(model.busy || !moves.down)
                }
                .buttonStyle(.borderless)
            }
        }
        .font(.caption)
        .padding(8)
        .background(.background, in: RoundedRectangle(cornerRadius: 6))
        .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(open.isEmpty ? Color.secondary.opacity(0.3) : .orange))
    }
}

/// How long each line's work took in each stage lately, slowest first.
private struct FactoryStageTimes: View {
    let lines: [FactoryTiming.LineTimes]

    var body: some View {
        if !lines.isEmpty {
            DisclosureGroup("Where time goes") {
                VStack(alignment: .leading, spacing: 10) {
                    Text("The last 30 days. Waiting for your answer overlaps the stages it happened in.")
                        .foregroundStyle(.secondary)
                    ForEach(lines) { line in
                        Grid(alignment: .trailing, horizontalSpacing: 16, verticalSpacing: 4) {
                            GridRow {
                                Text(line.name).fontWeight(.semibold).gridColumnAlignment(.leading)
                                Group {
                                    Text("Half take under")
                                    Text("Longest")
                                    Text("Times")
                                }
                                .foregroundStyle(.secondary)
                            }
                            ForEach(line.stages, id: \.stage) { stage in
                                GridRow {
                                    Text(stage.label)
                                    Text(stage.median)
                                    Text(stage.longest)
                                    Text(String(stage.stays))
                                }
                            }
                        }
                        .accessibilityElement(children: .contain)
                        .accessibilityLabel("Times on \(line.name)")
                    }
                }
                .font(.caption)
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.top, 6)
            }
            .headsDownCard()
        }
    }
}

/// The issues each line's feeder last passed over, and why.
private struct FactoryFeedSkips: View {
    let lines: [FactoryLine]
    let skips: [FactoryFeedSkip]

    var body: some View {
        if !lines.isEmpty, !skips.isEmpty {
            DisclosureGroup("Passed over by feeders (\(skips.count))") {
                VStack(alignment: .leading, spacing: 10) {
                    ForEach(lines) { line in
                        let mine = skips.filter { $0.lineId == line.id }
                        if !mine.isEmpty {
                            VStack(alignment: .leading, spacing: 4) {
                                Text(line.name).font(.caption.weight(.semibold)).foregroundStyle(.secondary)
                                ForEach(mine) { skip in
                                    Text("#\(String(skip.number))").monospaced() + Text(verbatim: " \(skip.title)")
                                        + Text(verbatim: " — \(skip.reason)").foregroundStyle(.secondary)
                                }
                            }
                        }
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.top, 6)
            }
            .headsDownCard()
        }
    }
}
