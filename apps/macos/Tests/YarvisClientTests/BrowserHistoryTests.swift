import Foundation
import Testing
@testable import YarvisClient

private let body = #"{"retentionDays":30,"count":2,"oldestAt":"2026-03-02T09:00:00.000Z"}"#

@Suite struct BrowserHistoryTests {
    private func sent(_ call: (YarvisClient) async throws -> BrowserHistoryStatus) async throws
        -> (BrowserHistoryStatus, method: String?, path: String?, body: JSONValue?) {
        let (session, id) = StubProtocol.session { _, _ in (200, json(body)) }
        let status = try await call(YarvisClient(baseURL: base, token: "tok", session: session))
        let (request, sent) = try #require(StubProtocol.recorded(id).first)
        return (status, request.httpMethod, request.url?.path, bodyJSON(sent))
    }

    @Test func readsHowMuchIsStored() async throws {
        let r = try await sent { try await $0.browserHistory() }
        #expect(r.0 == BrowserHistoryStatus(retentionDays: 30, count: 2, oldestAt: "2026-03-02T09:00:00.000Z"))
        #expect(r.method == "GET" && r.path == "/api/sidecar/api/browser-history")
    }

    @Test func savesTheLimit() async throws {
        let r = try await sent { try await $0.saveBrowserHistoryRetention(days: 7) }
        #expect(r.method == "PUT" && r.path == "/api/sidecar/api/browser-history")
        #expect(r.body == .object(["retentionDays": .number(7)]))
    }

    @Test func deletesEverything() async throws {
        let r = try await sent { try await $0.deleteBrowserHistory() }
        #expect(r.method == "DELETE" && r.path == "/api/sidecar/api/browser-history")
    }

    @Test func acceptsOnlyALimitTheServerTakes() {
        #expect(BrowserHistoryStatus.retentionDays(from: " 7 ") == 7)
        for draft in ["", "0", "366", "1.5", "week"] {
            #expect(BrowserHistoryStatus.retentionDays(from: draft) == nil)
        }
    }

    @Test func saysHowMuchIsStoredAsTheWebDoes() {
        func line(_ count: Int, _ oldestAt: String?) -> String {
            BrowserHistoryStatus(retentionDays: 30, count: count, oldestAt: oldestAt)
                .stored(locale: Locale(identifier: "en_US"), timeZone: .gmt)
        }
        #expect(line(0, nil) == "No pages stored.")
        #expect(line(1, "2026-03-02T09:00:00.000Z") == "1 page visit stored, since 3/2/2026.")
        #expect(line(2, "2026-03-02T09:00:00.000Z") == "2 page visits stored, since 3/2/2026.")
    }
}
