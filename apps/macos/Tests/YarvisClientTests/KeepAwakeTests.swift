import Foundation
import Testing
@testable import YarvisClient

private func client(_ body: String) -> (YarvisClient, String) {
    let (session, id) = StubProtocol.session { _, _ in (200, json(body)) }
    return (YarvisClient(baseURL: base, token: "tok", session: session), id)
}

private func sent(_ id: String) throws -> (method: String?, path: String?, body: JSONValue?) {
    let (req, body) = try #require(StubProtocol.recorded(id).first)
    return (req.httpMethod, req.url?.path, bodyJSON(body))
}

@Suite struct KeepAwakeTests {
    @Test func readsWhereTheSwitchStands() async throws {
        let (c, id) = client(#"{"supported":true,"on":false,"forHeadsDown":true,"active":true}"#)
        let status = try await c.keepAwake()
        #expect(status == KeepAwakeStatus(supported: true, on: false, forHeadsDown: true, active: true))
        let r = try sent(id)
        #expect(r.method == "GET" && r.path == "/api/sidecar/api/keep-awake")
    }

    @Test func flipsTheSwitch() async throws {
        let (c, id) = client(#"{"supported":true,"on":true,"forHeadsDown":false,"active":true}"#)
        #expect(try await c.setKeepAwake(true).on)
        let r = try sent(id)
        #expect(r.method == "PUT" && r.path == "/api/sidecar/api/keep-awake")
        #expect(r.body == .object(["on": .bool(true)]))
    }

    @Test func savesBothSettings() async throws {
        let (c, id) = client(#"{"keepDisplayOn":true,"duringHeadsDown":false}"#)
        let saved = try await c.saveKeepAwakeConfig(KeepAwakeConfig(keepDisplayOn: true))
        #expect(saved == KeepAwakeConfig(keepDisplayOn: true, duringHeadsDown: false))
        let r = try sent(id)
        #expect(r.method == "PUT" && r.path == "/api/sidecar/api/keep-awake/config")
        #expect(r.body == .object(["keepDisplayOn": .bool(true), "duringHeadsDown": .bool(false)]))
    }

    @Test func theHintSaysWhyItIsOnAsTheWebDoes() {
        func status(on: Bool, heads: Bool) -> KeepAwakeStatus {
            KeepAwakeStatus(supported: true, on: on, forHeadsDown: heads, active: on || heads)
        }
        #expect(status(on: true, heads: true).hint == "on: this Mac won't sleep while idle")
        #expect(status(on: false, heads: true).hint == "on while heads-down mode runs")
        #expect(status(on: false, heads: false).hint == "off")
    }
}
