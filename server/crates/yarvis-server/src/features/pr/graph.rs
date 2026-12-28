//! A scratch graph of how a pull request's code fits together, built up by the
//! agent as it reads.
//!
//! Working out a review order means holding a shape in mind (this handler
//! calls that service, which writes to that table), and a model that only has
//! its own transcript to work from tends to lose track of the far end of a
//! chain by the time it reaches the near one. Writing the relationships down
//! as it goes gives it something to query back, and gives the caller a
//! structure to order steps from once the exploring is done.
//!
//! The graph is built fresh for each agent run rather than updated: it
//! describes the code at one commit, and re-deriving it is cheaper than
//! deciding whether a stored copy is still true. A guide keeps the finished
//! graph beside its steps, stamped with the same commit, to draw the change's
//! flow diagram.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

/// Most nodes kept for a diagram; past this it is a wall of boxes, not a picture.
pub const MAX_DIAGRAM_NODES: usize = 60;
/// A loose bound on the stored payload, about two and a half edges per node.
pub const MAX_DIAGRAM_EDGES: usize = 150;
/// Longest span a node may claim when matched against the diff. The span is
/// the model's word, so without a bound one node could cover a whole file and
/// take the highlight from any change in it. A longer span counts as its first
/// line.
pub const MAX_NODE_SPAN: i64 = 200;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphNode {
    pub id: String,
    /// What the node is: "endpoint", "function", "table", "component", ...
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<i64>,
    /// Last line of the code, when it spans more than `line`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_line: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Whether the pull request changes this code. Left out when that couldn't be checked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed: Option<bool>,
}

impl GraphNode {
    pub fn new(id: impl Into<String>, kind: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            kind: kind.into(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphEdge {
    pub from: String,
    pub to: String,
    /// How they relate: "calls", "imports", "reads", "writes", "renders", ...
    pub kind: String,
}

impl GraphEdge {
    pub fn new(from: impl Into<String>, to: impl Into<String>, kind: impl Into<String>) -> Self {
        Self {
            from: from.into(),
            to: to.into(),
            kind: kind.into(),
        }
    }
}

/// The graph as it is stored, in a guide (`pr_guides.graph`) or a verification report's flow.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GraphSnapshot {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NodeEdges {
    pub outgoing: Vec<GraphEdge>,
    pub incoming: Vec<GraphEdge>,
}

/// Inclusive line ranges, at the PR head, that a pull request adds or removes
/// lines at.
pub type LineRange = (i64, i64);

/// A repo-relative path as the diff names it. The model writes paths in its
/// own style, and `./src/a.ts` or `/src/a.ts` would otherwise never match the
/// diff.
fn normalize_graph_path(path: &str) -> String {
    let mut rest = path;
    loop {
        if let Some(stripped) = rest.strip_prefix("./") {
            rest = stripped;
        } else if let Some(stripped) = rest.strip_prefix('/') {
            rest = stripped;
        } else {
            return rest.to_string();
        }
    }
}

static HUNK_HEADER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,\d+)? @@").unwrap());

/// The head-side lines a unified diff touches: each added line, plus the line
/// a deletion sits before. Context lines are left out, since the hunk only
/// shows them for reading.
pub fn changed_line_ranges(patch: &str) -> Vec<LineRange> {
    let mut ranges: Vec<LineRange> = Vec::new();
    let mut mark = |line: i64| match ranges.last_mut() {
        Some(last) if line <= last.1 + 1 => last.1 = last.1.max(line),
        _ => ranges.push((line, line)),
    };
    let mut line: Option<i64> = None;
    for row in patch.split('\n') {
        if let Some(header) = HUNK_HEADER.captures(row) {
            line = header[1].parse().ok();
            continue;
        }
        // Before the first hunk, or "\ No newline at end of file".
        let Some(current) = line.filter(|_| !row.starts_with('\\')) else {
            continue;
        };
        if row.starts_with('+') {
            mark(current);
            line = Some(current + 1);
        } else if row.starts_with('-') {
            mark(current.max(1));
        } else {
            line = Some(current + 1);
        }
    }
    ranges
}

/// Nodes keep the order they were first recorded in, which the diagram's rows
/// follow.
#[derive(Debug, Clone, Default)]
pub struct CodeGraph {
    nodes: Vec<GraphNode>,
    index: HashMap<String, usize>,
    edges: Vec<GraphEdge>,
}

/// For a graph an agent answers with all at once, rather than recording it node by node.
impl From<GraphSnapshot> for CodeGraph {
    fn from(snapshot: GraphSnapshot) -> Self {
        let mut graph = Self::new();
        for node in snapshot.nodes {
            graph.add_node(node);
        }
        for edge in snapshot.edges {
            graph.add_edge(edge);
        }
        graph
    }
}

impl CodeGraph {
    pub fn new() -> Self {
        Self::default()
    }

    /// Merges rather than replaces: the agent often meets a node twice, once
    /// as a bare name in a caller and later with a file and a summary, and the
    /// second sighting should not erase what the first one established.
    pub fn add_node(&mut self, node: GraphNode) -> GraphNode {
        let merged = match self.index.get(&node.id) {
            Some(&i) => {
                let existing = &mut self.nodes[i];
                existing.kind = node.kind;
                // A new first line makes the old last line meaningless.
                if node.line.is_some() && node.end_line.is_none() {
                    existing.end_line = None;
                }
                merge(&mut existing.file, node.file);
                merge(&mut existing.line, node.line);
                merge(&mut existing.end_line, node.end_line);
                merge(&mut existing.summary, node.summary);
                merge(&mut existing.changed, node.changed);
                existing
            }
            None => {
                self.index.insert(node.id.clone(), self.nodes.len());
                self.nodes.push(node);
                self.nodes.last_mut().expect("just pushed")
            }
        };
        if let Some(file) = &merged.file {
            merged.file = Some(normalize_graph_path(file));
        }
        merged.clone()
    }

    /// `None` for an edge from a node to itself or one already recorded.
    pub fn add_edge(&mut self, edge: GraphEdge) -> Option<GraphEdge> {
        if edge.from == edge.to || self.edges.contains(&edge) {
            return None;
        }
        // An edge implies both ends exist, so a node named only here is
        // created as a placeholder for a later `record_node` to fill in.
        for id in [&edge.from, &edge.to] {
            if !self.index.contains_key(id) {
                self.index.insert(id.clone(), self.nodes.len());
                self.nodes.push(GraphNode::new(id.clone(), "unknown"));
            }
        }
        self.edges.push(edge.clone());
        Some(edge)
    }

    pub fn node(&self, id: &str) -> Option<&GraphNode> {
        self.index.get(id).map(|&i| &self.nodes[i])
    }

    /// Edges touching `id`, in either direction.
    pub fn edges_for(&self, id: &str) -> NodeEdges {
        NodeEdges {
            outgoing: self
                .edges
                .iter()
                .filter(|e| e.from == id)
                .cloned()
                .collect(),
            incoming: self.edges.iter().filter(|e| e.to == id).cloned().collect(),
        }
    }

    pub fn nodes(&self) -> &[GraphNode] {
        &self.nodes
    }

    pub fn edges(&self) -> &[GraphEdge] {
        &self.edges
    }

    /// Nodes nothing points at. These are where a review starts: the
    /// outermost edge of the change, an HTTP handler or a UI event, from which
    /// everything else is reached.
    pub fn entry_points(&self) -> Vec<&GraphNode> {
        // A graph with no edges has nothing to order yet, and calling every
        // isolated node an entry point would say the change is entirely
        // disconnected, which is a claim about the code, not about the graph.
        if self.edges.is_empty() {
            return Vec::new();
        }
        let pointed_at: HashSet<&str> = self.edges.iter().map(|e| e.to.as_str()).collect();
        self.nodes
            .iter()
            .filter(|n| !pointed_at.contains(n.id.as_str()))
            .collect()
    }

    /// The graph as stored for a diagram, cut to [`MAX_DIAGRAM_NODES`].
    ///
    /// A node counts as changed only when its file and lines overlap what the
    /// diff changes, keyed by path in `changed_lines`. The model's own
    /// `changed` flag is ignored, and so is a file name without lines on a
    /// real change. The lines are still the model's, so a misled agent can
    /// place a box on a real change under a misleading name, but not highlight
    /// code nothing touched.
    pub fn snapshot(&self, changed_lines: &HashMap<String, Vec<LineRange>>) -> GraphSnapshot {
        let touches_diff = |n: &GraphNode| {
            let (Some(file), Some(start)) = (&n.file, n.line) else {
                return false;
            };
            let end = match n.end_line {
                Some(end) if end > start && end - start <= MAX_NODE_SPAN => end,
                _ => start,
            };
            changed_lines
                .get(file)
                .is_some_and(|ranges| ranges.iter().any(|&(from, to)| from <= end && to >= start))
        };
        let marked: Vec<GraphNode> = self
            .nodes
            .iter()
            .map(|n| GraphNode {
                changed: Some(touches_diff(n)),
                ..n.clone()
            })
            .collect();
        // The change's own code is what the diagram is about, so it is kept
        // first and the surrounding flow fills what room is left.
        let kept: HashSet<&str> = marked
            .iter()
            .filter(|n| n.changed == Some(true))
            .chain(marked.iter().filter(|n| n.changed != Some(true)))
            .take(MAX_DIAGRAM_NODES)
            .map(|n| n.id.as_str())
            .collect();
        let edges = self
            .edges
            .iter()
            .filter(|e| kept.contains(e.from.as_str()) && kept.contains(e.to.as_str()))
            .take(MAX_DIAGRAM_EDGES)
            .cloned()
            .collect();
        GraphSnapshot {
            // Back in recording order, so the diagram's rows follow the exploration.
            nodes: marked
                .iter()
                .filter(|n| kept.contains(n.id.as_str()))
                .cloned()
                .collect(),
            edges,
        }
    }
}

/// A field the new sighting sets wins; one it leaves out keeps what was known.
fn merge<T>(into: &mut Option<T>, value: Option<T>) {
    if value.is_some() {
        *into = value;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, kind: &str) -> GraphNode {
        GraphNode::new(id, kind)
    }

    fn lines(entries: &[(&str, &[LineRange])]) -> HashMap<String, Vec<LineRange>> {
        entries
            .iter()
            .map(|(file, ranges)| (file.to_string(), ranges.to_vec()))
            .collect()
    }

    #[test]
    fn keeps_what_an_earlier_sighting_established() {
        let mut graph = CodeGraph::new();
        graph.add_node(GraphNode {
            file: Some("src/api.ts".into()),
            summary: Some("creates an order".into()),
            ..node("handler", "endpoint")
        });
        // A second sighting names the line but says nothing about the file,
        // and must not wipe out what was already known.
        let merged = graph.add_node(GraphNode {
            line: Some(42),
            ..node("handler", "endpoint")
        });
        assert_eq!(
            merged,
            GraphNode {
                file: Some("src/api.ts".into()),
                summary: Some("creates an order".into()),
                line: Some(42),
                ..node("handler", "endpoint")
            }
        );
    }

    #[test]
    fn creates_placeholders_for_nodes_named_only_by_an_edge() {
        let mut graph = CodeGraph::new();
        graph.add_edge(GraphEdge::new("a", "b", "calls"));
        assert_eq!(graph.node("a"), Some(&node("a", "unknown")));
        assert_eq!(graph.node("b"), Some(&node("b", "unknown")));
    }

    #[test]
    fn does_not_stack_duplicate_edges() {
        let mut graph = CodeGraph::new();
        assert!(graph.add_edge(GraphEdge::new("a", "b", "calls")).is_some());
        assert!(graph.add_edge(GraphEdge::new("a", "b", "calls")).is_none());
        assert_eq!(graph.edges().len(), 1);
    }

    // The same pair can relate in more than one way.
    #[test]
    fn keeps_edges_of_different_kinds_between_the_same_nodes() {
        let mut graph = CodeGraph::new();
        graph.add_edge(GraphEdge::new("a", "b", "calls"));
        graph.add_edge(GraphEdge::new("a", "b", "imports"));
        assert_eq!(graph.edges().len(), 2);
    }

    #[test]
    fn refuses_an_edge_from_a_node_to_itself() {
        let mut graph = CodeGraph::new();
        assert!(graph.add_edge(GraphEdge::new("a", "a", "calls")).is_none());
        assert!(graph.edges().is_empty());
    }

    #[test]
    fn reports_both_directions_around_a_node() {
        let mut graph = CodeGraph::new();
        graph.add_edge(GraphEdge::new("route", "service", "calls"));
        graph.add_edge(GraphEdge::new("service", "table", "writes"));
        assert_eq!(
            graph.edges_for("service"),
            NodeEdges {
                outgoing: vec![GraphEdge::new("service", "table", "writes")],
                incoming: vec![GraphEdge::new("route", "service", "calls")],
            }
        );
    }

    // The outside-in order a review wants starts from whatever nothing else
    // reaches: the HTTP handler, not the table it eventually writes.
    #[test]
    fn finds_the_outermost_nodes() {
        let mut graph = CodeGraph::new();
        graph.add_edge(GraphEdge::new("route", "service", "calls"));
        graph.add_edge(GraphEdge::new("service", "table", "writes"));
        let ids: Vec<&str> = graph.entry_points().iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids, ["route"]);
    }

    // Otherwise every isolated node would come back as an entry point, which
    // reads as a claim that the change is entirely disconnected.
    #[test]
    fn names_no_entry_points_before_any_relationship_is_recorded() {
        let mut graph = CodeGraph::new();
        graph.add_node(node("a", "function"));
        graph.add_node(node("b", "function"));
        assert!(graph.entry_points().is_empty());
    }

    #[test]
    fn finds_several_entry_points_when_a_change_has_more_than_one_way_in() {
        let mut graph = CodeGraph::new();
        graph.add_edge(GraphEdge::new("http", "service", "calls"));
        graph.add_edge(GraphEdge::new("cron", "service", "calls"));
        let mut ids: Vec<&str> = graph.entry_points().iter().map(|n| n.id.as_str()).collect();
        ids.sort();
        assert_eq!(ids, ["cron", "http"]);
    }

    #[test]
    fn drops_a_nodes_last_line_when_a_later_sighting_moves_its_first() {
        let mut graph = CodeGraph::new();
        graph.add_node(GraphNode {
            line: Some(5),
            end_line: Some(20),
            ..node("fn", "function")
        });
        let moved = graph.add_node(GraphNode {
            line: Some(40),
            ..node("fn", "function")
        });
        assert_eq!(moved.end_line, None);
    }

    #[test]
    fn strips_a_leading_dot_slash_or_slash_from_a_nodes_file() {
        let mut graph = CodeGraph::new();
        let mut file_of = |id: &str, file: &str| {
            graph
                .add_node(GraphNode {
                    file: Some(file.into()),
                    ..node(id, "function")
                })
                .file
                .unwrap()
        };
        assert_eq!(file_of("a", "./src/a.ts"), "src/a.ts");
        assert_eq!(file_of("b", "/src/b.ts"), "src/b.ts");
        assert_eq!(file_of("c", ".//src/c.ts"), "src/c.ts");
        // Only a leading prefix is stripped.
        assert_eq!(file_of("d", "src/./d.ts"), "src/./d.ts");
    }

    fn placed(id: &str, kind: &str, file: Option<&str>, line: Option<i64>) -> GraphNode {
        GraphNode {
            file: file.map(Into::into),
            line,
            ..node(id, kind)
        }
    }

    fn changed_flags(snapshot: &GraphSnapshot) -> Vec<bool> {
        snapshot.nodes.iter().map(|n| n.changed.unwrap()).collect()
    }

    #[test]
    fn snapshot_marks_a_node_changed_from_the_diff_not_the_models_claim() {
        let mut graph = CodeGraph::new();
        graph.add_node(GraphNode {
            changed: Some(false),
            ..placed("handler", "endpoint", Some("src/api.ts"), Some(12))
        });
        graph.add_node(GraphNode {
            changed: Some(true),
            ..placed("store", "function", Some("src/store.ts"), Some(3))
        });
        // No file to check the claim against, so it is not taken.
        graph.add_node(GraphNode {
            changed: Some(true),
            ..node("orders", "table")
        });
        let snapshot = graph.snapshot(&lines(&[("src/api.ts", &[(10, 14)])]));
        let flags: HashMap<&str, bool> = snapshot
            .nodes
            .iter()
            .map(|n| (n.id.as_str(), n.changed.unwrap()))
            .collect();
        assert_eq!(
            flags,
            HashMap::from([("handler", true), ("store", false), ("orders", false)])
        );
    }

    // A file name alone is the model's word too: an injected node can point at
    // a changed file to borrow its highlight.
    #[test]
    fn snapshot_does_not_mark_a_node_in_a_changed_file_whose_lines_the_diff_doesnt_touch() {
        let mut graph = CodeGraph::new();
        graph.add_node(GraphNode {
            changed: Some(true),
            ..placed("helper", "function", Some("src/api.ts"), Some(80))
        });
        graph.add_node(GraphNode {
            changed: Some(true),
            ..placed("unplaced", "function", Some("src/api.ts"), None)
        });
        let snapshot = graph.snapshot(&lines(&[("src/api.ts", &[(10, 14)])]));
        assert_eq!(changed_flags(&snapshot), [false, false]);
    }

    #[test]
    fn snapshot_matches_a_node_written_as_dot_slash_path_against_the_diffs_path() {
        let mut graph = CodeGraph::new();
        graph.add_node(placed(
            "handler",
            "endpoint",
            Some("./src/api.ts"),
            Some(12),
        ));
        let snapshot = graph.snapshot(&lines(&[("src/api.ts", &[(12, 12)])]));
        assert_eq!(snapshot.nodes[0].file.as_deref(), Some("src/api.ts"));
        assert_eq!(snapshot.nodes[0].changed, Some(true));
    }

    #[test]
    fn snapshot_marks_a_node_whose_span_takes_in_a_change_below_its_first_line() {
        let mut graph = CodeGraph::new();
        graph.add_node(GraphNode {
            end_line: Some(20),
            ..placed("fn", "function", Some("src/api.ts"), Some(5))
        });
        // An end before the start is read as a single line, not a span.
        graph.add_node(GraphNode {
            end_line: Some(1),
            ..placed("odd", "function", Some("src/api.ts"), Some(6))
        });
        // A span covering most of a file could take the highlight from any change in it.
        graph.add_node(GraphNode {
            end_line: Some(2 + MAX_NODE_SPAN),
            ..placed("whole-file", "function", Some("src/api.ts"), Some(1))
        });
        let snapshot = graph.snapshot(&lines(&[("src/api.ts", &[(6, 6), (18, 18)])]));
        assert_eq!(changed_flags(&snapshot), [true, true, false]);
    }

    #[test]
    fn snapshot_reaches_a_change_on_the_last_line_of_a_span_up_to_the_cap_and_no_further() {
        let mut graph = CodeGraph::new();
        let mut changed = HashMap::new();
        // Away from line 1, so the end is measured from the node's own first line.
        for span in [MAX_NODE_SPAN - 1, MAX_NODE_SPAN, MAX_NODE_SPAN + 1] {
            let file = format!("src/span{span}.ts");
            graph.add_node(GraphNode {
                end_line: Some(300 + span),
                ..placed(&format!("span-{span}"), "function", Some(&file), Some(300))
            });
            changed.insert(file, vec![(300 + span, 300 + span)]);
        }
        assert_eq!(
            changed_flags(&graph.snapshot(&changed)),
            [true, true, false]
        );
    }

    #[test]
    fn snapshot_keeps_changed_code_first_when_the_graph_is_too_big_to_draw() {
        let mut graph = CodeGraph::new();
        for i in 0..MAX_DIAGRAM_NODES {
            graph.add_node(placed(
                &format!("context-{i}"),
                "function",
                Some(&format!("src/context{i}.ts")),
                None,
            ));
        }
        graph.add_node(placed(
            "changed",
            "function",
            Some("src/changed.ts"),
            Some(1),
        ));
        graph.add_edge(GraphEdge::new("changed", "context-0", "calls"));
        let last = format!("context-{}", MAX_DIAGRAM_NODES - 1);
        graph.add_edge(GraphEdge::new("context-1", last.clone(), "calls"));

        let snapshot = graph.snapshot(&lines(&[("src/changed.ts", &[(1, 1)])]));
        let ids: Vec<&str> = snapshot.nodes.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(ids.len(), MAX_DIAGRAM_NODES);
        assert!(ids.contains(&"changed"));
        assert!(!ids.contains(&last.as_str()));
        // An edge to a node that was cut would point at nothing.
        assert_eq!(
            snapshot.edges,
            [GraphEdge::new("changed", "context-0", "calls")]
        );
    }

    #[test]
    fn snapshot_caps_the_edges_it_keeps() {
        let mut graph = CodeGraph::new();
        for from in 0..20 {
            for to in 0..20 {
                if from != to {
                    graph.add_edge(GraphEdge::new(
                        format!("n{from}"),
                        format!("n{to}"),
                        "calls",
                    ));
                }
            }
        }
        assert_eq!(
            graph.snapshot(&HashMap::new()).edges.len(),
            MAX_DIAGRAM_EDGES
        );
    }

    #[test]
    fn changed_line_ranges_takes_the_added_lines_and_where_a_deletion_sits_not_the_context() {
        let patch = [
            "@@ -1,5 +1,6 @@",
            " import a",
            "-import b",
            "+import c",
            "+import d",
            " ",
            " export {}",
            "@@ -20,4 +21,3 @@ function f() {",
            " one",
            "-two",
            " three",
            "\\ No newline at end of file",
        ]
        .join("\n");
        assert_eq!(changed_line_ranges(&patch), [(2, 3), (22, 22)]);
    }

    #[test]
    fn changed_line_ranges_reads_a_new_file_as_all_added() {
        assert_eq!(changed_line_ranges("@@ -0,0 +1,2 @@\n+a\n+b"), [(1, 2)]);
    }

    // A one-line side drops its count: "@@ -3 +3 @@" is the same as "-3,1 +3,1".
    #[test]
    fn changed_line_ranges_reads_hunk_headers_with_or_without_line_counts() {
        for header in [
            "@@ -3 +7 @@",
            "@@ -3,1 +7 @@",
            "@@ -3 +7,1 @@",
            "@@ -3,12 +7,10 @@ f()",
        ] {
            assert_eq!(
                changed_line_ranges(&format!("{header}\n-old\n+new")),
                [(7, 7)],
                "{header}"
            );
        }
    }

    #[test]
    fn changed_line_ranges_takes_only_a_header_at_the_start_of_a_line() {
        // A context line that quotes a header is still a context line.
        assert_eq!(
            changed_line_ranges("@@ -1,3 +1,3 @@\n x @@ -9 +50 @@\n+a"),
            [(2, 2)]
        );
        // Not a header: ",x" is not a count, so the rows below stay unread.
        for header in [
            "@@ -3,x +7 @@",
            "@@ -3 +7,x @@",
            "@@ -3, +7 @@",
            "@@ -3 +7, @@",
        ] {
            assert!(
                changed_line_ranges(&format!("{header}\n+a")).is_empty(),
                "{header}"
            );
        }
    }

    #[test]
    fn changed_line_ranges_skips_the_no_newline_marker() {
        let patch = "@@ -1,2 +1,2 @@\n-a\n\\ No newline at end of file\n+a\n\\ No newline at end of file\n+b";
        assert_eq!(changed_line_ranges(patch), [(1, 2)]);
    }

    #[test]
    fn changed_line_ranges_reads_multi_digit_line_numbers() {
        assert_eq!(
            changed_line_ranges("@@ -120,3 +345,4 @@\n ctx\n+new"),
            [(346, 346)]
        );
    }

    // Deleting a whole file leaves a hunk at line 0, which no node can sit on.
    #[test]
    fn changed_line_ranges_places_a_deletion_at_the_top_of_an_emptied_file_on_line_1() {
        assert_eq!(changed_line_ranges("@@ -1,2 +0,0 @@\n-a\n-b"), [(1, 1)]);
    }

    #[test]
    fn changed_line_ranges_ignores_rows_before_the_first_hunk() {
        assert_eq!(
            changed_line_ranges("+++ b/src/a.ts\n--- a/src/a.ts\n@@ -1 +1 @@\n+a"),
            [(1, 1)]
        );
    }
}
