import { afterEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { mountForInteraction, renderToHtml } from "../../test/render";
import { DiffPreviewToggle, MarkdownPreview } from "./MarkdownPreview";

const parse = (html: string) => {
  const host = document.createElement("div");
  host.innerHTML = html;
  return host;
};

describe("MarkdownPreview", () => {
  it("renders the markdown rather than showing its source", async () => {
    const host = parse(
      await renderToHtml(createElement(MarkdownPreview, { content: "# Title\n\n- one\n- two" })),
    );
    expect(host.querySelector("h1")?.textContent).toBe("Title");
    expect(host.querySelectorAll("li").length).toBe(2);
  });

  // The file is whatever the branch's author wrote, so raw HTML in it must not
  // become live markup, and an image must not be fetched just by rendering.
  it("renders no raw HTML and fetches no images", async () => {
    const host = parse(
      await renderToHtml(
        createElement(MarkdownPreview, {
          content: '<b id="raw">bold</b>\n\n![pixel](https://tracker.example/p.gif)',
        }),
      ),
    );
    expect(host.querySelector("#raw")).toBeNull();
    expect(host.querySelector("img")).toBeNull();
  });

  it("says so when the file is empty", async () => {
    const html = await renderToHtml(createElement(MarkdownPreview, { content: "  \n" }));
    expect(html).toContain("This file is empty.");
  });
});

describe("DiffPreviewToggle", () => {
  let cleanup: (() => void) | null = null;
  afterEach(() => {
    cleanup?.();
    cleanup = null;
  });

  // In the PR review the header is a `<summary>`: a click that reached it, or
  // whose default ran, would fold the file.
  it("reports the chosen mode and keeps the click from reaching the header", async () => {
    const chosen: boolean[] = [];
    const cancelled: boolean[] = [];
    let headerClicks = 0;
    const mounted = await mountForInteraction(
      createElement(
        "div",
        { onClick: () => headerClicks++ },
        createElement(DiffPreviewToggle, { preview: false, onChange: (v) => chosen.push(v) }),
      ),
    );
    cleanup = mounted.unmount;
    // Added after React's own root listener, so it sees the event once the handler has run.
    mounted.host.addEventListener("click", (e) => cancelled.push(e.defaultPrevented));
    const buttons = [...mounted.host.querySelectorAll("button")];
    expect(buttons.map((b) => b.getAttribute("aria-pressed"))).toEqual(["true", "false"]);

    buttons[1].click();
    buttons[0].click();

    expect(chosen).toEqual([true, false]);
    expect(headerClicks).toBe(0);
    expect(cancelled).toEqual([true, true]);
  });
});
