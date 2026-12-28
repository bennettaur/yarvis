import SwiftUI
import YarvisClient

/// What would stop a problem from recurring: one line, with what backs it a click away.
struct ReviewPrevention: View {
    let suggestion: PreventionSuggestion
    let ctx: ReviewReportContext
    @State private var isOpen = false

    private var model: ReviewVerificationModel { ctx.model }

    var body: some View {
        let s = suggestion
        let isDismissing = model.dismissingPrevention.contains(s.id)
        HStack(alignment: .firstTextBaseline, spacing: 6) {
            if !s.started {
                Toggle("", isOn: Binding(get: { model.tickedPrevention.contains(s.id) }, set: { _ in model.togglePrevention(s.id) }))
                    .labelsHidden()
                    .disabled(model.startingPrevention || isDismissing)
                    .accessibilityLabel(Text(verbatim: "Send to a session: \(s.change)"))
            }
            DisclosureGroup(isExpanded: $isOpen) {
                evidence(isDismissing).padding(.top, 4)
            } label: {
                Text(verbatim: "Stop this recurring with \(s.kindLabel): \(s.change) · \(s.facts)")
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if let id = s.workspaceId {
                Button("Open workspace") { ctx.context.app.openWorkspace(id: id) }.buttonStyle(.link)
            } else if s.started {
                Text("Session started").foregroundStyle(.secondary)
            }
        }
        .font(.caption)
    }

    private func evidence(_ isDismissing: Bool) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text("You agreed with:").foregroundStyle(.secondary)
            ForEach(Array(suggestion.pastCases.enumerated()), id: \.offset) { _, c in
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    Button("#\(String(c.pr.number))") { openExternal(c.pr.webURL?.absoluteString) }.buttonStyle(.link)
                    Text(verbatim: c.title).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                }
            }
            if !suggestion.falseAlarms.isEmpty {
                Text("Would also flag:").foregroundStyle(.secondary)
                ForEach(Array(suggestion.falseAlarms.enumerated()), id: \.offset) { _, a in
                    ReviewLocation(ctx: ctx, path: a.path, line: a.line)
                }
            }
            HStack(alignment: .firstTextBaseline, spacing: 4) {
                Text("Joins:").foregroundStyle(.secondary)
                ReviewLocation(ctx: ctx, path: suggestion.check.path, line: suggestion.check.line)
            }
            if suggestion.workspaceId == nil {
                Button("Dismiss") { model.dismissPrevention(suggestion.id, pr: ctx.context.pr) }
                    .controlSize(.small)
                    .disabled(isDismissing || model.startingPrevention)
                    .help("Yarvis won't suggest this again in this repo.")
            }
            if let error = model.dismissErrors[suggestion.id] { ReviewErrorText(error) }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// Sends the ticked suggestions to a session.
struct ReviewPreventionStart: View {
    let ids: [String]
    /// Every suggestion on the page.
    let shown: [String]
    let unlimitedTools: Bool
    let ctx: ReviewReportContext

    var body: some View {
        if !ids.isEmpty {
            HStack(alignment: .firstTextBaseline, spacing: 10) {
                Button("Start a session with \(ids.count)") { ctx.model.startPrevention(ids, pr: ctx.context.pr) }
                    .disabled(ctx.model.startingPrevention)
                if unlimitedTools {
                    Text("Your default agent isn't Claude Code, so Yarvis can't limit its tools, and the brief quotes findings from other people's PRs.")
                        .font(.caption).foregroundStyle(.orange)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
        }
        if let failure = ctx.model.preventionFailure, failure.ids.contains(where: shown.contains) {
            ReviewErrorText(failure.message)
        }
    }
}
