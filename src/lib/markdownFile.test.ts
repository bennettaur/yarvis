import { describe, expect, it } from "bun:test";
import { isMarkdownPath } from "./markdownFile";

describe("isMarkdownPath", () => {
  it("recognises markdown extensions in any case", () => {
    expect(isMarkdownPath("README.md")).toBe(true);
    expect(isMarkdownPath("docs/guide.markdown")).toBe(true);
    expect(isMarkdownPath("CHANGELOG.MD")).toBe(true);
  });

  it("rejects other files, including ones that only contain .md", () => {
    expect(isMarkdownPath("src/app.ts")).toBe(false);
    expect(isMarkdownPath("notes.md.bak")).toBe(false);
    expect(isMarkdownPath("md")).toBe(false);
  });
});
