import AppKit
import SwiftUI
import YarvisClient

/// The user's own shell in the PR's checkout, for fixing its setup by hand.
/// Nothing confines it and the checkout is the PR author's code, so the tab
/// warns and opens one only on a click. It follows the shell only while its
/// tab is on screen, since the attached client that typed last sets the
/// terminal's size for everyone. It follows as `ReviewSessionModel` does; keep
/// the two in step.
@MainActor @Observable
final class ReviewTerminalModel: ReviewTabModel {
    private let client: YarvisClient
    private unowned let app: AppModel
    private let workspaceId: String
    private let prId: String

    enum Phase {
        case checking
        case closed
        case live(TerminalController)
        case failed(String)
    }

    private(set) var phase = Phase.checking
    private(set) var opening = false
    private(set) var openError: String?
    /// Only the latest check may set the phase, so one sent before an open
    /// can't answer "closed" after it.
    private var latestCheck = 0
    /// Which `follow` is current, so one that ends late can't detach the next.
    private var currentFollow = 0

    init(client: YarvisClient, app: AppModel, workspaceId: String, prId: String) {
        self.client = client
        self.app = app
        self.workspaceId = workspaceId
        self.prId = prId
    }

    private var sessionId: String { YarvisClient.reviewShellSessionId(prId: prId) }

    /// Attaches while the shell runs and shows the warning when it doesn't,
    /// until the calling task is cancelled. Later checks run only while `pageVisible`.
    func follow(pageVisible: () -> Bool) async {
        currentFollow += 1
        let thisFollow = currentFollow
        await check()
        while !Task.isCancelled {
            // As often as the workspace page checks its session.
            try? await Task.sleep(for: .seconds(4))
            if !Task.isCancelled, pageVisible() { await check() }
        }
        if thisFollow == currentFollow { stop() }
    }

    /// Lets go of the terminal. The shell keeps running on the server.
    func stop() {
        currentFollow += 1
        latestCheck += 1
        detach()
        phase = .checking
    }

    private func detach() {
        if case .live(let controller) = phase { controller.stop() }
    }

    func check() async {
        latestCheck += 1
        let thisCheck = latestCheck
        let (client, sessionId) = (client, sessionId)
        let running = await asyncResult { try await client.ptyExists(sessionId) }
        guard thisCheck == latestCheck else { return }
        var shown: TerminalController?
        if case .live(let controller) = phase { shown = controller }
        switch SessionAttach(sessionId: sessionId, running: running, shown: shown.map { ($0.sessionId, $0.ended) }) {
        case .keep:
            if shown == nil, case .failure(let error) = running { phase = .failed(error.localizedDescription) }
        case .attach:
            detach()
            phase = .live(TerminalController(app: app, client: client, sessionId: sessionId))
        case .detach:
            detach()
            phase = .closed
        }
    }

    func open() {
        guard !opening else { return }
        opening = true
        openError = nil
        let followAtOpen = currentFollow
        Task { [client, app, workspaceId, prId] in
            defer { opening = false }
            do {
                try await app.withFreshCode {
                    try await client.startReviewShell(workspaceId: workspaceId, prId: prId)
                }
                // The tab may have gone off screen meanwhile; it checks when it returns.
                if followAtOpen == currentFollow { await check() }
            } catch {
                openError = error.localizedDescription
            }
        }
    }
}

struct ReviewTerminalTab: View {
    let context: ReviewTabContext

    private var model: ReviewTerminalModel {
        context.workspace.tabModels.get(context.pr.prId) {
            ReviewTerminalModel(client: context.client, app: context.app, workspaceId: context.workspace.id,
                                prId: context.pr.prId)
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            switch model.phase {
            case .checking:
                Text("Looking for the terminal…")
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            case .failed(let message):
                VStack(spacing: 8) {
                    Text(message).foregroundStyle(.red).textSelection(.enabled)
                    Button("Retry") { Task { await model.check() } }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            case .closed:
                warning
            case .live(let controller):
                Text("Not sandboxed: this shell runs as you, in code from this PR. Closing the tab leaves it "
                    + "running; type exit to end it.")
                    .font(.caption)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(8)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(Color.orange.opacity(0.12))
                Divider()
                // The poll can bring the shell up while the reader writes a
                // comment, whose next keys would then go to it.
                TerminalHost(controller: controller, takesFocus: !(NSApp.keyWindow?.firstResponder is NSText))
                    .id(ObjectIdentifier(controller))
            }
        }
        .task(id: context.isActive) {
            if context.isActive { await model.follow { context.workspace.page.pageVisible } }
        }
    }

    private var warning: some View {
        let pr = context.pr.pr
        return VStack(alignment: .leading, spacing: 12) {
            Text("Open a terminal in the checkout of \(pr.ref.displayRepo)#\(String(pr.ref.number))?").font(.headline)
            Text("The terminal is not sandboxed. It is a normal shell that runs as you, with your files, your "
                + "credentials and your network. The checkout holds code from this PR, and any of it you run "
                + "(install hooks, build scripts, tests) can use all of that. Your shell's own hooks, such as mise "
                + "or direnv, may act on the PR's files as soon as it opens. Only open it if you trust the author.")
                .fixedSize(horizontal: false, vertical: true)
            if let error = model.openError { Text(error).foregroundStyle(.red).textSelection(.enabled) }
            Button(model.opening ? "Opening…" : "Open terminal") { model.open() }
                .disabled(model.opening || !pr.checkoutReady)
                .help(pr.checkoutReady ? "" : "The PR isn't checked out yet")
        }
        .padding(16)
        .frame(maxWidth: 560, maxHeight: .infinity, alignment: .topLeading)
    }
}
