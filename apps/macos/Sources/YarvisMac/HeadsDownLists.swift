import SwiftUI
import YarvisClient

// MARK: - Work streams

/// The work streams heads-down mode is pushing, with what each is waiting on.
struct HeadsDownStreamList: View {
    let model: HeadsDownModel

    var body: some View {
        if let streams = model.workStreams, !streams.isEmpty {
            ArmedWhileUnchanged(shown: model.streamCardsShown) { armed in
                VStack(alignment: .leading, spacing: 8) {
                    ForEach(streams) { HeadsDownStreamCard(model: model, stream: $0, armed: armed) }
                }
            }
        } else if model.streams == nil {
            Text("Loading…").foregroundStyle(.secondary)
        } else {
            Text("Nothing tracked yet. Plan the work in a chat and the assistant tracks each thread here.")
                .foregroundStyle(.secondary)
        }
    }
}

private struct HeadsDownStreamCard: View {
    let model: HeadsDownModel
    let stream: WorkStream
    /// False while a click may have been aimed at something else; the buttons wait for it.
    let armed: Bool
    @Environment(\.workspaceNames) private var names
    @State private var busy = false
    @State private var error: String?
    @State private var confirmingMark: SafeToShipConfirmation?

    private var paused: Bool { stream.pausedAt != nil }

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(alignment: .top) {
                VStack(alignment: .leading, spacing: 4) {
                    HStack(spacing: 6) {
                        badge(workStreamStatusLabel(stream.status), statusColor)
                        if paused { badge("Paused", .blue) }
                        Text(stream.priority.uppercased()).font(.caption2).foregroundStyle(.secondary)
                    }
                    Text(stream.title).font(.callout.weight(.medium))
                }
                Spacer()
                HStack(spacing: 10) {
                    Button(paused ? "Resume" : "Pause") { patch(paused: !paused) }
                        .accessibilityLabel("\(paused ? "Resume" : "Pause") \(stream.title)")
                    Button("Done") { patch(status: "done") }
                        .accessibilityLabel("Mark \(stream.title) done")
                    Button("Drop") { patch(status: "dropped") }
                        .accessibilityLabel("Drop \(stream.title)")
                }
                .buttonStyle(.link)
                .font(.caption)
                .disabled(busy || !armed)
            }
            if let error { Text(error).font(.caption).foregroundStyle(.red) }
            if let ship = stream.ship { HeadsDownShipStages(ship: ship).padding(.top, 4) }
            if let ship = stream.ship, let control = safeToShipControl(stream) { safeToShip(control, ship) }
            if let waiting = stream.waitingOn {
                (Text("Waiting on: ") + Text(headsDownMentions(waiting, names: names))).font(.caption).foregroundStyle(.orange)
            }
            if let next = stream.nextAction {
                (Text("Next: ") + Text(headsDownMentions(next, names: names))).font(.caption).foregroundStyle(.secondary)
            }
            if isSnoozed(stream) {
                Text("Not before \(headsDownDateTime(stream.wakeAt))").font(.caption).foregroundStyle(.secondary)
            }
            HeadsDownStreamLinks(links: stream.links, openWorkspace: model.openWorkspace).padding(.top, 4)
            if let comments = stream.comments {
                HeadsDownStreamComments(stream: stream, comments: comments, armed: armed,
                                        onDetail: { model.noteCardDetail("comment:\(stream.id)", $0) }) {
                    try await model.perform($0)
                }
                .padding(.top, 4)
            }
        }
        .headsDownCard()
        // The "Not before" line goes away as time passes, without the stream changing.
        .onChange(of: isSnoozed(stream) ? "snoozed \(error ?? "")" : error, initial: true) { _, detail in
            model.noteCardDetail(stream.id, detail)
        }
        .sheet(item: $confirmingMark) { ask in
            ArmedWhileUnchanged(shown: ask, delay: popupArmingDelay) { armed in
                ReviewConfirmSheet(title: ask.title, message: ask.message, action: "Mark safe to ship",
                                   busyLabel: "Marking…", link: ask.commitUrl.map { (ask.commitLabel, $0) },
                                   armed: armed) { await markSafeToShip(ask) }
            }
        }
    }

    /// Closes the sheet on a refusal too: the card says why, and the next press reads the head afresh.
    private func markSafeToShip(_ ask: SafeToShipConfirmation) async {
        let id = stream.id
        busy = true
        error = nil
        defer { busy = false }
        do {
            try await model.changeShip(id) { try await $0.markSafeToShip(id: id, headSha: ask.headSha) }
        } catch {
            self.error = error.localizedDescription
        }
    }

    private func safeToShip(_ control: SafeToShipControl, _ ship: WorkStreamShip) -> some View {
        let id = stream.id
        return HStack(spacing: 8) {
            Text(ship.prName).foregroundStyle(.secondary)
            switch control {
            case .marked(let sha):
                badge("Safe to ship at \(sha)", .green)
                Button("Unmark") { run { try await model.changeShip(id) { try await $0.unmarkSafeToShip(id: id) } } }
                    .accessibilityLabel("Unmark \(stream.title) safe to ship, \(ship.prName)")
            case .mark:
                Button("Mark safe to ship") {
                    run { confirmingMark = SafeToShipConfirmation(ship: ship, headSha: try await model.safeToShipHead(id)) }
                }
                    .accessibilityLabel("Mark \(stream.title) safe to ship, \(ship.prName)")
                    .help(markSafeToShipHelp(ship))
            }
        }
        .buttonStyle(.link)
        .font(.caption)
        .disabled(busy || !armed)
    }

    private var statusColor: Color {
        switch stream.status {
        case "active": return .green
        case "waiting-on-user": return .orange
        default: return .secondary
        }
    }

    private func badge(_ text: String, _ color: Color) -> some View {
        Text(text).font(.caption2)
            .padding(.horizontal, 5).padding(.vertical, 1)
            .background(color.opacity(0.15), in: RoundedRectangle(cornerRadius: 3))
            .foregroundStyle(color)
    }

    private func patch(status: String? = nil, paused: Bool? = nil) {
        let id = stream.id
        run { try await model.perform { try await $0.updateWorkStream(id: id, status: status, paused: paused) } }
    }

    private func run(_ write: @escaping () async throws -> Void) {
        busy = true
        error = nil
        Task {
            defer { busy = false }
            do {
                try await write()
            } catch {
                self.error = error.localizedDescription
            }
        }
    }
}

/// What a stream is about, each opening where it can.
struct HeadsDownStreamLinks: View {
    let links: [WorkStreamLink]
    let openWorkspace: (String) -> Void
    @Environment(\.workspaceNames) private var names

    var body: some View {
        if !links.isEmpty {
            VStack(alignment: .leading, spacing: 2) {
                ForEach(links) { link($0) }
            }
        }
    }

    @ViewBuilder private func link(_ link: WorkStreamLink) -> some View {
        let label = showInvisible(workStreamLinkLabel(link, workspaceNames: names) {
            $0.formatted(date: .abbreviated, time: .shortened)
        })
        Group {
            switch workStreamLinkTarget(link) {
            case .workspace(let id)?:
                Button(label) { openWorkspace(id) }.buttonStyle(.link)
            case .web(let url)?:
                Button(label) { openWebLink(url) }.buttonStyle(.link).help(url.absoluteString)
            case nil:
                Text(label)
            }
        }
        .font(.caption)
        .lineLimit(1)
        .truncationMode(.tail)
        .foregroundStyle(.secondary)
    }
}

/// A ship stream's stages, its review gate, and the last thing it logged.
private struct HeadsDownShipStages: View {
    let ship: WorkStreamShip

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            WrapLayout(spacing: 4) {
                ForEach(shipStageChips(ship)) { chip($0) }
            }
            .accessibilityElement(children: .contain)
            .accessibilityLabel("Ship stages")
            if let gate = reviewGateLine(ship) {
                Text(gate).lineLimit(1).help(ship.reviewGate?.note ?? "")
            }
            if let end = productionWatchEnd(ship) {
                Text("Watching production until \(headsDownDateTime(end))")
            }
            if let logged = lastShipLogLine(ship) {
                Text(logged).lineLimit(1)
            }
        }
        .font(.caption)
        .foregroundStyle(.secondary)
    }

    private func chip(_ chip: ShipStageChip) -> some View {
        let color = color(chip.style)
        return Text(chip.label).font(.caption2)
            .strikethrough(chip.style == .skipped)
            .padding(.horizontal, 5).padding(.vertical, 1)
            .background(color.opacity(0.15), in: RoundedRectangle(cornerRadius: 3))
            .foregroundStyle(color)
            .help(chip.status)
            .accessibilityLabel(shipStageLabel(chip.stage))
            .accessibilityValue(chip.status)
            .accessibilityAddTraits(chip.isCurrent ? .isSelected : [])
    }

    private func color(_ style: ShipStageChip.Style) -> Color {
        switch style {
        case .failed: return .red
        case .current: return .blue
        case .done: return .green
        case .skipped, .pending: return .secondary
        }
    }
}

/// What the user told heads-down mode about one work stream, and a box to add to it.
struct HeadsDownStreamComments: View {
    let stream: WorkStream
    let comments: [HeadsDownMessage]
    let armed: Bool
    /// Told what resizes the card beyond the stream itself: the open box, or an error.
    var onDetail: (String?) -> Void = { _ in }
    /// Told whether a comment is typed but not sent, for a host that can close the box.
    var onDraft: (Bool) -> Void = { _ in }
    /// Makes one change, then has the host read the stream again.
    let perform: (@escaping @Sendable (YarvisClient) async throws -> Void) async throws -> Void
    @State private var writing = false
    @State private var draft = ""
    @State private var busy = false
    @State private var error: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            ForEach(comments) { comment in
                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 8) {
                        Text("\(headsDownDateTime(comment.createdAt)) · \(commentReadState(comment, streamPaused: stream.pausedAt != nil))")
                            .foregroundStyle(.secondary)
                        if comment.seenAt == nil {
                            Button("Delete") { run { try await $0.deleteWorkStreamComment(id: comment.id) } }
                                .buttonStyle(.link)
                                .disabled(busy || !armed)
                                .accessibilityLabel("Delete comment: \(comment.body)")
                        }
                    }
                    Text(comment.body).textSelection(.enabled)
                }
            }
            if writing {
                TextField("e.g. Ask Sam to review this one", text: $draft, axis: .vertical)
                    .lineLimit(2...6)
                    .textFieldStyle(.roundedBorder)
                    .accessibilityLabel("Comment on \(stream.title)")
                HStack {
                    Button("Send comment", action: send).disabled(busy || !armed || trimmed.isEmpty)
                    Button("Cancel", action: close).buttonStyle(.link).disabled(busy)
                }
            } else {
                Button("Add a comment") { writing = true }
                    .buttonStyle(.link)
                    .accessibilityLabel("Add a comment on \(stream.title)")
            }
            if let error { Text(error).foregroundStyle(.red) }
        }
        .font(.caption)
        // The open box resizes the card, and closes once a comment is sent.
        .onChange(of: writing ? "writing \(error ?? "")" : error, initial: true) { _, detail in
            onDetail(detail)
        }
        .onChange(of: !trimmed.isEmpty) { _, typed in onDraft(typed) }
        .onDisappear { onDraft(false) }
    }

    private var trimmed: String { draft.trimmingCharacters(in: .whitespacesAndNewlines) }

    private func close() {
        writing = false
        draft = ""
        error = nil
    }

    private func send() {
        let text = trimmed
        let id = stream.id
        guard !text.isEmpty else { return }
        run(then: close) { try await $0.addWorkStreamComment(streamId: id, text) }
    }

    private func run(then done: @escaping () -> Void = {},
                     _ action: @escaping @Sendable (YarvisClient) async throws -> Void) {
        guard !busy else { return }
        busy = true
        error = nil
        Task {
            defer { busy = false }
            do {
                try await perform(action)
                done()
            } catch {
                self.error = error.localizedDescription
            }
        }
    }
}

// MARK: - Passes

/// What heads-down mode has been doing: the pass in flight, live, and the ones before it.
struct HeadsDownPassList: View {
    let model: HeadsDownModel
    /// How many finished passes to show; nil for all.
    var limit: Int?
    /// Where the link to the passes past `limit` goes.
    var onShowAll: (() -> Void)?

    var body: some View {
        let allFinished = finishedPasses(model.passes ?? [])
        let finished = limit.map { Array(allFinished.prefix($0)) } ?? allFinished
        let hidden = allFinished.count - finished.count
        VStack(alignment: .leading, spacing: 8) {
            if model.working { HeadsDownLivePassView(model: model) }
            if finished.isEmpty, !model.working {
                Text(model.passes == nil ? "Loading…" : "No passes yet.").foregroundStyle(.secondary)
            } else {
                ForEach(finished) { HeadsDownPassRow(model: model, pass: $0) }
            }
            if hidden > 0, let onShowAll {
                Button(earlierPassesLabel(hidden), action: onShowAll).buttonStyle(.link).font(.callout)
            }
        }
    }
}

/// The pass in flight. The only view that reads it, so a streamed token
/// redraws this card and not the page.
struct HeadsDownLivePassView: View {
    let model: HeadsDownModel

    var body: some View {
        if let live = model.livePass { card(live) }
    }

    private func card(_ live: LivePass) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 8) {
                HeadsDownAgentMark(state: .working, size: 20)
                Text("Working now").font(.caption.weight(.medium)).foregroundStyle(.indigo)
                if !live.activity.isEmpty {
                    Text("· \(live.activity.count) tool call\(live.activity.count == 1 ? "" : "s")")
                        .font(.caption).foregroundStyle(.secondary)
                }
            }
            if let error = live.error {
                Text(live.retrying ? "\(error) Trying again shortly." : error).font(.caption).foregroundStyle(.orange)
            }
            if !live.thought.isEmpty { HeadsDownLatestThought(text: live.thought, isThinking: live.isThinking) }
            ForEach(live.activity) { ToolCard(tool: $0) }
            if !model.liveBlocks.isEmpty { MarkdownText(blocks: model.liveBlocks).textSelection(.enabled) }
        }
        .headsDownCard(tint: .indigo)
    }
}

/// The latest thing the pass thought, folded to one line until opened.
private struct HeadsDownLatestThought: View {
    let text: String
    let isThinking: Bool
    @State private var open = false

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Button { open.toggle() } label: {
                HStack(spacing: 6) {
                    Image(systemName: open ? "chevron.down" : "chevron.right").font(.caption2)
                    Text(isThinking ? "Thinking:" : "Last thought:")
                    if !open {
                        Text(firstLine(of: text))
                            .lineLimit(1)
                    }
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            if open {
                ScrollView {
                    Text(text).font(.caption.monospaced()).textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                .frame(maxHeight: 240)
            }
        }
        .font(.caption)
        .foregroundStyle(.secondary)
        .padding(8)
        .background(.quaternary.opacity(0.3), in: RoundedRectangle(cornerRadius: 6))
    }
}

/// One finished pass: what it left, how it ended, and its transcript one click away.
private struct HeadsDownPassRow: View {
    let model: HeadsDownModel
    let pass: HeadsDownPass
    @State private var open = false
    @State private var messages: [HeadsDownPassMessage]?
    @State private var error: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Button(action: toggle) {
                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 8) {
                        Text(headsDownDateTime(pass.startedAt))
                        if pass.error != nil { Text("failed").font(.caption).foregroundStyle(.red) }
                        if let calls = describeCalls(pass) { Text(calls).font(.caption).foregroundStyle(.secondary) }
                        if let usage = pass.usage {
                            Text((describeCalls(pass) == nil ? "" : "· ") + usage.summary)
                                .font(.caption).foregroundStyle(.secondary).help(usage.detail)
                        }
                        Spacer()
                        Image(systemName: open ? "chevron.down" : "chevron.right").font(.caption2).foregroundStyle(.secondary)
                    }
                    if let sleep = describeSleep(pass) { Text(sleep).font(.caption).foregroundStyle(.secondary) }
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            if let notes = pass.notes { MarkdownText(notes).font(.caption).foregroundStyle(.secondary) }
            if let failure = pass.error { Text(failure).font(.caption).foregroundStyle(.red.opacity(0.8)) }
            ForEach(Array((pass.failedCalls ?? []).enumerated()), id: \.offset) { _, call in
                HStack(alignment: .firstTextBaseline, spacing: 4) {
                    Text(call.noResult == true ? "?" : "✕").foregroundStyle(call.noResult == true ? .orange : .red)
                    Text(describeFailedCall(call)).foregroundStyle(.secondary)
                }
                .font(.caption)
            }
            if open {
                Divider()
                transcript
            }
        }
        .headsDownCard()
    }

    @ViewBuilder private var transcript: some View {
        if let error {
            Text(error).font(.caption).foregroundStyle(.red)
        } else if let messages {
            // The first message is the prompt the pass started from; the rest is what it did.
            let replies = messages.filter { $0.role == "assistant" }
            if replies.isEmpty {
                Text("Nothing recorded for this pass.").font(.caption).foregroundStyle(.secondary)
            }
            ForEach(replies) { m in
                VStack(alignment: .leading, spacing: 6) {
                    ForEach(m.toolCalls ?? []) { ToolCard(tool: $0) }
                    if !m.content.isEmpty { MarkdownText(m.content).textSelection(.enabled) }
                }
            }
        } else {
            Text("Loading…").font(.caption).foregroundStyle(.secondary)
        }
    }

    private func toggle() {
        open.toggle()
        guard open, messages == nil else { return }
        let id = pass.id
        Task {
            do {
                messages = try await model.passMessages(id)
            } catch {
                self.error = error.localizedDescription
            }
        }
    }
}

/// How heads-down mode has been doing over the last few weeks, loaded once opened.
struct HeadsDownScorecardView: View {
    let client: YarvisClient
    @State private var open = false
    @State private var scorecard: HeadsDownScorecard?
    @State private var error: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Button(open ? "Hide week by week" : "Show week by week") { open.toggle() }
                .buttonStyle(.link).font(.caption)
            if open {
                Group {
                    if let error {
                        Text(verbatim: error).foregroundStyle(.red)
                    } else if let scorecard {
                        ScrollView(.horizontal) {
                            VStack(alignment: .leading, spacing: 12) {
                                table("Week of", scorecard.headings(), scorecard.rows).accessibilityLabel("Weekly scorecard")
                                if !scorecard.tools.isEmpty {
                                    table("Approvals you denied", scorecard.headings(), scorecard.toolRows)
                                        .accessibilityLabel("Approvals you denied")
                                }
                            }
                        }
                    } else {
                        Text("Loading…").foregroundStyle(.secondary)
                    }
                }
                .font(.caption)
                .task { await load() }
            }
        }
    }

    private func table(_ title: String, _ headings: [String], _ rows: [HeadsDownScorecard.Row]) -> some View {
        Grid(alignment: .trailing, horizontalSpacing: 20, verticalSpacing: 5) {
            GridRow {
                Text(title).gridColumnAlignment(.leading)
                ForEach(headings.indices, id: \.self) { Text(headings[$0]) }
            }
            .foregroundStyle(.secondary)
            ForEach(rows) { row in
                GridRow {
                    Text(verbatim: row.label).help(Text(verbatim: row.hint ?? ""))
                    ForEach(row.values.indices, id: \.self) { Text(row.values[$0]).monospacedDigit() }
                }
            }
        }
        .fixedSize()
        .accessibilityElement(children: .contain)
    }

    private func load() async {
        do {
            scorecard = try await client.headsDownScorecard()
            error = nil
        } catch {
            if !Task.isCancelled { self.error = error.localizedDescription }
        }
    }
}

// MARK: - Auto-approvals

/// Calls the decision model approved on the user's behalf: each tool, when,
/// why, and with what arguments. This is the oversight for auto mode, so it
/// stays on the page rather than in a log.
struct HeadsDownAutoApprovals: View {
    let approvals: [HeadsDownQuestion]
    @State private var openId: String?

    var body: some View {
        ForEach(approvals) { approval in
            VStack(alignment: .leading, spacing: 4) {
                Button { openId = openId == approval.id ? nil : approval.id } label: {
                    HStack(alignment: .top) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text(approval.action ?? "").font(.caption.monospaced())
                            if let answer = approval.answer { Text(answer).font(.caption).foregroundStyle(.secondary) }
                        }
                        Spacer()
                        if let at = approval.answeredAt {
                            Text(headsDownDateTime(at)).font(.caption).foregroundStyle(.secondary)
                        }
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                if openId == approval.id {
                    Divider()
                    ScrollView {
                        Text(approval.toolArgs?.prettyPrinted ?? "null").font(.caption.monospaced())
                            .textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .frame(maxHeight: 180)
                }
            }
            .padding(8)
            .background(.quaternary.opacity(0.3), in: RoundedRectangle(cornerRadius: 6))
        }
    }
}
