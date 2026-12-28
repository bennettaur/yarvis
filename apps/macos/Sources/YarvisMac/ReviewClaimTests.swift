import SwiftUI
import YarvisClient

/// The claims whose tests can be run, and the button that runs them. Nothing runs until it is clicked.
struct ReviewClaimTests: View {
    let tests: ClaimTests
    let ctx: ReviewReportContext
    @State private var isOpen = false

    private var model: ReviewVerificationModel { ctx.model }
    private var pr: ReviewPrModel { ctx.context.pr }

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let run = tests.run, run.status == "running" {
                running(run)
            } else {
                DisclosureGroup(isExpanded: $isOpen) {
                    VStack(alignment: .leading, spacing: 8) {
                        ForEach(Array(tests.runnable.enumerated()), id: \.offset) { _, claim in row(claim) }
                        start
                    }
                    .font(.caption)
                    .padding(.top, 6)
                    .padding(.leading, 14)
                    .frame(maxWidth: .infinity, alignment: .leading)
                } label: {
                    Text(tests.title).font(.callout)
                }
                if let error = tests.failure(model.claimTestsFailure) {
                    ReviewErrorText("The claims' tests didn't run: \(error)")
                }
            }
        }
    }

    @ViewBuilder private func running(_ run: ClaimProofRun) -> some View {
        let stopping = model.stoppingClaimTests == run.id
        HStack(spacing: 8) {
            ProgressView().controlSize(.mini)
            Text("Running the claims' tests on the base and the head…").foregroundStyle(.secondary)
            Button(stopping ? "Stopping…" : "Stop") { model.stopClaimTests(runId: run.id, pr: pr) }
                .buttonStyle(.link)
                .disabled(stopping)
        }
        .font(.callout)
        if let error = model.stopClaimTestsErrors[run.id] { ReviewErrorText(error) }
    }

    private func row(_ claim: VerificationClaim) -> some View {
        VStack(alignment: .leading, spacing: 1) {
            Text(verbatim: claim.claim)
            if let test = claim.proofTest {
                Text(verbatim: test.summary).foregroundStyle(.secondary)
                if test.keepsBehaviour == true {
                    Text("Should pass with and without the change.").foregroundStyle(.secondary)
                }
            }
        }
        .textSelection(.enabled)
        .fixedSize(horizontal: false, vertical: true)
    }

    @ViewBuilder private var start: some View {
        let blocked = model.mutation?.blocked
        let confirms = blocked?.needsTestConfirmation == true
        if let blocked, !confirms {
            HStack(spacing: 6) {
                Text(verbatim: "Can't run them yet: \(blocked.reason).").foregroundStyle(.orange)
                Button("Open setup") { ctx.context.openSetup() }.buttonStyle(.link)
            }
        } else {
            Text("Each test runs twice with this PR and twice without it, in a sandbox.").foregroundStyle(.secondary)
            if confirms {
                Text("This repo has no setup script, so the tests run on the checkout as it is. Starting is your agreement to run this PR's tests.")
                    .foregroundStyle(.orange)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if model.mutation == nil, let error = model.mutationError {
                ReviewErrorText("Couldn't check whether they can run: \(error)")
            }
            Button(model.startingClaimTests ? "Starting…" : "Run these tests") {
                model.startClaimTests(headSha: tests.headSha, claimsRunId: tests.claimsRunId, confirmRunTests: confirms, pr: pr)
            }
            .controlSize(.small)
            // Whether the tests may run at all isn't known until this is read.
            .disabled(model.startingClaimTests || model.mutation == nil)
        }
    }
}
