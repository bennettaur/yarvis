import AppKit
import SwiftUI
import YarvisClient

/// Approves a PR with a security key, in the browser. It never marks the PR
/// approved itself: once the browser was opened, each return to the app reads
/// the PR from the server again, until the sheet is closed.
struct SignedApproveButton: View {
    let pr: any PrProviderSource
    let bar: ReviewPrBarModel
    let status: PrUiStatus
    /// The commit on screen at the click. The page can reload to a newer one
    /// behind the sheet, which the user hasn't read.
    @State private var signing: Signing?
    @State private var openedBrowser = false

    private struct Signing: Identifiable {
        let page: URL
        let head: String
        var id: String { head }
    }

    var body: some View {
        // A container that stays put, so the sheet and the re-read survive the
        // button hiding.
        HStack(spacing: 0) {
            switch signedApprovalState(pr.ref, status: status, page: bar.signingPage, head: pr.mergePin.head,
                                       refusal: pr.mergePin.refusal) {
            case .hidden:
                EmptyView()
            case .disabled(let reason):
                Button("Approve with key") {}.disabled(true).help(reason)
            case .ready(let page, let head):
                Button("Approve with key") { signing = Signing(page: page, head: head) }
                    .disabled(bar.busy)
                    .help("Sign an approval of this commit with your security key, and set it to squash-merge if "
                        + "the base branch's rules allow")
            }
        }
        .sheet(item: $signing, onDismiss: { openedBrowser = false }) { signing in
            BrowserSigningSheet(client: pr.client, ref: pr.ref, page: signing.page, head: signing.head,
                                opened: $openedBrowser)
        }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            guard openedBrowser else { return }
            pr.loadDetail(force: true)
            pr.loadStack(force: true)
            pr.invalidateLastReview()
        }
    }
}

private struct BrowserSigningSheet: View {
    let client: YarvisClient
    let ref: PrRef
    let page: URL
    let head: String
    @Binding var opened: Bool
    /// The PR read for this sheet. The page's own copy can stay at an older
    /// commit on purpose, so it can't say whether the PR has moved.
    @State private var latest: PrDetail?
    @State private var readError: String?
    @State private var checking = true
    @State private var opening: Task<Void, Never>?
    @Environment(\.dismiss) private var dismiss

    private var moved: String? {
        latest.flatMap { SecurityKeyRules.movedWarning(signing: head, latest: $0.headSha) }
    }

    private func check() async {
        checking = true
        defer { checking = false }
        do {
            latest = try await client.prDetail(ref)
            readError = nil
        } catch {
            readError = error.localizedDescription
        }
    }

    /// Reads the PR once more first, since it can be pushed to while the
    /// user compares the commit.
    private func openBrowser() {
        opening = Task {
            await check()
            guard !Task.isCancelled, readError == nil, moved == nil else { return }
            opened = true
            openWebLink(page)
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Approve with a security key").font(.headline)
            Text("A key signs only for the web address it was added on, so you sign in your browser, at "
                + "\(page.absoluteString).")
                .fixedSize(horizontal: false, vertical: true)
            LabeledContent("Pull request") {
                HStack(spacing: 4) {
                    Text(prLabel(ref)).textSelection(.enabled)
                    if let link = ref.webURL { CopyButton(text: link.absoluteString, help: "Copy the PR's link") }
                }
            }
            LabeledContent("Commit") {
                HStack(spacing: 4) {
                    Text(head).font(.caption.monospaced()).textSelection(.enabled)
                    CopyButton(text: head, help: "Copy the commit's SHA")
                }
            }
            if let base = latest?.baseRef, !base.isEmpty {
                LabeledContent("Merges into") { Text(base).textSelection(.enabled) }
            }
            if let moved {
                Text(moved).foregroundStyle(.red).fixedSize(horizontal: false, vertical: true)
            } else {
                Text(SecurityKeyRules.signingEffect).fixedSize(horizontal: false, vertical: true)
                Text("There, paste the PR's link into the box on the PRs page, check the commit is this one, and "
                    + "click Approve with key.")
                    .font(.caption).foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            ErrorLine(text: readError)
            HStack {
                Spacer()
                if moved == nil {
                    Button(checking ? "Checking…" : "Open in browser") { openBrowser() }.disabled(checking)
                }
                Button(opened ? "Done" : "Cancel") {
                    // `onDisappear` can wait for the closing animation.
                    opening?.cancel()
                    dismiss()
                }
                .keyboardShortcut(.cancelAction)
            }
        }
        .padding(20)
        .frame(width: 500)
        .task { await check() }
        .onDisappear { opening?.cancel() }
    }
}
