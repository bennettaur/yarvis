import { useEffect, useState } from "react";
import { uncheckedSteps } from "../../../lib/pr/flowDiagram";
import type { VerificationFlow } from "../../../lib/reviewWorkspaces/verification";
import FlowGraph from "../../pr/FlowGraph";

/** The only Mermaid diagrams drawn; anything else is shown as source only. */
const FLOWCHART = /^(flowchart|graph)\s/;

/**
 * Mermaid, loaded on first use and configured once. The source it draws comes
 * from an agent that read the PR's code, so it runs in strict mode (labels
 * escaped, no click handlers), and a diagram's own directives can't lower that.
 */
let mermaidReady: Promise<typeof import("mermaid").default> | null = null;
function loadMermaid() {
  mermaidReady ??= import("mermaid").then(({ default: mermaid }) => {
    mermaid.initialize({
      startOnLoad: false,
      securityLevel: "strict",
      htmlLabels: false,
      theme: "dark",
    });
    return mermaid;
  });
  return mermaidReady;
}

/** Mermaid needs a fresh element id for every render. */
let renders = 0;

/** Model-written Mermaid as SVG, shown through an `<img>` where it can neither run script nor load anything. */
async function renderSvg(source: string): Promise<string> {
  const mermaid = await loadMermaid();
  renders += 1;
  const id = `verification-flow-${renders}`;
  try {
    const { svg } = await mermaid.render(id, source);
    return svg;
  } finally {
    // A failed render can leave its scratch element in the page.
    document.getElementById(`d${id}`)?.remove();
  }
}

const svgUrl = (svg: string) => `data:image/svg+xml;charset=utf-8,${encodeURIComponent(svg)}`;

/** The report's flow section: the diagram and what it shows. */
export default function FlowDiagram({ flow }: { flow: VerificationFlow }) {
  const { graph } = flow;
  if (!graph) return <MermaidFlow flow={flow} />;
  const changed = graph.nodes.filter((n) => n.changed).length;
  const unchecked = uncheckedSteps(graph);
  return (
    <div className="space-y-2">
      <p className="text-sm font-medium text-zinc-200">{flow.title}</p>
      <p className="text-xs text-zinc-400">{flow.explanation}</p>
      <p className="text-xs text-zinc-400">
        {graph.nodes.length} {graph.nodes.length === 1 ? "step" : "steps"}, {changed} on lines this
        pull request changes (solid blue).
      </p>
      {unchecked.length > 0 && (
        <p className="text-xs text-amber-300">
          Not checked, because the diff of their file is missing or cut short:{" "}
          {unchecked.join(", ")}.
        </p>
      )}
      <FlowGraph graph={graph} />
    </div>
  );
}

/** A report from before flows were graphs: its Mermaid drawn, with the source to fall back on. */
function MermaidFlow({ flow }: { flow: VerificationFlow }) {
  const [svg, setSvg] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const source = flow.mermaid;

  useEffect(() => {
    let live = true;
    setSvg(null);
    setError(null);
    if (!source) return;
    if (!FLOWCHART.test(source)) {
      setError("The diagram isn't a flowchart, so it isn't drawn.");
      return;
    }
    renderSvg(source)
      .then((out) => live && setSvg(out))
      .catch((e) => live && setError(e instanceof Error ? e.message : String(e)));
    return () => {
      live = false;
    };
  }, [source]);

  return (
    <div className="space-y-2">
      <p className="text-sm font-medium text-zinc-200">{flow.title}</p>
      <p className="text-xs text-zinc-400">{flow.explanation}</p>
      {svg && (
        <img
          src={svgUrl(svg)}
          alt={flow.title}
          className="max-w-full rounded border border-zinc-800 bg-zinc-950 p-2"
        />
      )}
      {error && <p className="text-xs text-amber-300">Couldn't draw the diagram: {error}</p>}
      {flow.tooLarge && (
        <p className="text-xs text-amber-300">
          The diagram was too large to draw, so it was left out.
        </p>
      )}
      {source && (
        <details className="text-xs text-zinc-500">
          <summary className="cursor-pointer">Mermaid source</summary>
          <pre className="mt-1 overflow-x-auto whitespace-pre rounded bg-zinc-950 p-2 font-mono text-[11px] text-zinc-400">
            {source}
          </pre>
        </details>
      )}
    </div>
  );
}
