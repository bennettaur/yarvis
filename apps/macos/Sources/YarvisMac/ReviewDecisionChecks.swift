import SwiftUI
import YarvisClient

/// The repo's yes/no checks, answered by the decision model. Below the
/// report, because the answers are advice on trial: they never reach the
/// report or its verdict. A repo with no checks shows nothing.
struct ReviewDecisionChecks: View {
    let model: ReviewVerificationModel
    let pr: ReviewPrModel
    let links: ReviewLinks

    var body: some View {
        if let state = model.decisionChecks {
            if !state.checks.isEmpty { card(state) }
        } else if let error = model.decisionChecksError {
            ReviewErrorText("Couldn't read the decision checks: \(error)")
        }
    }

    private func card(_ state: DecisionChecksState) -> some View {
        // Built once, since the links make these sets anew on every read.
        let changed = links.changed
        let anyFile = changed.union(links.tree)
        return VStack(alignment: .leading, spacing: 8) {
            header(state)
            Text("This repo's yes/no checks, answered by the decision model from each file's diff, or from the code cited for a claim. They don't change the report or its verdict."
                + (state.resultModel.map { " Judged by \($0)." } ?? ""))
                .font(.caption).foregroundStyle(.secondary)
            if !state.modelReady {
                Text("No decision model is set up. Choose one in Settings → Tools & MCP to run these.")
                    .font(.caption).foregroundStyle(.orange)
            }
            ForEach(state.checks, id: \.name) { check in
                // A claim can cite a file the PR doesn't change.
                row(check, canOpen: check.asksAbout == "claims" ? anyFile : changed)
            }
            if state.run?.status == "failed" {
                ReviewErrorText("The last run failed: \(state.run?.error ?? "")")
            } else if state.run?.status == "cancelled" {
                Text("The last run was cancelled.").font(.caption).foregroundStyle(.secondary)
            }
            if let error = model.decisionChecksActionError ?? model.decisionChecksError { ReviewErrorText(error) }
        }
        .padding(12)
        .overlay(RoundedRectangle(cornerRadius: 8).stroke(.quaternary))
    }

    private func header(_ state: DecisionChecksState) -> some View {
        HStack(spacing: 8) {
            Text("Decision checks").font(.headline)
            Chip(text: "Experimental")
            if let older = decisionChecksOlder(state, headSha: pr.pr.headSha, mergeBaseSha: pr.pr.mergeBaseSha) {
                Chip(text: older, color: .orange)
            }
            Spacer()
            if let run = state.run, run.status == "running" {
                if run.live {
                    ProgressView().controlSize(.mini)
                    Text("Running").font(.caption).foregroundStyle(.secondary)
                    Button("Cancel") { model.cancelDecisionChecks(runId: run.id) }
                } else {
                    Text("Running in another Yarvis instance").font(.caption).foregroundStyle(.secondary)
                }
            } else {
                Button(model.startingDecisionChecks ? "Starting…" : state.run == nil ? "Run" : "Re-run") {
                    model.startDecisionChecks()
                }
                .disabled(model.startingDecisionChecks || !pr.pr.checkoutReady || !state.modelReady)
                .help(pr.pr.checkoutReady ? "" : "Waiting for the checkout")
            }
        }
        .controlSize(.small)
    }

    private func row(_ check: DecisionChecksState.Check, canOpen: Set<String>) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 8) {
                Text(check.name).help(check.question)
                if let result = check.result {
                    Chip(decisionCheckChip(result.status))
                } else {
                    Text("Not run").font(.caption).foregroundStyle(.secondary)
                }
            }
            if let result = check.result {
                let coverage = decisionCheckCoverage(result, asksAbout: check.asksAbout)
                if !coverage.isEmpty { Text(coverage).font(.caption).foregroundStyle(.secondary) }
                // By position, since two claims can cite one line.
                ForEach(Array(result.files.enumerated()), id: \.offset) { _, file in
                    VStack(alignment: .leading, spacing: 2) {
                        HStack(spacing: 6) {
                            Chip(decisionCheckChip(file.status))
                            if !file.path.isEmpty {
                                ReviewPathLink(path: file.path, line: file.line, canOpen: canOpen.contains(file.path)) {
                                    links.open(file.path, line: file.line)
                                }
                            }
                            if let probability = file.probability {
                                Text("\(Int((probability * 100).rounded()))%")
                                    .help(decisionCheckProbabilityHelp(asksAbout: check.asksAbout))
                            }
                        }
                        // Model-written, so plain text.
                        if let claim = file.claim { Text(verbatim: claim).textSelection(.enabled) }
                        if let note = file.note { Text(verbatim: note).foregroundStyle(.secondary).textSelection(.enabled) }
                    }
                    .font(.caption)
                    .padding(.leading, 12)
                }
            }
        }
    }
}
