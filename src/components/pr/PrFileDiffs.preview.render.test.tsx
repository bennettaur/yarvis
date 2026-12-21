import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import type { PrFile, PrRef } from "../../lib/pr/types";
import {
  prFile as file,
  resetPrCache,
  setPrFileContent,
  setPrFiles,
  stubPrFiles,
} from "../../test/prFiles";
import { mountForInteraction, waitFor } from "../../test/render";
import { prFileAnchorId } from "./shared";

stubPrFiles();
afterAll(resetPrCache);

// Imported after the shared stub so its usePrFiles mock is in place.
const { default: PrFileDiffs } = await import("./PrFileDiffs");

const prRef: PrRef = { provider: "github", owner: "octo", repo: "repo", number: 1 };
const patch = ["@@ -1,1 +1,1 @@", "-# Old", "+# New title"].join("\n");

let cleanup: (() => void) | null = null;
afterEach(() => {
  cleanup?.();
  cleanup = null;
});

async function mountDiffs(data: PrFile[], headSha: string | null = "abc123") {
  setPrFiles(data, { headSha });
  const mounted = await mountForInteraction(
    createElement(PrFileDiffs, { prRef, viewed: new Set<string>(), onToggleViewed: () => {} }),
  );
  cleanup = mounted.unmount;
  return mounted.host;
}

const header = (path: string) =>
  document.getElementById(prFileAnchorId(prRef, path))?.querySelector("summary") as HTMLElement;
const button = (root: HTMLElement, label: string) =>
  [...root.querySelectorAll("button")].find((b) => b.textContent === label);

/**
 * Clicks a control in a file's header. happy-dom folds a `<details>` as the
 * click bubbles through it, before React's root listener has run the
 * handler's `preventDefault`; a browser waits for the dispatch to finish. So
 * the default is cancelled on the button here, as it ends up in a browser.
 * `DiffPreviewToggle`'s own test checks the handler does cancel it.
 */
function clickInHeader(target: HTMLElement | undefined) {
  target?.addEventListener("click", (e) => e.preventDefault(), { once: true });
  target?.click();
}

describe("PrFileDiffs markdown preview", () => {
  it("offers a preview only on markdown files that still exist at the head", async () => {
    await mountDiffs([
      file("README.md", { patch }),
      file("gone.md", { patch, status: "removed" }),
      file("app.ts", { patch }),
    ]);

    expect(button(header("README.md"), "Preview")).toBeDefined();
    expect(button(header("gone.md"), "Preview")).toBeUndefined();
    expect(button(header("app.ts"), "Preview")).toBeUndefined();
  });

  // Without a head commit there is no version of the file to read.
  it("offers no preview when the PR has no head commit", async () => {
    await mountDiffs([file("README.md", { patch })], null);
    expect(button(header("README.md"), "Preview")).toBeUndefined();
  });

  it("switches between the rendered file and its diff, keeping the file open", async () => {
    setPrFileContent("# New title\n\nSome **text**.");
    const host = await mountDiffs([file("README.md", { patch })]);
    const details = document.getElementById(
      prFileAnchorId(prRef, "README.md"),
    ) as HTMLDetailsElement;

    clickInHeader(button(header("README.md"), "Preview"));
    await waitFor(() => host.querySelector("[data-markdown-preview]") != null, "the preview");

    expect(details.open).toBe(true);
    expect(host.querySelector("[data-markdown-preview] h1")?.textContent).toBe("New title");
    expect(button(header("README.md"), "Whole file")).toBeUndefined();

    clickInHeader(button(header("README.md"), "Diff"));
    await waitFor(() => host.querySelector("[data-markdown-preview]") == null, "the diff");

    expect(host.querySelector("[data-markdown-preview]")).toBeNull();
    expect(details.textContent).toContain("# Old");
  });
});
