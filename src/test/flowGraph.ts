import { mock } from "bun:test";
import { createElement } from "react";
import type { PrGuideGraph } from "../lib/pr/flowDiagram";

// Excalidraw needs a real canvas, which happy-dom does not have, so the lazy
// chunk is replaced with a stand-in that shows what it was handed. It throws
// on a node named "throws", so the error boundary can be tested. Import this
// file before the component under test.
mock.module("../components/pr/PrFlowDiagram", () => ({
  default: ({ graph }: { graph: PrGuideGraph }) => {
    if (graph.nodes.some((n) => n.id === "throws")) throw new Error("diagram broke");
    return createElement("div", { "data-diagram": graph.nodes.map((n) => n.id).join(",") });
  },
}));

/** The ids of the nodes the stand-in was handed, or null while no diagram is drawn. */
export const drawnNodes = (host: ParentNode) =>
  host.querySelector("[data-diagram]")?.getAttribute("data-diagram")?.split(",") ?? null;
