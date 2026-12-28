/**
 * Lays out an agent's graph as a left-to-right flow diagram.
 *
 * The output is Excalidraw's element skeleton format, kept as plain data here
 * so the layout can be tested without loading Excalidraw itself, which needs a
 * canvas and is only fetched when the diagram is opened.
 */

import type { ExcalidrawElementSkeleton } from "@excalidraw/excalidraw/data/transform";
import type { ExcalidrawLinearElement } from "@excalidraw/excalidraw/element/types";

/*
 * The graph types mirror the server's `GraphNode`, `GraphEdge` and
 * `GraphSnapshot` (`server/crates/yarvis-server/src/features/pr/graph.rs`), the
 * way `guide.ts` mirrors the step types.
 */

/** What an agent recorded: a piece of code, or a step in a flow. */
export interface PrGraphNode {
  id: string;
  kind: string;
  file?: string;
  line?: number;
  endLine?: number;
  summary?: string;
  /** Whether the pull request changes this code. Left out when the server couldn't tell. */
  changed?: boolean;
}

export interface PrGraphEdge {
  from: string;
  to: string;
  kind: string;
}

export interface PrGuideGraph {
  nodes: PrGraphNode[];
  edges: PrGraphEdge[];
}

type LocalPoint = ExcalidrawLinearElement["points"][number];

const BOX_WIDTH = 240;
const BOX_HEIGHT = 80;
/** Wide enough for an edge's label to sit on its arrow between two columns. */
const COLUMN_GAP = 140;
const ROW_GAP = 40;
/**
 * How far from a box an arrow turns down to its lane. Neighbouring lanes turn
 * at different distances, so their lines don't run over each other.
 */
const LANE_TURN = 15;
const LANE_TURNS = 4;

/*
 * The change's own code stands out; the code around it recedes. These are
 * light-theme colours from Excalidraw's palette: its dark theme draws the
 * light colours and inverts the whole canvas, so dark-tuned colours would come
 * out flipped.
 */
const CHANGED_STYLE = { strokeColor: "#1971c2", backgroundColor: "#a5d8ff" } as const;
const CONTEXT_STYLE = { strokeColor: "#868e96", backgroundColor: "transparent" } as const;
const ARROW_COLOR = "#495057";

/**
 * Excalidraw's Helvetica, which is a system font. Its hand-drawn default is
 * fetched from a CDN, which the app's content security policy refuses.
 */
export const LABEL_FONT_FAMILY = 2;

/** Excalidraw's `ROUNDNESS.ADAPTIVE_RADIUS`, written out so this file loads no Excalidraw code. */
const ADAPTIVE_RADIUS = 3;

/**
 * The graph's edges without the ones that close a loop, such as a retry back
 * to an earlier step. An edge with an end outside the graph is left out too.
 */
function forwardEdges(graph: PrGuideGraph): PrGraphEdge[] {
  const leaving = new Map(graph.nodes.map((n) => [n.id, [] as PrGraphEdge[]]));
  for (const edge of graph.edges) {
    if (leaving.has(edge.to)) leaving.get(edge.from)?.push(edge);
  }
  const forward: PrGraphEdge[] = [];
  const onRoute = new Set<string>();
  const done = new Set<string>();
  const visit = (id: string) => {
    onRoute.add(id);
    for (const edge of leaving.get(id) ?? []) {
      if (onRoute.has(edge.to)) continue;
      forward.push(edge);
      if (!done.has(edge.to)) visit(edge.to);
    }
    onRoute.delete(id);
    done.add(id);
  };
  for (const node of graph.nodes) if (!done.has(node.id)) visit(node.id);
  return forward;
}

/**
 * Each node's column: how many hops it sits from the outermost code that calls
 * into it, taking the longest route so a node always lands to the right of
 * everything that reaches it. An edge that closes a loop doesn't count, since
 * a loop has no longest route.
 */
export function nodeColumns(graph: PrGuideGraph): Map<string, number> {
  const column = new Map(graph.nodes.map((n) => [n.id, 0]));
  const edges = forwardEdges(graph);
  for (let pass = 0; pass < graph.nodes.length; pass++) {
    let moved = false;
    for (const edge of edges) {
      const next = (column.get(edge.from) ?? 0) + 1;
      if (next > (column.get(edge.to) ?? 0)) {
        column.set(edge.to, next);
        moved = true;
      }
    }
    if (!moved) break;
  }
  return column;
}

/**
 * Model-written text kept to one line, so a newline in a name can't push the
 * real path down and put a made-up one in its place. Format characters go too:
 * a bidi override can make a path read as another one.
 */
const oneLine = (text: string) =>
  text
    .replace(/\p{Cf}/gu, "")
    .replace(/[\s\p{Cc}]+/gu, " ")
    .trim();

/** The steps in a file whose diff the server didn't have in full, so they may have changed unseen. */
export const uncheckedSteps = (graph: PrGuideGraph): string[] =>
  graph.nodes.filter((n) => n.file && n.changed === undefined).map((n) => oneLine(n.id));

/**
 * The box text: the node's name and kind, then its full path and lines. The
 * name is model-written, so the path sits under it where the reader can check
 * one against the other.
 */
function boxLabel(node: PrGraphNode): string {
  const file = node.file && oneLine(node.file);
  const lines =
    node.line && node.endLine && node.endLine > node.line
      ? `${node.line}-${node.endLine}`
      : node.line;
  const location = file && lines ? `${file}:${lines}` : file;
  return [`${oneLine(node.id)} · ${oneLine(node.kind)}`, location].filter(Boolean).join("\n");
}

/**
 * The graph as a Mermaid flowchart, for a report exported as Markdown. Ids are
 * generated, and the characters that could end a label, or start markup or a
 * `%%{…}%%` directive (which Mermaid reads even inside quotes), are written as
 * Mermaid's character codes, so model-written text stays text.
 */
export function toMermaid(graph: PrGuideGraph): string {
  const quoted = (text: string) => {
    const escaped = text.replace(/[#&"<>`\\%{}]/g, (c) => `#${c.charCodeAt(0)};`);
    return `"${escaped.replace(/\n/g, "<br/>")}"`;
  };
  const ids = new Map(graph.nodes.map((node, index) => [node.id, `n${index}`]));
  const lines = graph.nodes.map((node) => `  ${ids.get(node.id)}[${quoted(boxLabel(node))}]`);
  for (const edge of graph.edges) {
    const from = ids.get(edge.from);
    const to = ids.get(edge.to);
    if (!from || !to) continue;
    const label = oneLine(edge.kind);
    lines.push(`  ${from} -->${label ? `|${quoted(label)}|` : ""} ${to}`);
  }
  const changed = graph.nodes.filter((n) => n.changed).map((n) => ids.get(n.id));
  if (changed.length > 0) {
    lines.push(
      `  classDef changed fill:${CHANGED_STYLE.backgroundColor},stroke:${CHANGED_STYLE.strokeColor},color:#1e1e1e`,
      `  class ${changed.join(",")} changed`,
    );
  }
  return ["flowchart LR", ...lines].join("\n");
}

type Point = { x: number; y: number };

/**
 * Whether a straight arrow between two boxes would run through a box: one it
 * passes on the way, or, going back to an earlier column, its own two.
 */
function crossesABox(start: Point, end: Point, boxes: Point[]): boolean {
  if (end.x <= start.x) return true;
  const lineY = (x: number) => start.y + ((end.y - start.y) * (x - start.x)) / (end.x - start.x);
  return boxes.some((box) => {
    if (box.x <= start.x || box.x + BOX_WIDTH >= end.x) return false;
    const left = lineY(box.x);
    const right = lineY(box.x + BOX_WIDTH);
    return Math.max(left, right) >= box.y && Math.min(left, right) <= box.y + BOX_HEIGHT;
  });
}

/**
 * Excalidraw element skeletons for the graph, ready for
 * `convertToExcalidrawElements`. Nodes are boxes in columns by
 * {@link nodeColumns}; edges are arrows bound to the boxes at either end, so
 * dragging a box in the diagram drags its arrows with it. An arrow is straight
 * unless that would cross a box; then it goes through the gaps between columns
 * and along a lane of its own below every box.
 */
export function toExcalidrawSkeleton(graph: PrGuideGraph): ExcalidrawElementSkeleton[] {
  const columns = nodeColumns(graph);
  const rowsUsed = new Map<number, number>();
  const boxes = new Map<string, { id: string; x: number; y: number }>();
  const elements: ExcalidrawElementSkeleton[] = [];

  graph.nodes.forEach((node, index) => {
    const column = columns.get(node.id) ?? 0;
    const row = rowsUsed.get(column) ?? 0;
    rowsUsed.set(column, row + 1);
    // Generated rather than taken from the graph, whose ids are model-written free text.
    const box = {
      id: `node-${index}`,
      x: column * (BOX_WIDTH + COLUMN_GAP),
      y: row * (BOX_HEIGHT + ROW_GAP),
    };
    boxes.set(node.id, box);
    elements.push({
      type: "rectangle",
      ...box,
      width: BOX_WIDTH,
      height: BOX_HEIGHT,
      roundness: { type: ADAPTIVE_RADIUS },
      ...(node.changed ? CHANGED_STYLE : CONTEXT_STYLE),
      fillStyle: "solid",
      strokeStyle: node.changed ? "solid" : "dashed",
      label: { text: boxLabel(node), fontSize: 14, fontFamily: LABEL_FONT_FAMILY },
    });
  });

  const placed = [...boxes.values()];
  const bottom = Math.max(0, ...placed.map((box) => box.y)) + BOX_HEIGHT;
  let lanes = 0;
  for (const edge of graph.edges) {
    const from = boxes.get(edge.from);
    const to = boxes.get(edge.to);
    if (!from || !to) continue;
    // Excalidraw binds the arrow's ends to the boxes but keeps the points it is
    // given, so it has to be drawn from one box's right edge to the other's left.
    const start = { x: from.x + BOX_WIDTH, y: from.y + BOX_HEIGHT / 2 };
    const end = { x: to.x, y: to.y + BOX_HEIGHT / 2 };
    const width = end.x - start.x;
    const height = end.y - start.y;
    let points: [number, number][] | undefined;
    if (crossesABox(start, end, placed)) {
      const turn = LANE_TURN * (1 + (lanes % LANE_TURNS));
      lanes += 1;
      const lane = bottom + lanes * ROW_GAP - start.y;
      points = [
        [0, 0],
        [turn, 0],
        [turn, lane],
        [width - turn, lane],
        [width - turn, height],
        [width, height],
      ];
    }
    elements.push({
      type: "arrow",
      ...start,
      ...(points ? { points: points as LocalPoint[] } : { width, height }),
      strokeColor: ARROW_COLOR,
      start: { id: from.id },
      end: { id: to.id },
      label: { text: oneLine(edge.kind), fontSize: 12, fontFamily: LABEL_FONT_FAMILY },
    });
  }
  return elements;
}
