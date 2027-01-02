import SwiftUI
import YarvisClient

/// The PR's setup run: its output as it arrives, then how it ended with the
/// end of the output the server kept.
struct ReviewSetupTab: View {
    let context: ReviewTabContext
    @State private var live = LiveSetupOutput()
    @State private var error: String?

    private var row: ReviewWorkspacePr { context.pr.pr }
    private var running: Bool { row.setupStatus == "running" }
    private var failed: Bool { row.setupStatus == "failed" }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 8) {
                Text("\(row.ref.displayRepo)#\(row.ref.number)").font(.caption.weight(.medium))
                Text(statusLine).font(.caption).foregroundStyle(failed ? .red : .secondary)
                Spacer()
                if failed || (running && live.lost) {
                    Button("Run again…") { context.openSetup() }.controlSize(.small)
                }
            }
            .padding(8)
            Divider()
            if running, live.lost {
                Text("There is no output to follow. Yarvis may have restarted while setup ran.")
                    .font(.caption).foregroundStyle(.orange).padding(8)
            }
            if running, let error {
                Text("Couldn't follow the output: \(error). Trying again…")
                    .font(.caption).foregroundStyle(.red).textSelection(.enabled).padding(8)
            }
            LogPane(text: output)
        }
        // The stream replays the run's recent output, so a hidden tab needn't follow it.
        .task(id: running && context.isActive) {
            guard running, context.isActive else { return }
            await follow()
        }
    }

    private var statusLine: String {
        guard let status = setupStatusText(row) else { return "Setup hasn't run" }
        // Declining a rerun moves the commit but keeps the earlier run's result.
        guard row.setupConsent == "granted" else { return status }
        return row.setupHeadSha.map { "\(status) at \($0.prefix(7))" } ?? status
    }

    private var output: String {
        let output = running ? live.text : row.setupLog ?? ""
        if !output.isEmpty { return output }
        return running && !live.lost ? "Waiting for output…" : "No setup output was captured."
    }

    private func follow() async {
        live = LiveSetupOutput()
        error = nil
        while !Task.isCancelled, !live.done {
            live.streamStarted()
            do {
                for try await event in try context.client.reviewPrProgress(workspaceId: context.workspace.id,
                                                                           prId: context.pr.prId) {
                    error = nil
                    live.apply(event)
                }
                if Task.isCancelled { return }
                error = nil
                live.streamEnded()
            } catch {
                if Task.isCancelled { return }
                self.error = error.localizedDescription
            }
            try? await Task.sleep(for: .seconds(1))
        }
    }
}
