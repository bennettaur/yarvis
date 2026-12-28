import { describe, expect, it } from "bun:test";
import { createElement } from "react";
import { mountForInteraction, renderToHtml, textOf, waitFor } from "../../../test/render";
import FlowDiagram from "./FlowDiagram";

/** The SVG Mermaid drew for `mermaid`, read back out of the image it is shown in. */
async function drawnSvg(mermaid: string): Promise<Document> {
  const { host, unmount } = await mountForInteraction(
    createElement(FlowDiagram, { flow: { title: "Flow", explanation: "", mermaid } }),
  );
  try {
    await waitFor(() => host.querySelector("img") !== null, "the drawn diagram");
    const src = host.querySelector("img")?.getAttribute("src") ?? "";
    const prefix = "data:image/svg+xml;charset=utf-8,";
    expect(src.startsWith(prefix)).toBe(true);
    const svg = decodeURIComponent(src.slice(prefix.length));
    return new DOMParser().parseFromString(svg, "image/svg+xml") as unknown as Document;
  } finally {
    unmount();
  }
}

describe("FlowDiagram", () => {
  it("draws a flowchart as an image, its labels as SVG text", async () => {
    const svg = await drawnSvg('flowchart LR\n  a["POST /orders"] -->|valid| b[("orders")]');
    expect(svg.documentElement.textContent).toContain("POST /orders");
    expect(svg.documentElement.textContent).toContain("valid");
    expect(svg.querySelector("foreignObject")).toBeNull();
  });

  it("keeps strict mode when the diagram asks for less, and draws markup as text", async () => {
    const svg = await drawnSvg(
      [
        "flowchart LR",
        '  %%{init: {"securityLevel": "loose", "htmlLabels": true, "imageLabels": true}}%%',
        '  a["<img src=x onerror=alert(1)><script>alert(2)</script>"] --> b',
        '  click a href "javascript:alert(3)"',
        "  click b call alert(4)",
      ].join("\n"),
    );
    expect(svg.documentElement.textContent).toContain("<script>");
    const elements = Array.from(svg.querySelectorAll("*"));
    const names = elements.map((el) => el.tagName.toLowerCase());
    for (const tag of ["script", "img", "image", "foreignobject", "a"]) {
      expect(names).not.toContain(tag);
    }
    const attributes = elements.flatMap((el) => Array.from(el.attributes));
    expect(attributes.filter((a) => /^on/i.test(a.name))).toEqual([]);
    expect(attributes.filter((a) => /javascript:/i.test(a.value))).toEqual([]);
  });

  it("draws nothing that isn't a flowchart, and still shows its source", async () => {
    const html = await renderToHtml(
      createElement(FlowDiagram, {
        flow: {
          title: "How an order is saved",
          explanation: "POST /orders validates, then writes.",
          mermaid: 'sequenceDiagram\n  a->>b: "hi"',
        },
      }),
    );
    const text = textOf(html);
    expect(text).toContain("How an order is saved");
    expect(text).toContain("POST /orders validates, then writes.");
    expect(text).toContain("The diagram isn't a flowchart");
    expect(text).toContain("sequenceDiagram");
    expect(html).not.toContain("<img");
  });

  it("shows only the explanation when there was no flow to draw", async () => {
    const html = await renderToHtml(
      createElement(FlowDiagram, {
        flow: { title: "No flow to draw", explanation: "Docs only.", mermaid: "" },
      }),
    );
    expect(textOf(html)).toContain("Docs only.");
    expect(html).not.toContain("Mermaid source");
    expect(html).not.toContain("Couldn't draw");
  });
});
