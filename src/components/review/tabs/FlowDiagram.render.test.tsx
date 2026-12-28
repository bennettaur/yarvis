import { describe, expect, it } from "bun:test";
import { createElement } from "react";
import { drawnNodes } from "../../../test/flowGraph";
import { mountForInteraction, renderToHtml, textOf, waitFor } from "../../../test/render";
import FlowDiagram from "./FlowDiagram";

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
              { id: "POST /orders", kind: "endpoint", changed: false },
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
