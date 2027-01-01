import SwiftUI
import YarvisClient

/// The PR's setup run: its output as it arrives, then how it ended with the
/// end of the output the server kept.
struct ReviewSetupTab: View {
    let context: ReviewTabContext
    @State private var live = ""
    /// The stream ended without the run's outcome, so nothing here is running it.
    @State private var lost = false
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
                if failed || (running && lost) {
                    Button("Run again…") { context.openSetup() }.controlSize(.small)
                }
            }
            .padding(8)
            Divider()
            if running, lost {
                Text("There is no output to follow. Yarvis may have restarted while setup ran.")
                    .font(.caption).foregroundStyle(.orange).padding(8)
            }
            if running, let error {
                Text("Couldn't follow the output: \(error). The end of it shows here once setup is done.")
                    .font(.caption).foregroundStyle(.red).textSelection(.enabled).padding(8)
            }
            LogPane(text: output)
        }
        // The stream replays from the run's start, so coming back to the tab misses nothing.
        .task(id: running && context.isActive) {
            guard running, context.isActive else { return }
            await follow()
        }
    }

    private var statusLine: String {
        guard let status = setupStatusText(row) else { return "Setup hasn't run" }
        return row.setupHeadSha.map { "\(status) at \($0.prefix(7))" } ?? status
    }

    private var output: String {
        if running { return live.isEmpty ? "Waiting for output…" : live }
        guard let log = row.setupLog, !log.isEmpty else { return "No setup output was captured." }
        return log
    }

    private func follow() async {
        live = ""
        lost = false
        error = nil
        var done = false
        do {
            for try await event in try context.client.reviewPrProgress(workspaceId: context.workspace.id,
                                                                       prId: context.pr.prId) {
                switch event {
                case .log(let text): live += text
                case .done: done = true
                case .start: break
                }
            }
            if !done, !Task.isCancelled { lost = true }
        } catch {
            if !Task.isCancelled { self.error = error.localizedDescription }
        }
    }
}
