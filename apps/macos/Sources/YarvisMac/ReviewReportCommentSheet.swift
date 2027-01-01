import SwiftUI
import YarvisClient

/// Picks parts of the verification report and posts them to the PR as one
/// comment. The server refuses the post when the text is no longer the one
/// shown, and the sheet then shows the new text.
struct ReviewReportCommentSheet: View {
    let client: YarvisClient
    let pr: ReviewPrModel
    @Environment(\.dismiss) private var dismiss
    @State private var picked: [String] = []
    @State private var preview: ReportCommentPreview?
    /// The parts `preview` was made for; nil while it is out of date.
    @State private var shownParts: [String]?
    /// Raised to read the same parts again.
    @State private var reads = 0
    @State private var readFailed = false
    @State private var error: String?
    @State private var busy = false
    @State private var posted = false

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Post parts of the report to \(pr.ref.displayRepo)#\(pr.ref.number)").font(.headline)
            Text("The parts you pick go up as one comment under your account, for anyone who can see the PR.")
                .font(.callout)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            if let preview { details(preview) } else if error == nil { Text("Reading the report…").foregroundStyle(.secondary) }
            if let error { Text(error).font(.caption).foregroundStyle(.red).textSelection(.enabled) }
            if posted { Text("Posted to PR").font(.caption).foregroundStyle(.green) }
            HStack {
                Spacer()
                if readFailed { Button("Try again") { error = nil; reads += 1 } }
                Button(posted ? "Close" : "Cancel") { dismiss() }.disabled(busy).keyboardShortcut(.cancelAction)
                if !posted {
                    Button(busy ? "Posting…" : "Post comment") { post() }
                        .disabled(busy || shownParts != picked || preview?.postable != true)
                }
            }
        }
        .padding(20)
        .frame(minWidth: 520, idealWidth: 640)
        .interactiveDismissDisabled(busy)
        .task(id: "\(reads):\(picked.joined(separator: ","))") { await load() }
    }

    @ViewBuilder
    private func details(_ preview: ReportCommentPreview) -> some View {
        if preview.available.isEmpty {
            Text("The report has nothing to post yet.").foregroundStyle(.secondary)
        } else {
            HStack(spacing: 16) {
                ForEach(preview.available, id: \.part) { part in
                    Toggle(part.label, isOn: Binding(get: { picked.contains(part.part) }, set: { pick(part.part, $0) }))
                }
            }
            .disabled(busy || posted)
        }
        if let notice = preview.notice { warning(notice) }
        if !preview.body.isEmpty, !picked.isEmpty, !readFailed {
            Text("THE COMMENT, EXACTLY AS IT WILL POST").font(.caption2).foregroundStyle(.secondary)
            ScrollView {
                // Verbatim, so its Markdown shows as it is sent.
                Text(verbatim: preview.body)
                    .font(.caption.monospaced())
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(8)
            }
            .frame(height: 320)
            .background(Color(nsColor: .textBackgroundColor), in: RoundedRectangle(cornerRadius: 6))
        }
        if let problem = preview.problem { warning(problem) }
    }

    private func warning(_ text: String) -> some View {
        Text(text).font(.caption).foregroundStyle(.orange).fixedSize(horizontal: false, vertical: true)
    }

    private func pick(_ part: String, _ on: Bool) {
        error = nil
        picked.removeAll { $0 == part }
        if on { picked.append(part) }
    }

    private func load() async {
        shownParts = nil
        readFailed = false
        let parts = picked
        do {
            let next = try await client.previewReportComment(workspaceId: pr.workspaceId, prId: pr.prId, parts: parts)
            guard !Task.isCancelled else { return }
            preview = next
            shownParts = parts
        } catch {
            guard !Task.isCancelled else { return }
            self.error = error.localizedDescription
            readFailed = true
        }
    }

    private func post() {
        guard let preview else { return }
        busy = true
        error = nil
        Task {
            do {
                try await client.postReportComment(workspaceId: pr.workspaceId, prId: pr.prId, parts: picked,
                                                   shown: preview.body)
                posted = true
            } catch {
                self.error = reportCommentFailure(error)
                if case YarvisError.http(status: 409, _, _) = error { reads += 1 }
            }
            // Shows the comment on the PR, also when it went up despite an error.
            pr.loadDetail(force: true)
            busy = false
        }
    }
}
