import Foundation
import Testing
@testable import YarvisClient

private func patch(_ s: String) -> JSONValue { parseOmniPatchLine(s)! }

private func spec(_ s: String) -> JSONValue {
    try! JSONDecoder().decode(JSONValue.self, from: Data(s.utf8))
}

@Suite struct OmniPatchTests {
    @Test func addBuildsALayoutFromNothing() throws {
        var s = JSONValue.emptyOmniSpec
        try s.applyOmniPatch(patch(#"{"op":"add","path":"/root","value":"main"}"#))
        try s.applyOmniPatch(patch(#"{"op":"add","path":"/elements/main","value":{"type":"Row","props":{},"children":["t"]}}"#))
        try s.applyOmniPatch(patch(#"{"op":"add","path":"/elements/t","value":{"type":"Tasks","props":{"height":300},"children":[]}}"#))
        #expect(s.isOmniSpecWithContent)
        #expect(s.omniRoot == "main")
        #expect(s.omniElement("main") == OmniElement(type: "Row", children: ["t"]))
        #expect(s.omniElement("t")?.fixedHeight == 300)
    }

    @Test func addMakesMissingParentsArraysOrObjectsByTheNextSegment() throws {
        var s = JSONValue.object([:])
        try s.applyOmniPatch(patch(#"{"op":"add","path":"/state/items/0","value":"a"}"#))
        try s.applyOmniPatch(patch(#"{"op":"add","path":"/state/user/name","value":"b"}"#))
        #expect(s == spec(#"{"state":{"items":["a"],"user":{"name":"b"}}}"#))
    }

    @Test func addSplicesIntoArraysAndReplaceOverwrites() throws {
        var s = spec(#"{"elements":{"r":{"children":["a","c"]}}}"#)
        try s.applyOmniPatch(patch(#"{"op":"add","path":"/elements/r/children/1","value":"b"}"#))
        try s.applyOmniPatch(patch(#"{"op":"add","path":"/elements/r/children/-","value":"d"}"#))
        #expect(s.value(at: "/elements/r/children") == spec(#"["a","b","c","d"]"#))
        try s.applyOmniPatch(patch(#"{"op":"replace","path":"/elements/r/children/0","value":"z"}"#))
        #expect(s.value(at: "/elements/r/children") == spec(#"["z","b","c","d"]"#))
    }

    @Test func removeMoveAndCopy() throws {
        var s = spec(#"{"elements":{"a":{"type":"Text"},"b":{"type":"Divider"}},"list":[1,2,3]}"#)
        try s.applyOmniPatch(patch(#"{"op":"remove","path":"/elements/b"}"#))
        try s.applyOmniPatch(patch(#"{"op":"remove","path":"/list/1"}"#))
        try s.applyOmniPatch(patch(#"{"op":"remove","path":"/nothing/here"}"#))
        try s.applyOmniPatch(patch(#"{"op":"copy","from":"/elements/a","path":"/elements/c"}"#))
        try s.applyOmniPatch(patch(#"{"op":"move","from":"/elements/a","path":"/elements/d"}"#))
        #expect(s == spec(#"{"elements":{"c":{"type":"Text"},"d":{"type":"Text"}},"list":[1,3]}"#))
    }

    @Test func escapedPointerSegments() throws {
        var s = JSONValue.object([:])
        try s.applyOmniPatch(patch(#"{"op":"add","path":"/a~1b/c~0d","value":true}"#))
        #expect(s == spec(#"{"a/b":{"c~d":true}}"#))
    }

    @Test func aValueInTheWayIsReplacedButATestThatDoesntMatchFails() throws {
        var s = spec(#"{"root":"main"}"#)
        try s.applyOmniPatch(patch(#"{"op":"add","path":"/root/x","value":1}"#))
        #expect(s == spec(#"{"root":{"x":1}}"#))
        var scalar = JSONValue.string("main")
        #expect(throws: OmniPatchError.notAContainer("/x")) {
            try scalar.applyOmniPatch(patch(#"{"op":"add","path":"/x","value":1}"#))
        }
        #expect(throws: OmniPatchError.testFailed("/root")) {
            try s.applyOmniPatch(patch(#"{"op":"test","path":"/root","value":"other"}"#))
        }
    }

    @Test func moveAndCopyFromAMissingPathChangeNothing() throws {
        let original = spec(#"{"elements":{"a":{"type":"Text"}}}"#)
        var s = original
        try s.applyOmniPatch(patch(#"{"op":"move","from":"/elements/gone","path":"/elements/b"}"#))
        try s.applyOmniPatch(patch(#"{"op":"copy","from":"/elements/gone","path":"/elements/b"}"#))
        try s.applyOmniPatch(patch(#"{"op":"move","from":"","path":"/elements/b"}"#))
        try s.applyOmniPatch(patch(#"{"op":"copy","path":"/elements/b"}"#))
        #expect(s == original)
    }

    @Test func arrayIndexesAppendAtTheEndAndAreDroppedPastIt() throws {
        var s = spec(#"{"list":["a"]}"#)
        try s.applyOmniPatch(patch(#"{"op":"replace","path":"/list/1","value":"b"}"#))
        try s.applyOmniPatch(patch(#"{"op":"replace","path":"/list/-","value":"c"}"#))
        try s.applyOmniPatch(patch(#"{"op":"add","path":"/list/3","value":"d"}"#))
        #expect(s.value(at: "/list") == spec(#"["a","b","c","d"]"#))
        for bad in [#"{"op":"add","path":"/list/5","value":"x"}"#,
                    #"{"op":"add","path":"/list/-/name","value":"x"}"#,
                    #"{"op":"replace","path":"/list/9","value":"x"}"#,
                    #"{"op":"replace","path":"/list/999999999999","value":"x"}"#,
                    #"{"op":"replace","path":"/list/99999999999999999999999","value":"x"}"#,
                    #"{"op":"add","path":"/list/abc","value":"x"}"#,
                    #"{"op":"replace","path":"/list/-1","value":"x"}"#,
                    #"{"op":"add","path":"/list/999999999999/name","value":"x"}"#] {
            let p = patch(bad)
            #expect(throws: OmniPatchError.badIndex(p["path"]!.stringValue!)) { try s.applyOmniPatch(p) }
        }
        #expect(s.value(at: "/list") == spec(#"["a","b","c","d"]"#))
        try s.applyOmniPatch(patch(#"{"op":"add","path":"/list/4/name","value":"e"}"#))
        #expect(s.value(at: "/list/4") == spec(#"{"name":"e"}"#))
    }

    @Test func theRootPointerNamesTheEmptyKey() throws {
        var s = JSONValue.object([:])
        try s.applyOmniPatch(patch(#"{"op":"add","path":"/","value":1}"#))
        #expect(s == .object(["": .number(1)]))
        try s.applyOmniPatch(patch(#"{"op":"replace","path":"","value":2}"#))
        #expect(s == .object(["": .number(2)]))
    }

    @Test func aMatchingTestChangesNothingAndAMissingValueIsNull() throws {
        var s = spec(#"{"root":"m","n":{"a":[1,2]}}"#)
        try s.applyOmniPatch(patch(#"{"op":"test","path":"/n","value":{"a":[1,2]}}"#))
        try s.applyOmniPatch(patch(#"{"op":"test","path":"/missing"}"#))
        #expect(s == spec(#"{"root":"m","n":{"a":[1,2]}}"#))
        try s.applyOmniPatch(patch(#"{"op":"add","path":"/x"}"#))
        #expect(s["x"] == .null)
    }

    @Test func aNullOnThePathIsReplaced() throws {
        var s = spec(#"{"elements":{"a":{"props":null}},"list":[null]}"#)
        try s.applyOmniPatch(patch(#"{"op":"add","path":"/elements/a/props/title","value":"T"}"#))
        try s.applyOmniPatch(patch(#"{"op":"replace","path":"/list/0/0","value":1}"#))
        #expect(s == spec(#"{"elements":{"a":{"props":{"title":"T"}}},"list":[[1]]}"#))
    }

    @Test func onlyObjectsWithAnOpAndAPathArePatchLines() {
        #expect(parseOmniPatchLine(#"  {"op":"remove","path":"/a"}  "#) != nil)
        #expect(parseOmniPatchLine(#"{"op":"","path":"/a"}"#) == nil)
        #expect(parseOmniPatchLine(#"{"path":"/a"}"#) == nil)
        #expect(parseOmniPatchLine(#"{"op":"add"}"#) == nil)
        #expect(parseOmniPatchLine("{not json") == nil)
        #expect(parseOmniPatchLine("Here's your layout.") == nil)
    }
}

@Suite struct OmniStreamParserTests {
    @Test func splitsProseFromFencedAndBarePatchesAcrossChunks() {
        var parser = OmniStreamParser()
        var pieces: [OmniStreamParser.Piece] = []
        for chunk in ["Here is a ", "layout.\n```spec\n{\"op\":\"add\",\"path\":\"/root\",", "\"value\":\"m\"}\n",
                      "not a patch\n```\n", "Done.\r\n", "{\"op\":\"remove\",\"path\":\"/x\"}"] {
            pieces += parser.push(chunk)
        }
        pieces += parser.flush()
        #expect(pieces == [
            .text("Here is a layout.\n"),
            .patch(patch(#"{"op":"add","path":"/root","value":"m"}"#)),
            .text("Done.\r\n"),
            .patch(patch(#"{"op":"remove","path":"/x"}"#)),
        ])
    }

    @Test func lineBreaksAndBlankLinesAreKept() {
        var parser = OmniStreamParser()
        let pushed = parser.push("one\n\n   \ntwo\nthree")
        #expect(pushed == [.text("one\n"), .text("\n"), .text("   \n"), .text("two\n")])
        let rest = parser.flush()
        #expect(rest == [.text("three")])
    }

    @Test func aFenceLeftOpenStillYieldsItsLastPatchOnFlush() {
        var parser = OmniStreamParser()
        var pieces = parser.push("```spec\nprose inside a fence is dropped\n")
        pieces += parser.push(#"{"op":"add","path":"/root","value":"m"}"#)
        #expect(pieces.isEmpty)
        pieces += parser.flush()
        #expect(pieces == [.patch(patch(#"{"op":"add","path":"/root","value":"m"}"#))])
    }

    @Test func aLineBreakSplitAcrossChunks() {
        var parser = OmniStreamParser()
        var pieces = parser.push("Done.\r")
        pieces += parser.push("\nNext")
        pieces += parser.push("\n")
        // The carriage return stays, as json-render passes the raw line on.
        #expect(pieces == [.text("Done.\r\n"), .text("Next\n")])
    }
}

@Suite struct OmniPromptTests {
    @Test func aFirstRequestAsksForRootFirst() {
        let prompt = omniUserPrompt("my tasks", currentSpec: nil)
        #expect(prompt.hasPrefix("my tasks\n\nRemember: Output /root first,"))
        #expect(omniUserPrompt("x", currentSpec: .emptyOmniSpec) == omniUserPrompt("x", currentSpec: nil))
    }

    @Test func aFollowUpCarriesTheLayoutLikeJSONStringify() {
        let current = spec(#"{"root":"m","elements":{"m":{"type":"Grid","props":{"columns":2,"gap":4.5},"children":[]}}}"#)
        #expect(omniUserPrompt("add chat", currentSpec: current) == """
            CURRENT UI STATE (already loaded, DO NOT recreate existing elements):
            ```
            {
              "elements": {
                "m": {
                  "children": [],
                  "props": {
                    "columns": 2,
                    "gap": 4.5
                  },
                  "type": "Grid"
                }
              },
              "root": "m"
            }
            ```

            USER REQUEST: add chat

            Output ONLY the JSON Patch lines needed for the change.
            """)
    }

    @Test func stringsAreEscapedAsJavaScriptDoes() {
        #expect(JSONValue.string("a\"b\\c\nd\u{01}/é").jsonStringified(indent: 2) == #""a\"b\\c\nd\u0001/é""#)
    }

    @Test func historyIsCappedAndTheNewTurnGoesLast() throws {
        let history = (0..<20).map { OmniMessage(role: $0 % 2 == 0 ? "user" : "assistant", content: "\($0)") }
        let messages = try omniRequestMessages(history: history, prompt: "next", currentSpec: nil)
        #expect(messages.count == omniMaxHistoryMessages + 1)
        #expect(messages.first?.content == "8")
        #expect(messages.last?.role == "user")
        #expect(messages.last?.content.hasPrefix("next") == true)
    }

    @Test func turnsAlternateFromTheUsersAndUnansweredOrOversizedOnesAreLeftOut() throws {
        func m(_ role: String, _ content: String) -> OmniMessage { OmniMessage(role: role, content: content) }
        let long = String(repeating: "😀", count: omniMaxMessageLength / 2 + 1)
        let history = [
            m("assistant", "stray"),
            m("user", "patch-only build"),
            m("user", "first"), m("assistant", "one"),
            m("user", "failed build"),
            m("user", long), m("assistant", "long one"),
            m("user", "second"), m("assistant", long),
            m("user", "third"), m("assistant", "three"),
        ]
        let messages = try omniRequestMessages(history: history, prompt: "next", currentSpec: nil)
        #expect(messages.dropLast().map(\.content) == ["first", "one", "third", "three"])
        #expect(messages.map(\.role) == ["user", "assistant", "user", "assistant", "user"])
    }

    @Test func aTurnTheServerWouldRefuseIsNotSent() {
        // UTF-16 units, as the server's limit counts them: "😀" is two.
        let prompt = String(repeating: "😀", count: omniMaxMessageLength / 2)
        #expect(throws: OmniRequestError.tooLong) {
            try omniRequestMessages(history: [], prompt: prompt, currentSpec: nil)
        }
        let big = JSONValue.object([
            "root": .string("m"),
            "elements": .object(["m": .object(["type": .string("Text"),
                                               "props": .object(["text": .string(String(repeating: "x", count: 40_000))])])]),
        ])
        #expect(throws: OmniRequestError.tooLong) {
            try omniRequestMessages(history: [], prompt: "add chat", currentSpec: big)
        }
    }
}

@Suite struct OmniPropTests {
    private let state = spec(#"{"user":{"name":"Ana","age":30,"admin":true,"tags":["a",null,2]},"n":null}"#)

    @Test func stateAndBindStateReadTheSpecState() {
        #expect(omniResolveProp(spec(#"{"$state":"/user/name"}"#), state: state) == .string("Ana"))
        #expect(omniResolveProp(spec(#"{"$bindState":"/user/age"}"#), state: state) == .number(30))
        #expect(omniResolveProp(spec(#"{"$state":"/missing"}"#), state: state) == nil)
        #expect(omniResolveProp(spec(#"{"$state":"/n"}"#), state: state) == .null)
    }

    @Test func templatesFillFromStateAsJavaScriptStringsThem() {
        let t = spec(#"{"$template":"${/user/name} (${user/age}) ${user/admin} [${user/tags}] ${n}${missing} ${} ${x"}"#)
        #expect(omniResolveProp(t, state: state) == .string("Ana (30) true [a,,2]  ${} ${x"))
    }

    @Test func repeatAndComputedExpressionsResolveToNothing() {
        for expr in [#"{"$item":"name"}"#, #"{"$index":true}"#, #"{"$bindItem":"x"}"#,
                     #"{"$computed":"f"}"#] {
            #expect(omniResolveProp(spec(expr), state: state) == nil)
        }
    }

    @Test(arguments: [
        (#"{"$value":{"$state":"/user/age"},"gte":18}"#, true),
        (#"{"$value":{"$template":"${/user/name}"},"eq":"Ana"}"#, true),
        (#"{"$value":0}"#, false),
        (#"{"$state":"/user/admin"}"#, true),
        (#"{"$state":"/user/admin","not":true}"#, false),
        (#"{"$state":"/missing"}"#, false),
        (#"{"$state":"/n","eq":null}"#, true),
        (#"{"$state":"/missing","eq":null}"#, false),
        (#"{"$state":"/user/name","neq":"Ana"}"#, false),
        (#"{"$state":"/user/age","eq":{"$state":"/user/age"}}"#, true),
        (#"{"$state":"/user/tags","eq":["a",null,2]}"#, false),
        (#"{"$state":"/user/age","gt":30}"#, false),
        (#"{"$state":"/user/age","lt":31}"#, true),
        (#"{"$state":"/user/age","lte":29}"#, false),
        (#"{"$state":"/user/name","neq":"Bob"}"#, true),
        (#"{"$state":"/user/age","gt":29}"#, true),
        (#"{"$state":"/user/age","gte":30}"#, true),
        (#"{"$state":"/user/age","gte":31}"#, false),
        (#"{"$state":"/user/age","lt":30}"#, false),
        (#"{"$state":"/user/age","lte":30}"#, true),
        (#"{"$state":"/user/name","gt":1}"#, false),
        (#"{"$index":true,"eq":0}"#, false),
        (#"[{"$state":"/user/admin"},{"$state":"/n"}]"#, false),
        (#"{"$and":[true,{"$or":[false,{"$state":"/user/admin"}]}]}"#, true),
        (#"{"$or":[]}"#, false),
        ("{}", true),
        ("false", false),
    ])
    func aConditionPicksThenOrElse(_ condition: String, _ holds: Bool) {
        let prop = spec(#"{"$cond":\#(condition),"$then":{"$state":"/user/name"},"$else":"no"}"#)
        #expect(omniResolveProp(prop, state: state) == .string(holds ? "Ana" : "no"))
    }

    @Test func aConditionJsonRenderCantReadResolvesToNothing() {
        for condition in ["null", #""yes""#, #"{"$and":true}"#, #"{"$or":[null]}"#, #"{"$state":1}"#, "[true]"] {
            #expect(omniResolveProp(spec(#"{"$cond":\#(condition),"$then":"a","$else":"b"}"#), state: state) == nil)
        }
    }

    @Test func nestedValuesResolveAndElementsUseTheState() throws {
        let value = spec(#"{"a":[{"$state":"/user/name"},{"$item":"x"}],"b":{"$item":"x"},"c":1}"#)
        #expect(omniResolveProp(value, state: state) == spec(#"{"a":["Ana",null],"c":1}"#))
        let s = spec(#"""
            {"root":"h","state":{"title":"Today"},
             "elements":{"h":{"type":"Heading","props":{"text":{"$template":"${title}!"},"level":{"$item":"l"}}}}}
            """#)
        let element = try #require(s.omniElement("h"))
        #expect(element.string("text") == "Today!")
        #expect(element.props["level"] == nil)
    }
}

@Suite struct OmniBoundsTests {
    private func layout(_ elements: [String: (String, [String])], root: String = "r") -> JSONValue {
        .object([
            "root": .string(root),
            "elements": .object(elements.mapValues {
                .object(["type": .string($0.0), "props": .object([:]), "children": .array($0.1.map { .string($0) })])
            }),
        ])
    }

    private func count(_ node: OmniRenderNode) -> Int { 1 + node.children.map(count).reduce(0, +) }
    private func depth(_ node: OmniRenderNode) -> Int { 1 + (node.children.map(depth).max() ?? 0) }

    @Test func loopsAndMissingChildrenAreLeftOutAndRepeatsAreKept() throws {
        let s = layout(["r": ("Row", ["a", "a", "gone", "r"]), "a": ("Column", ["r", "b"]), "b": ("Tasks", [])])
        let tree = try #require(s.omniRenderTree())
        #expect(tree.children.map(\.key) == ["a", "a"])
        #expect(tree.children[0].children.map(\.key) == ["b"])
    }

    @Test func depthAndSizeAreBounded() throws {
        // Every level names the next one four times: 4^20 nodes unbounded.
        var elements: [String: (String, [String])] = [:]
        for i in 0..<20 { elements["l\(i)"] = ("Column", Array(repeating: "l\(i + 1)", count: 4)) }
        elements["l20"] = ("Tasks", [])
        let tree = try #require(layout(elements, root: "l0").omniRenderTree())
        #expect(count(tree) == omniMaxRenderNodes)
        // Breadth first: the levels near the top are complete.
        #expect(tree.children.count == 4 && tree.children.allSatisfy { $0.children.count == 4 })

        var chain: [String: (String, [String])] = [:]
        for i in 0..<40 { chain["c\(i)"] = ("Column", ["c\(i + 1)"]) }
        chain["c40"] = ("Tasks", [])
        let deep = try #require(layout(chain, root: "c0").omniRenderTree())
        #expect(depth(deep) == omniMaxRenderDepth)
    }

    @Test func onlyABoundedLayoutWithContentLoads() throws {
        let good = layout(["r": ("Tasks", [])])
        #expect(omniLoadableSpec(good) == good)
        #expect(omniLoadableSpec(data: try JSONEncoder().encode(good)) == good)
        #expect(omniLoadableSpec(.emptyOmniSpec) == nil)
        #expect(omniLoadableSpec(data: Data("not json".utf8)) == nil)

        var deep = JSONValue.number(1)
        for _ in 0..<omniMaxSpecDepth { deep = .array([deep]) }
        let tooDeep = JSONValue.object(["root": .string("r"), "elements": good["elements"]!, "state": deep])
        #expect(omniLoadableSpec(tooDeep) == nil)

        let huge = JSONValue.object(["root": .string("r"), "elements": good["elements"]!,
                                     "state": .string(String(repeating: "x", count: omniMaxSpecBytes))])
        #expect(omniLoadableSpec(huge) == nil)
        #expect(omniLoadableSpec(data: Data(count: omniMaxSpecBytes + 1)) == nil)
    }

    @Test func numericPropsAreClampedWithoutTrapping() {
        func el(_ props: [String: JSONValue]) -> OmniElement { OmniElement(type: "Grid", props: props) }
        #expect(el(["columns": .number(1e300)]).columns == 6)
        #expect(el(["columns": .number(-5)]).columns == 1)
        #expect(el([:]).columns == 2)
        #expect(el(["gap": .number(1e300)]).gap == 64)
        #expect(el(["gap": .number(-3)]).gap == 0)
        #expect(el(["height": .number(1e300)]).fixedHeight == 4000)
        #expect(omniWidgetTitle(OmniElement(type: "PrChecks", props: ["number": .number(1e300)])) == "Checks #1e+300")
        #expect(omniWidgetTitle(OmniElement(type: "PrChecks", props: ["number": .number(7.5)])) == "Checks #7.5")
    }
}

@Suite struct OmniBuildTests {
    @Test func aBuildPatchesTheCurrentLayoutAndKeepsTheProse() {
        let current = spec(#"{"root":"m","elements":{"m":{"type":"Row","props":{},"children":["a"]},"a":{"type":"Tasks","props":{},"children":[]}}}"#)
        var build = OmniBuild(current: current)
        let proseChanged = build.handle(OmniEvent(type: "delta", text: "Adding a chat.\n"))
        #expect(!proseChanged)
        let patchChanged = build.handle(OmniEvent(
            type: "delta", text: #"{"op":"add","path":"/elements/c","value":{"type":"Chat","props":{},"children":[]}}"# + "\n"))
        #expect(patchChanged)
        // The last line has no break, so it only applies once the stream ends.
        build.handle(OmniEvent(type: "delta", text: #"{"op":"add","path":"/elements/m/children/-","value":"c"}"#))
        let flushChanged = build.finish()
        #expect(flushChanged)
        #expect(build.spec.omniElement("m")?.children == ["a", "c"])
        #expect(build.reply == "Adding a chat.")
        #expect(build.error == nil)
        #expect(build.appliedCount == 2)
    }

    @Test func aPatchThatCantApplyIsSkipped() {
        var build = OmniBuild(current: nil)
        build.handle(OmniEvent(type: "delta", text: #"{"op":"add","path":"/root","value":"m"}"# + "\n"))
        build.handle(OmniEvent(type: "delta", text: #"{"op":"test","path":"/root","value":"other"}"# + "\n"))
        build.handle(OmniEvent(type: "delta", text: #"{"op":"replace","path":"/state/list/999999999999","value":1}"# + "\n"))
        build.finish()
        #expect(build.appliedCount == 1)
        // A dropped patch leaves no parents behind.
        #expect(build.spec["state"] == nil)
        #expect(build.spec.omniRoot == "m")
    }

    @Test func nothingUsableSaysSo() {
        var build = OmniBuild(current: nil)
        build.handle(OmniEvent(type: "delta", text: "\n\n"))
        build.finish()
        #expect(build.error == OmniBuild.noOutputMessage)
    }

    @Test func theReplyKeepsItsLineBreaks() {
        var build = OmniBuild(current: nil)
        build.handle(OmniEvent(type: "delta", text: "First line\nsecond\n\nThird"))
        build.finish()
        #expect(build.reply == "First line\nsecond\n\nThird")
    }

    @Test func anErrorEventOrAThrownStreamIsTheError() {
        var build = OmniBuild(current: nil)
        build.handle(OmniEvent(type: "error", message: "rate limited"))
        build.finish()
        #expect(build.error == "rate limited")
        var bare = OmniBuild(current: nil)
        bare.handle(OmniEvent(type: "error"))
        #expect(bare.error == "generation error")
        var thrown = OmniBuild(current: nil)
        thrown.finish(thrown: YarvisError.badResponse)
        #expect(thrown.error == YarvisError.badResponse.localizedDescription)
    }
}

@Suite struct OmniWidgetTextTests {
    @Test func titlesFallBackToTheWebDefaults() {
        #expect(omniWidgetTitle(OmniElement(type: "PullRequests")) == "Pull Requests")
        #expect(omniWidgetTitle(OmniElement(type: "PrChecks", props: ["number": .number(351)])) == "Checks #351")
        #expect(omniWidgetTitle(OmniElement(type: "Chat", props: ["title": .string("Ask")])) == "Ask")
        #expect(omniWidgetTitle(OmniElement(type: "Row")) == nil)
        #expect(omniWidgetBadge(OmniElement(type: "Terminal")) == nil)
        #expect(omniWidgetBadge(OmniElement(type: "Tasks")) == "Tasks")
    }

    @Test func workspaceRepoPrLines() throws {
        func repo(_ pr: String?, prs: Int = 1, polled: Bool = true) throws -> WorkspaceRepoDetail {
            let prJSON = pr ?? "null"
            let list = Array(repeating: prJSON, count: pr == nil ? 0 : prs).joined(separator: ",")
            return try JSONDecoder().decode(WorkspaceRepoDetail.self, from: Data("""
                {"id":"r","workspaceId":"w","repoId":"x","status":"ready","branch":"b","worktreePath":"/w",
                 "repo":{"id":"x","name":"yarvis","owner":"o","repo":"yarvis","cloneUrl":"u"},"pr":\(prJSON),"prs":[\(list)],
                 "prsPolledAt":\(polled ? "\"2026-11-27T00:00:00Z\"" : "null")}
                """.utf8))
        }
        #expect(omniWorkspaceRepoPrSummary(try repo(nil)) == "no PR")
        #expect(omniWorkspaceRepoPrSummary(try repo(nil, polled: false)) == "not polled")
        #expect(omniWorkspaceRepoPrSummary(try repo(#"{"prNumber":7,"lastPolledAt":null}"#, prs: 3))
            == "#7 · not polled yet · +2 more")
        #expect(omniWorkspaceRepoPrSummary(try repo(#"{"prNumber":7,"prState":"merged","checkRollup":"failure","lastPolledAt":"t"}"#))
            == "#7 · merged · ✗ checks failing")
    }
}

@Suite struct OmniAPITests {
    @Test func generateSendsTheTurnAndStreamsEvents() async throws {
        let sse = "data: {\"type\":\"delta\",\"text\":\"Hi\"}\n\ndata: {\"type\":\"done\"}\n\n"
        let (session, id) = StubProtocol.session { _, _ in (200, json(sse)) }
        let client = YarvisClient(baseURL: base, token: "t", session: session)
        var events: [OmniEvent] = []
        for try await e in try client.generateOmni(messages: [OmniMessage(role: "user", content: "x")],
                                                   provider: "p", model: "m") {
            events.append(e)
        }
        #expect(events.map(\.type) == ["delta", "done"])
        #expect(events.first?.text == "Hi")
        let (req, body) = try #require(StubProtocol.recorded(id).first)
        #expect(req.httpMethod == "POST")
        #expect(req.url?.path == "/api/sidecar/api/omni/generate")
        // Only these three keys: the server's schema is strict and builds the system prompt itself.
        #expect(bodyJSON(body) == .object([
            "messages": .array([.object(["role": .string("user"), "content": .string("x")])]),
            "provider": .string("p"), "model": .string("m"),
        ]))
    }

    @Test func layoutsListSaveLoadAndDelete() async throws {
        let (session, id) = StubProtocol.session { req, _ in
            switch (req.httpMethod, req.url?.path) {
            case ("GET", "/api/sidecar/api/omni/layouts"):
                return (200, json(#"[{"id":"l1","name":"Desk","createdAt":"a","updatedAt":"b"}]"#))
            case ("POST", "/api/sidecar/api/omni/layouts"):
                return (201, json(#"{"id":"l2","name":"Review","spec":{"root":"m","elements":{}},"createdAt":"a","updatedAt":"b"}"#))
            case ("GET", "/api/sidecar/api/omni/layouts/l1"):
                return (200, json(#"{"id":"l1","name":"Desk","spec":{"root":"m","elements":{"m":{"type":"Tasks"}}}}"#))
            case ("DELETE", "/api/sidecar/api/omni/layouts/l1"):
                return (200, json(#"{"ok":true}"#))
            default:
                return (404, json("{}"))
            }
        }
        let client = YarvisClient(baseURL: base, token: "t", session: session)
        #expect(try await client.omniLayouts().map(\.name) == ["Desk"])
        let saved = try await client.saveOmniLayout(name: "Review", spec: spec(#"{"root":"m","elements":{}}"#))
        #expect(saved.id == "l2")
        let loaded = try await client.omniLayout(id: "l1")
        #expect(loaded.spec.omniElement("m")?.type == "Tasks")
        try await client.deleteOmniLayout(id: "l1")
        let save = StubProtocol.recorded(id)[1]
        #expect(bodyJSON(save.1) == .object(["name": .string("Review"), "spec": spec(#"{"root":"m","elements":{}}"#)]))
    }

    @Test func withoutADatabaseTheListFails() async {
        let (session, _) = StubProtocol.session { _, _ in (503, json(#"{"error":"database not configured"}"#)) }
        let client = YarvisClient(baseURL: base, token: "t", session: session)
        await #expect(throws: YarvisError.http(status: 503, error: "database not configured", detail: nil)) {
            try await client.omniLayouts()
        }
    }
}
