import Foundation
import Testing
@testable import YarvisClient

private func graph(_ edges: [(String, String)], extra: [String] = []) -> PrGuideGraph {
    var ids: [String] = []
    for id in edges.flatMap({ [$0.0, $0.1] }) + extra where !ids.contains(id) { ids.append(id) }
    return PrGuideGraph(nodes: ids.map { PrGraphNode(id: $0, kind: "function") },
                        edges: edges.map { PrGraphEdge(from: $0.0, to: $0.1, kind: "calls") })
}

@Suite struct FlowGraphLayoutTests {
    @Test func putsEachNodeRightOfEverythingThatReachesItByTheLongestRoute() {
        #expect(nodeColumns(graph([("route", "service"), ("service", "store"), ("route", "store")]))
            == ["route": 0, "service": 1, "store": 2])
    }

    @Test func doesntLetARetryBackToAnEarlierStepPushTheFlowToTheRight() {
        let edges = [("start", "validate"), ("validate", "save"), ("save", "validate"), ("save", "save"), ("save", "done")]
        #expect(nodeColumns(graph(edges, extra: ["x", "y", "z"]))
            == ["start": 0, "validate": 1, "save": 2, "done": 3, "x": 0, "y": 0, "z": 0])
    }

    @Test func startsACycleNothingLeadsIntoAtItsFirstNode() {
        #expect(nodeColumns(graph([("a", "b"), ("b", "a")])) == ["a": 0, "b": 1])
    }

    @Test func ignoresAnEdgeWithAnEndOutsideTheGraph() {
        var g = graph([], extra: ["a", "b"])
        g.edges += [PrGraphEdge(from: "a", to: "missing", kind: "calls"), PrGraphEdge(from: "missing", to: "b", kind: "calls")]
        #expect(nodeColumns(g) == ["a": 0, "b": 0])
    }

    @Test func placesBoxesByColumnStackingThoseThatShareOne() {
        let layout = FlowGraphLayout(graph([("route", "store"), ("route", "cache")]))
        #expect(layout.boxes.map { [$0.x, $0.y] } == [[0, 0], [380, 0], [380, 120]])
        #expect(layout.arrows == [FlowGraphArrow(from: 0, to: 1, label: "calls"), FlowGraphArrow(from: 0, to: 2, label: "calls")])
        #expect(layout.width == 620)
        #expect(layout.height == 200)
    }

    @Test func keepsModelWrittenLabelsToOneLineWithTheLocationUnderIt() {
        var node = PrGraphNode(id: "load\nfake.ts:1", kind: "fn\u{7}", file: "src/a.ts", line: 4, endLine: 9)
        #expect(flowNodeLabel(node).title == "load fake.ts:1 · fn")
        #expect(flowNodeLabel(node).location == "src/a.ts:4-9")
        node.endLine = 4
        #expect(flowNodeLabel(node).location == "src/a.ts:4")
        node.line = nil
        #expect(flowNodeLabel(node).location == "src/a.ts")
        // A right-to-left override would show the end of the path backwards.
        node.file = "src/\u{202E}st.a"
        #expect(flowNodeLabel(node).location == "src/st.a")
        node.file = nil
        #expect(flowNodeLabel(node).location == nil)
    }

    // The expected text is the same as in the web's `toMermaid` tests.
    @Test func writesMermaidWithLocationsArrowLabelsAndTheChangedSteps() {
        let nodes = [
            PrGraphNode(id: "POST /orders", kind: "endpoint"),
            PrGraphNode(id: "Valid?", kind: "decision", file: "src/a.ts", line: 3, endLine: 9, changed: true),
        ]
        let edges = [
            PrGraphEdge(from: "POST /orders", to: "Valid?", kind: "calls"),
            PrGraphEdge(from: "Valid?", to: "POST /orders", kind: ""),
            PrGraphEdge(from: "Valid?", to: "missing", kind: "yes"),
        ]
        #expect(graphMermaid(PrGuideGraph(nodes: nodes, edges: edges)) == """
            flowchart LR
              n0["POST /orders · endpoint"]
              n1["Valid? · decision<br/>src/a.ts:3-9"]
              n0 -->|"calls"| n1
              n1 --> n0
              classDef changed fill:#a5d8ff,stroke:#1971c2,color:#1e1e1e
              class n1 changed
            """)
    }

    @Test func keepsAMermaidLabelFromEndingItselfStartingMarkupOrAddingALine() {
        let node = PrGraphNode(id: "a\"]\nclick n0 \"x\" <img> #lt; `b`", kind: "fn")
        #expect(graphMermaid(PrGuideGraph(nodes: [node], edges: []))
            == "flowchart LR\n  n0[\"a#34;] click n0 #34;x#34; #60;img#62; #35;lt; #96;b#96; · fn\"]")
    }

    @Test func keepsAMermaidLabelFromHoldingADirective() {
        let node = PrGraphNode(id: "%%{init: 1}%%\\", kind: "fn")
        #expect(graphMermaid(PrGuideGraph(nodes: [node], edges: []))
            == "flowchart LR\n  n0[\"#37;#37;#123;init: 1#125;#37;#37;#92; · fn\"]")
    }
}
