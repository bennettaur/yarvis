/// Whether a path names a markdown file, which diff views and the editor can also show rendered.
public func isMarkdownPath(_ path: String) -> Bool {
    let lower = path.lowercased()
    return lower.hasSuffix(".md") || lower.hasSuffix(".markdown")
}
