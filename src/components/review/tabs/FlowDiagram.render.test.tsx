import { describe, expect, it, spyOn } from "bun:test";
import { createElement } from "react";
import { drawnNodes } from "../../../test/flowGraph";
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
  it("draws a flow's graph, counts the steps the PR changes and names the unchecked ones", async () => {
    const { host, unmount } = await mountForInteraction(
      createElement(FlowDiagram, {
        flow: {
          title: "How an order is saved",
          explanation: "POST /orders validates, then writes.",
          mermaid: "",
          graph: {
            nodes: [
              { id: "POST /orders", kind: "endpoint", file: "src/api.ts", changed: false },
              { id: "validateOrder()", kind: "function", changed: true },
              { id: "saveOrder()", kind: "function", file: "src/save.ts", line: 3 },
            ],
            edges: [{ from: "POST /orders", to: "validateOrder()", kind: "calls" }],
          },
        },
      }),
    );
    try {
      await waitFor(() => drawnNodes(host) !== null, "the diagram");
      expect(drawnNodes(host)).toEqual(["POST /orders", "validateOrder()", "saveOrder()"]);
      const text = textOf(host.innerHTML);
      expect(text).toContain("How an order is saved");
      expect(text).toContain("POST /orders validates, then writes.");
      expect(text).toContain("3 steps, 1 on lines this pull request changes");
      expect(text).toContain("their file is missing or cut short: saveOrder().");
      expect(text).toContain("It can be incomplete or wrong");
      expect(text).not.toContain("Mermaid source");
    } finally {
      unmount();
    }
  });

  it("draws the new graph when a check is run again, also after one that failed", async () => {
    const flowOf = (id: string) => {
      const graph = { nodes: [{ id, kind: "function" }], edges: [] };
      return createElement(FlowDiagram, {
        flow: { title: "F", explanation: "", mermaid: "", graph },
      });
    };
    const quiet = spyOn(console, "error").mockImplementation(() => {});
    const { host, rerender, unmount } = await mountForInteraction(flowOf("first()"));
    try {
      await waitFor(() => drawnNodes(host)?.[0] === "first()", "the first graph");
      rerender(flowOf("throws"));
      await waitFor(() => textOf(host.innerHTML).includes("could not be drawn"), "the failure");
      rerender(flowOf("second()"));
      await waitFor(() => drawnNodes(host)?.[0] === "second()", "the second graph");
    } finally {
      unmount();
      quiet.mockRestore();
    }
  });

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
