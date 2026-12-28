import SwiftUI
import YarvisClient

/// The Reflect page, as the web's `ReflectPanel`: the reports on the left and
/// the open one on the right.
struct ReflectView: View {
    @Bindable var model: ReflectModel

    var body: some View {
        HStack(alignment: .top, spacing: 0) {
            sidebar.frame(width: 224)
            Divider()
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    if let problem = model.problem {
                        Text(problem).foregroundStyle(.red).textSelection(.enabled)
                    }
                    content
                }
                .padding(24)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        .onAppear { model.appeared() }
        .task(id: model.report?.suggestions.state) { await model.followSuggestions() }
    }

    @ViewBuilder private var content: some View {
        if let report = model.report {
            // Keyed, so what was folded open or ticked stays with its report.
            ReflectReportView(model: model, report: report).id(report.id)
        } else if model.reports?.isEmpty == true {
            Text("A report shows which PR checks found real problems, which were noise, and how often you agreed.")
                .foregroundStyle(.secondary)
            if !model.settingsOpen { makeButton }
        } else if model.problem == nil {
            ProgressView().controlSize(.small)
        }
    }

    private var makeButton: some View {
        Button(model.making ? "Making…" : "Make one now") { Task { await model.makeOne() } }
            .disabled(model.making)
    }

    private var sidebar: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("REPORTS").font(.caption.weight(.medium)).foregroundStyle(.secondary)
                Spacer()
                Button { model.settingsOpen.toggle() } label: { Image(systemName: "gearshape") }
                    .buttonStyle(.borderless)
                    .help("Report settings")
                    .accessibilityLabel("Report settings")
            }
            if model.settingsOpen { settings }
            ScrollView {
                VStack(alignment: .leading, spacing: 2) {
                    ForEach(model.reports ?? []) { entry(for: $0) }
                }
            }
        }
        .padding(12)
    }

    private var settings: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("Make a report").font(.caption).foregroundStyle(.secondary)
            Picker("Make a report", selection: Binding(get: { model.schedule ?? .off },
                                                       set: { model.setSchedule($0) })) {
                ForEach(ReportSchedule.allCases, id: \.self) { Text($0.label).tag($0) }
            }
            .labelsHidden()
            .disabled(model.schedule == nil)
            makeButton
            Button("Reflection routines in Automations") { model.openAutomations() }
                .buttonStyle(.link)
                .font(.caption)
        }
        .controlSize(.small)
        .padding(8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(.quaternary))
    }

    private func entry(for entry: ReportEntry) -> some View {
        let selected = entry.id == model.selectedId
        let label = entry.periodLabel()
        return Button { model.select(entry.id) } label: {
            HStack(spacing: 6) {
                Text(label).lineLimit(2).multilineTextAlignment(.leading)
                if entry.openedAt == nil { Circle().fill(.indigo).frame(width: 6, height: 6) }
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 8)
            .padding(.vertical, 4)
            .background(selected ? Color.secondary.opacity(0.2) : .clear, in: RoundedRectangle(cornerRadius: 6))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .foregroundStyle(selected ? .primary : .secondary)
        .accessibilityLabel(entry.openedAt == nil ? "\(label), Not opened yet" : label)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}

/// One report: its checks, the user's answers and comments, and the changes it suggests.
private struct ReflectReportView: View {
    let model: ReflectModel
    let report: VerificationReportDetail
    @State private var openCheck: String?
    @State private var missedOpen = false
    @State private var reviewersOpen = false
    @State private var reasonsOpen = false

    var body: some View {
        VStack(alignment: .leading, spacing: 20) {
            Text(report.summary).font(.title3).textSelection(.enabled)
            VStack(alignment: .leading, spacing: 6) {
                ReviewSectionTitle("Checks")
                if !report.checks.isEmpty { checksTable }
                if !report.silentChecks.isEmpty {
                    note("Raised nothing: \(report.silentChecks.joined(separator: ", ")).")
                }
                if !report.failedChecks.isEmpty {
                    note("Didn't finish on some commit: \(report.failedChecks.joined(separator: ", ")).")
                }
            }
            let answers = report.agreement.filter { $0.answered > 0 }
            if !answers.isEmpty {
                VStack(alignment: .leading, spacing: 4) {
                    ReviewSectionTitle("Your answers")
                    ForEach(answers, id: \.label) { row in
                        Text("\(Text("\(row.label):").foregroundStyle(.secondary)) \(row.text)")
                    }
                }
            }
            if !report.missed.isEmpty { missed }
            if let found = report.reviewersFound, !found.isEmpty { reviewers(found) }
            if !report.commentsUnread.isEmpty { ReflectUnreadComments(model: model, report: report) }
            if !report.reasons.isEmpty { reasons }
            VStack(alignment: .leading, spacing: 8) {
                ReviewSectionTitle("Suggestions")
                ReflectSuggestions(model: model, reportId: report.id, suggestions: report.suggestions)
            }
        }
        .frame(maxWidth: 820, alignment: .leading)
        // A PR is a link inside the text around it, so it wraps with it.
        .environment(\.openURL, OpenURLAction { url in
            guard url.scheme == Self.prScheme, let index = Int(url.host() ?? ""), report.linkedPrs.indices.contains(index)
            else { return .discarded }
            model.openPr(report.linkedPrs[index].target)
            return .handled
        })
    }

    private static let prScheme = "report-pr"

    private func note(_ text: String) -> some View {
        Text(text).font(.caption).foregroundStyle(.secondary)
    }

    /// A PR's label, opening it when the report says where it is.
    private func pr(_ label: String) -> AttributedString {
        var text = AttributedString(label)
        if let index = report.linkedPrs.firstIndex(where: { $0.label == label }) {
            text.link = URL(string: "\(Self.prScheme)://\(index)")
        }
        return text
    }

    private func muted(_ string: String, mono: Bool = false) -> AttributedString {
        var text = AttributedString(string)
        text.foregroundColor = .secondary
        if mono { text.font = .caption.monospaced() }
        return text
    }

    private func place(_ path: String, _ line: Int?) -> AttributedString {
        // Zero is no line, as on the web.
        muted("  \(path)\(line.flatMap { $0 == 0 ? nil : ":\($0)" } ?? "")", mono: true)
    }

    private var checksTable: some View {
        let columns = report.shownOutcomes
        return Grid(alignment: .trailing, horizontalSpacing: 16, verticalSpacing: 6) {
            GridRow {
                Text("Check").gridColumnAlignment(.leading)
                ForEach(columns, id: \.self) { Text($0.label).help($0.hint).frame(minWidth: 64, alignment: .trailing) }
            }
            .font(.caption)
            .foregroundStyle(.secondary)
            ForEach(report.checks, id: \.section) { check in
                let open = openCheck == check.section
                Divider()
                GridRow {
                    Button { openCheck = open ? nil : check.section } label: {
                        HStack(spacing: 6) {
                            Image(systemName: open ? "chevron.down" : "chevron.right")
                                .font(.caption2).foregroundStyle(.secondary).frame(width: 10)
                            Text(check.label)
                        }
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .accessibilityHint(open ? "Hides its problems" : "Shows its problems")
                    ForEach(columns, id: \.self) { outcome in
                        Text("\(check[outcome])").monospacedDigit()
                            .foregroundStyle(check[outcome] == 0 ? .tertiary : .primary)
                    }
                }
                if open {
                    VStack(alignment: .leading, spacing: 4) {
                        ForEach(Array(report.items(of: check).enumerated()), id: \.offset) { _, item in
                            Text(muted("\(item.outcome.label): ") + AttributedString(item.title) + muted(" in ")
                                + pr(item.pr) + (item.path.map { place($0, item.line) } ?? ""))
                        }
                    }
                    .font(.caption)
                    .padding(.leading, 16)
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
            }
        }
    }

    private var missed: some View {
        DisclosureGroup(isExpanded: $missedOpen) {
            VStack(alignment: .leading, spacing: 8) {
                ForEach(Array(report.missed.enumerated()), id: \.offset) { _, m in
                    VStack(alignment: .leading, spacing: 1) {
                        Text(m.comment).lineLimit(2).help(m.comment)
                        Text(pr(m.pr) + place(m.path, m.line)).font(.caption)
                    }
                }
            }
            .padding(.top, 6)
            .frame(maxWidth: .infinity, alignment: .leading)
        } label: {
            ReviewSectionTitle("Your comments where the report showed nothing (\(report.missed.count))")
        }
    }

    private func reviewers(_ found: [VerificationReportDetail.ReviewerFound]) -> some View {
        DisclosureGroup(isExpanded: $reviewersOpen) {
            VStack(alignment: .leading, spacing: 8) {
                ForEach(Array(found.enumerated()), id: \.offset) { _, f in
                    VStack(alignment: .leading, spacing: 1) {
                        Text(verbatim: f.comment).lineLimit(2).help(f.comment)
                        Text(muted("\(f.author) on ") + pr(f.pr) + place(f.path, f.line)).font(.caption)
                    }
                }
            }
            .padding(.top, 6)
            .frame(maxWidth: .infinity, alignment: .leading)
        } label: {
            ReviewSectionTitle("What reviewers found on your PRs where the report showed nothing (\(found.count))")
        }
    }

    private var reasons: some View {
        DisclosureGroup(isExpanded: $reasonsOpen) {
            VStack(alignment: .leading, spacing: 8) {
                ForEach(Array(report.reasons.enumerated()), id: \.offset) { _, r in
                    VStack(alignment: .leading, spacing: 1) {
                        Text(r.reason).textSelection(.enabled)
                        Text(muted([r.check, r.title].filter { !$0.isEmpty }.joined(separator: ", ") + ", ") + pr(r.pr))
                            .font(.caption)
                    }
                }
            }
            .padding(.top, 6)
            .frame(maxWidth: .infinity, alignment: .leading)
        } label: {
            ReviewSectionTitle("Reasons you wrote (\(report.reasons.count))")
        }
    }
}

/// The PRs whose comments the report couldn't read, and a way to try again.
private struct ReflectUnreadComments: View {
    let model: ReflectModel
    let report: VerificationReportDetail
    @State private var reading = false
    @State private var failure: String?
    @State private var namesOpen = false

    /// More names than this are folded under their count.
    private static let maxNamed = 3

    var body: some View {
        let prs = report.commentsUnread
        let missing = "Couldn't read all the comments on"
        HStack(alignment: .top, spacing: 8) {
            VStack(alignment: .leading, spacing: 2) {
                if !report.accountsUnread.isEmpty {
                    Text("Couldn't sign in to \(report.accountsUnread.joined(separator: " or ")).")
                }
                if prs.count <= Self.maxNamed {
                    Text("\(missing) \(prs.joined(separator: ", ")).")
                } else {
                    DisclosureGroup("\(missing) \(prs.count) PRs", isExpanded: $namesOpen) {
                        Text(prs.joined(separator: ", ")).frame(maxWidth: .infinity, alignment: .leading)
                    }
                }
                if let failure { ReviewErrorText(failure) }
            }
            Button(reading ? "Reading…" : "Try again") {
                Task {
                    reading = true
                    failure = await model.readCommentsAgain(report.id)
                    reading = false
                }
            }
            .controlSize(.small)
            .disabled(reading)
        }
        .font(.caption)
        .foregroundStyle(.secondary)
    }
}

/// The changes a report suggests, to tick and hand to a session.
private struct ReflectSuggestions: View {
    let model: ReflectModel
    let reportId: String
    let suggestions: ReportSuggestions
    @State private var ticked: Set<String> = []
    @State private var failure: String?
    @State private var busy = false

    var body: some View {
        let picked = suggestions.picked(ticked)
        switch suggestions.state {
        case .running: ReviewWaiting("Looking for improvements…")
        case .tooFewAnswers:
            Text("Not enough to suggest anything. It takes 10 answers or comments from reviewers on your PRs.")
                .foregroundStyle(.secondary)
        case .done where suggestions.items.isEmpty: Text("Nothing new to suggest.").foregroundStyle(.secondary)
        case .done: EmptyView()
        case .failed:
            HStack(spacing: 8) {
                Text("Couldn't get suggestions\(suggestions.error.map { ": \($0)" } ?? "")")
                    .foregroundStyle(.secondary).textSelection(.enabled)
                Button("Try again") { run { await model.retrySuggestions(reportId) } }
                    .controlSize(.small)
                    .disabled(busy)
            }
        }
        if !suggestions.about.isEmpty {
            Text(suggestions.about).font(.caption).foregroundStyle(.secondary)
        }
        ForEach(suggestions.items) { row($0) }
        if !suggestions.waiting.isEmpty {
            HStack(spacing: 12) {
                Button(picked.isEmpty ? "Start a session" : "Start a session with \(picked.count)") {
                    run { await model.startSession(reportId, suggestionIds: picked) }
                }
                .buttonStyle(.borderedProminent)
                .disabled(busy || picked.isEmpty)
                Text("Yarvis is a public repo: tick only text you'd share.")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
        if let failure { ReviewErrorText(failure) }
    }

    private func row(_ item: ReportSuggestions.Item) -> some View {
        HStack(alignment: .top, spacing: 8) {
            Toggle(isOn: Binding(get: { item.started || ticked.contains(item.id) }, set: { on in
                if on { ticked.insert(item.id) } else { ticked.remove(item.id) }
            })) {
                VStack(alignment: .leading, spacing: 2) {
                    Text("\(Text(verbatim: "\(item.title).").fontWeight(.medium)) \(item.change)")
                    if let evidence = item.evidence {
                        Text(evidence).font(.caption).foregroundStyle(.secondary)
                    }
                }
            }
            .toggleStyle(.checkbox)
            .disabled(item.started || busy)
            Spacer(minLength: 0)
            if !item.started {
                Button("Dismiss") { run { await model.dismiss(item.id) } }
                    .buttonStyle(.borderless)
                    .disabled(busy)
                    .accessibilityLabel("Dismiss \(item.title)")
            }
            if let workspaceId = item.workspaceId {
                Button("Open workspace") { model.openWorkspace(workspaceId) }.buttonStyle(.borderless)
            }
        }
    }

    private func run(_ action: @escaping () async -> String?) {
        failure = nil
        busy = true
        Task {
            failure = await action()
            busy = false
        }
    }
}
