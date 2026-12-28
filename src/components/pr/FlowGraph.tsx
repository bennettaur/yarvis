import { Component, lazy, type ReactNode, Suspense } from "react";
import type { PrGuideGraph } from "../../lib/pr/flowDiagram";
import LoadingIndicator from "../LoadingIndicator";

const PrFlowDiagram = lazy(() => import("./PrFlowDiagram"));

/**
 * Keeps a diagram that fails, a chunk that won't load or Excalidraw throwing
 * on odd model-written data, from taking the rest of the review down with it.
 */
class DiagramBoundary extends Component<{ children: ReactNode }, { failed: boolean }> {
  state = { failed: false };

  static getDerivedStateFromError() {
    return { failed: true };
  }

  componentDidCatch(error: unknown) {
    console.error("[pr] flow diagram failed:", error);
  }

  render() {
    if (this.state.failed) {
      return <p className="text-xs text-red-400">The diagram could not be drawn.</p>;
    }
    return this.props.children;
  }
}

/** An agent's graph of a pull request's flow, drawn, with what a reader should know before trusting it. */
export default function FlowGraph({ graph }: { graph: PrGuideGraph }) {
  return (
    <>
      <p className="mb-2 text-xs text-zinc-500">
        Drawn by the review agent from what it read in this pull request. It can be incomplete or
        wrong, and its labels come from code the author wrote.
      </p>
      {/* Keyed by its content: Excalidraw reads a graph only as it mounts, and a failure sticks. */}
      <DiagramBoundary key={JSON.stringify(graph)}>
        <Suspense
          fallback={
            <LoadingIndicator label="Loading the diagram…" className="text-xs text-zinc-500" />
          }
        >
          <PrFlowDiagram graph={graph} />
        </Suspense>
      </DiagramBoundary>
    </>
  );
}
