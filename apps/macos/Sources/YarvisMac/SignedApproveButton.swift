import AppKit
import SwiftUI
import YarvisClient

/// Approves a PR with a security key, in the browser. It never marks the PR
/// approved itself: coming back to the app reads the PR from the server again.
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
            switch signedApprovalButton(pr.ref, status: status, page: bar.signingPage, head: pr.mergePin.head,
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
        .sheet(item: $signing) { signing in
            SignInBrowserSheet(ref: pr.ref, page: signing.page, head: signing.head) { openedBrowser = true }
        }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            guard openedBrowser else { return }
            openedBrowser = false
            pr.loadDetail(force: true)
            pr.loadStack(force: true)
            pr.invalidateLastReview()
        }
    }
}

private struct SignInBrowserSheet: View {
    let ref: PrRef
    let page: URL
    let head: String
    let onOpen: () -> Void
    @Environment(\.dismiss) private var dismiss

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
            LabeledContent("Commit") { Text(head).font(.caption.monospaced()).textSelection(.enabled) }
            Text("There, paste the PR's link into the box on the PRs page, check the commit is this one, and click "
                + "Approve with key.")
                .font(.caption).foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            HStack {
                Spacer()
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
                Button("Open in browser") {
                    onOpen()
                    openWebLink(page)
                    dismiss()
                }
            }
        }
        .padding(20)
        .frame(width: 460)
    }
}
