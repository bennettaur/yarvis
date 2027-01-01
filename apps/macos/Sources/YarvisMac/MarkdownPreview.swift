import SwiftUI

/// The switch between a markdown file's source (its diff, or the editor) and
/// its preview, on the file's header.
struct DiffPreviewPicker: View {
    @Binding var preview: Bool
    var sourceLabel = "Diff"

    var body: some View {
        Picker("", selection: $preview) {
            Text(sourceLabel).tag(false)
            Text("Preview").tag(true)
        }
        .pickerStyle(.segmented)
        .labelsHidden()
        .fixedSize()
        .controlSize(.small)
    }
}

/// A markdown file, rendered: a diff's new version, or the editor's text.
/// Someone else may have written it, so it goes through `MarkdownText` like model output: images show as their
/// alt text rather than being fetched, and only http(s) links open.
struct MarkdownPreview: View {
    let content: String
    /// Off where the preview sits inside a list that already scrolls.
    var scrolls = true

    var body: some View {
        if content.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            Text("This file is empty.")
                .font(.caption)
                .foregroundStyle(.secondary)
                .padding(10)
                .frame(maxWidth: .infinity, alignment: .leading)
        } else if scrolls {
            ScrollView { rendered }
        } else {
            rendered
        }
    }

    private var rendered: some View {
        MarkdownText(content)
            .textSelection(.enabled)
            .padding(.horizontal, 16)
            .padding(.vertical, 10)
            .frame(maxWidth: .infinity, alignment: .leading)
    }
}
