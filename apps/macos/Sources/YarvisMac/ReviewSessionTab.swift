import AppKit
import SwiftUI
import YarvisClient

/// The agent session of the Yarvis workspace a PR is connected to: the same
/// PTY the Workspaces page shows, unlike the read-only Ask Claude. It follows
/// the session only while its tab is on screen, since the attached client
/// that typed last sets the terminal's size for everyone.
/// `ReviewTerminalModel` follows its shell the same way; keep the two in step.
@MainActor @Observable
final class ReviewSessionModel: ReviewTabModel {
    private let client: YarvisClient
    private unowned let app: AppModel
    let workspaceId: String

    enum Phase {
        case checking
        case live(TerminalController)
        case stopped(WorkspaceDetail)
        case failed(String)
    }

    private(set) var phase = Phase.checking
    private(set) var starting = false
    var startError: String?
    /// Only the latest check may set the phase, so one sent before a start
    /// can't answer "stopped" after it.
    private var latestCheck = 0
    /// Which `follow` is current, so one that ends late can't detach the next.
    private var currentFollow = 0

    init(client: YarvisClient, app: AppModel, workspaceId: String) {
        self.client = client
        self.app = app
        self.workspaceId = workspaceId
    }

    private var sessionId: String { WorkspaceSummary.agentSessionId(workspaceId: workspaceId) }

    /// Attaches while the session runs and says when it doesn't, until the
    /// calling task is cancelled. Later checks run only while `pageVisible`.
    func follow(pageVisible: () -> Bool) async {
        currentFollow += 1
        let thisFollow = currentFollow
        await check()
        while !Task.isCancelled {
            // As often as the workspace page checks the same session.
            try? await Task.sleep(for: .seconds(4))
            if !Task.isCancelled, pageVisible() { await check() }
        }
        if thisFollow == currentFollow { stop() }
    }

    /// Lets go of the terminal. The session keeps running on the server.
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
        let (client, sessionId, workspaceId) = (client, sessionId, workspaceId)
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
            let workspace = await asyncResult { try await client.workspace(id: workspaceId, viewing: false) }
            guard thisCheck == latestCheck else { return }
            detach()
            switch workspace {
            case .success(let workspace): phase = .stopped(workspace)
            case .failure(let error): phase = .failed(error.localizedDescription)
            }
        }
    }

    func start(_ workspace: WorkspaceDetail) {
        guard !starting else { return }
        starting = true
        startError = nil
        let followAtStart = currentFollow
        Task { [client, app] in
            defer { starting = false }
            do {
                try await app.withFreshCode {
                    try await client.startAgentSession(workspace: workspace.summaryRow, harness: nil)
                }
                // The tab may have gone off screen meanwhile; it checks when it returns.
                if followAtStart == currentFollow { await check() }
            } catch {
                startError = error.localizedDescription
            }
        }
    }
}

struct ReviewSessionTab: View {
    let context: ReviewTabContext
    let workspaceId: String
    let workspaceName: String

    private var model: ReviewSessionModel {
        context.workspace.tabModels.get(workspaceId) {
            ReviewSessionModel(client: context.client, app: context.app, workspaceId: workspaceId)
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            switch model.phase {
            case .checking:
                Text("Looking for the workspace's session…")
                    .foregroundStyle(.secondary)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            case .failed(let message):
                VStack(spacing: 8) {
                    Text(message).foregroundStyle(.red).textSelection(.enabled)
                    Button("Retry") { Task { await model.check() } }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            case .stopped(let workspace):
                stopped(workspace)
            case .live(let controller):
                header
                Divider()
                // The poll can bring the session up while the reader writes a
                // comment, whose next keys would then go to the agent.
                TerminalHost(controller: controller, takesFocus: !(NSApp.keyWindow?.firstResponder is NSText))
                    .id(ObjectIdentifier(controller))
            }
        }
        .task(id: context.isActive) {
            if context.isActive { await model.follow { context.workspace.page.pageVisible } }
        }
    }

    private var header: some View {
        HStack(alignment: .top, spacing: 12) {
            Text("The “\(workspaceName)” workspace's own session: it can edit that workspace's files and run "
                + "commands there. Closing this tab leaves it running.")
                .font(.caption)
                .fixedSize(horizontal: false, vertical: true)
            Spacer()
            openWorkspace.controlSize(.small)
        }
        .padding(8)
        .background(Color.green.opacity(0.12))
    }

    private var openWorkspace: some View {
        Button("Open workspace") { context.app.openWorkspace(id: workspaceId) }
            .help("Jump to the “\(workspaceName)” workspace")
    }

    private func stopped(_ workspace: WorkspaceDetail) -> some View {
        VStack(spacing: 8) {
            Text(workspace.isActive
                ? "No agent session is running in the “\(workspace.name)” workspace."
                : "The “\(workspace.name)” workspace can't run a session now. Its status is “\(workspace.status)”.")
                .foregroundStyle(.secondary)
            HStack {
                if workspace.isActive {
                    Button(model.starting ? "Starting…" : "Start session") { model.start(workspace) }
                        .disabled(model.starting)
                        .help("Start your default agent in the workspace's folder")
                }
                openWorkspace
            }
            if let error = model.startError { Text(error).foregroundStyle(.red).textSelection(.enabled) }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}
