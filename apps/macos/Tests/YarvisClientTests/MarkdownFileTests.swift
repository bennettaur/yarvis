import Testing
@testable import YarvisClient

@Suite struct MarkdownFileTests {
    @Test func markdownExtensionsInAnyCaseArePreviewable() {
        #expect(isMarkdownPath("README.md"))
        #expect(isMarkdownPath("docs/guide.markdown"))
        #expect(isMarkdownPath("CHANGELOG.MD"))
    }

    @Test func otherFilesAreNot() {
        #expect(!isMarkdownPath("src/app.ts"))
        #expect(!isMarkdownPath("notes.md.bak"))
        #expect(!isMarkdownPath("md"))
    }
}
