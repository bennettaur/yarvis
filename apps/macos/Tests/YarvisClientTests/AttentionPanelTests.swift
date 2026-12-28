import Foundation
import Testing
@testable import YarvisClient

private func item(_ id: String, seq: Int64, kind: String = "completed", workspace: String? = nil,
                  session: String? = nil, category: String? = nil, risk: String? = nil) -> AttentionItem {
    AttentionItem(id: id, seq: seq, source: "system", sessionKey: session, workspaceId: workspace, kind: kind,
                  title: id, body: nil, status: "pending", navTarget: nil, payload: nil,
                  createdAt: "2026-01-01T00:00:00Z", updatedAt: "2026-01-01T00:00:00Z",
                  category: category, risk: risk)
}

private func client(_ body: String) -> (YarvisClient, String) {
    let (session, id) = StubProtocol.session { _, _ in (200, json(body)) }
    return (YarvisClient(baseURL: base, token: "tok", session: session), id)
}

@Suite struct AttentionWaitingTests {
    @Test func countsPendingItemsByThePageTheyOpen() {
        func opening(_ type: String?, _ seq: Int64) -> AttentionItem {
            var item = item("\(seq)", seq: seq)
            item.navTarget = type.map { .object(["type": .string($0)]) }
            return item
        }
        let items = [opening("heads-down", 1), opening("heads-down", 2), opening("verification-report", 3),
                     opening("workspace", 4), opening(nil, 5)]
        #expect(attentionWaitingByPage(items) == ["heads-down": 2, "reflect": 1])
        #expect(attentionWaitingByPage([opening("chat", 1)]) == [:])
    }

    @Test func theDotSaysHowManyWait() {
        #expect(attentionWaitingHint(1) == "1 item needs your attention")
        #expect(attentionWaitingHint(2) == "2 items need your attention")
    }
}

@Suite struct AttentionFilterTests {
    @Test func aMissingOrUnknownCategoryCountsAsGeneral() throws {
        let decoded = try JSONDecoder().decode(AttentionItem.self, from: json("""
        {"id":"a","seq":1,"source":"system","sessionKey":null,"workspaceId":null,"kind":"info","title":"t",
         "body":null,"status":"pending","navTarget":null,"createdAt":"x","updatedAt":"y"}
        """))
        #expect(decoded.attentionCategory == .general)
        #expect(decoded.riskLevel == nil)
        #expect(item("b", seq: 1, category: "something-new").attentionCategory == .general)
        #expect(item("c", seq: 1, category: "review", risk: "high").riskLevel == .high)
    }

    @Test func countsGroupsByTheirLeadsCategory() {
        let groups = groupAttention([
            item("r1", seq: 4, workspace: "w", category: "review"),
            item("b1", seq: 3, kind: "question", workspace: "w", category: "build"),
            item("s1", seq: 2, category: "slack"),
            item("r2", seq: 1, category: "review"),
        ])
        // The workspace's lead is its question, so the group is a build one.
        #expect(countByCategory(groups) == [.review: 1, .build: 1, .slack: 1, .general: 0])
    }

    @Test func groupedSectionsComeInCategoryOrderAndLeaveEmptyOnesOut() {
        let groups = groupAttention([
            item("g", seq: 3, category: "general"),
            item("r", seq: 2, category: "review"),
            item("s", seq: 1, category: "slack"),
        ])
        let sections = arrangeAttention(groups, groupByCategory: true, filter: nil)
        #expect(sections.map(\.category) == [.review, .slack, .general])
    }

    @Test func ungroupedStaysNewestFirstAndTheFilterNarrows() {
        let groups = groupAttention([
            item("g", seq: 3, category: "general"),
            item("r", seq: 2, category: "review"),
            item("s", seq: 1, category: "slack"),
        ])
        let all = arrangeAttention(groups, groupByCategory: false, filter: nil)
        #expect(all.map(\.category) == [nil])
        #expect(all[0].groups.map(\.lead.id) == ["g", "r", "s"])
        let slack = arrangeAttention(groups, groupByCategory: false, filter: .slack)
        #expect(slack.flatMap(\.groups).map(\.lead.id) == ["s"])
        #expect(arrangeAttention(groups, groupByCategory: true, filter: .build).isEmpty)
    }

    @Test func reviewIsOrderedByRiskKeepingNewestFirstWithinARank() {
        let groups = groupAttention([
            item("none", seq: 5, category: "review"),
            item("low", seq: 4, category: "review", risk: "low"),
            item("high-new", seq: 3, category: "review", risk: "high"),
            item("medium", seq: 2, category: "review", risk: "medium"),
            item("high-old", seq: 1, category: "review", risk: "high"),
        ])
        let order = ["high-new", "high-old", "medium", "low", "none"]
        #expect(arrangeAttention(groups, groupByCategory: true, filter: nil)[0].groups.map(\.lead.id) == order)
        #expect(arrangeAttention(groups, groupByCategory: false, filter: .review)[0].groups.map(\.lead.id) == order)
        // Unfiltered and ungrouped, review doesn't stand alone, so it stays newest-first.
        #expect(arrangeAttention(groups, groupByCategory: false, filter: nil)[0].groups.map(\.lead.id)
            == ["none", "low", "high-new", "medium", "high-old"])
    }

    @Test func theEmptyStateNamesTheFilter() {
        #expect(attentionEmptyText(filter: nil) == "Nothing needs you right now.")
        #expect(attentionEmptyText(filter: .review) == "Nothing in Review needs you right now.")
    }

    @Test func aLoneNoteIsMarkedReadButAGroupedOneIsDismissed() {
        #expect(groupAttention([item("n", seq: 1, kind: "message")])[0].marksRead)
        let grouped = groupAttention([item("n", seq: 2, kind: "message", workspace: "w"),
                                      item("m", seq: 1, kind: "message", workspace: "w")])
        #expect(!grouped[0].marksRead)
    }

    @Test func timestampsAreRelative() {
        let now = parseISODate("2026-01-01T00:05:00Z")!
        let ago = attentionAgo("2026-01-01T00:00:00Z", now: now, locale: Locale(identifier: "en_US"))
        #expect(ago == "5 minutes ago")
        #expect(attentionAgo("not a time", now: now).isEmpty)
    }
}

@Suite struct AttentionBellTests {
    @Test func theBellCountsRowsNotItems() {
        var inbox = AttentionInbox()
        _ = inbox.loadItems([
            item("w2", seq: 4, workspace: "w"),
            item("w1", seq: 3, workspace: "w"),
            item("s", seq: 2, session: "tab:terminal/1/0"),
            item("loose", seq: 1),
        ])
        _ = inbox.loadApprovals([Approval(id: "g", kind: "git.sign", summary: "Sign", data: .object([:]),
                                          createdAt: 1, expiresAt: 2)])
        #expect(inbox.count == 5)
        #expect(inbox.rowCount == 4)
    }

    @Test func whatLeavesTheInboxIsNoLongerPending() {
        var inbox = AttentionInbox()
        _ = inbox.loadItems([item("a", seq: 1), item("b", seq: 2)])
        _ = inbox.loadApprovals([Approval(id: "g", kind: "git.sign", summary: "Sign", data: .object([:]),
                                          createdAt: 1, expiresAt: 2)])
        #expect(inbox.pendingIds == ["a", "b", "g"])
        var resolved = item("a", seq: 1)
        resolved.status = "resolved"
        _ = inbox.apply(resolved)
        inbox.remove(approvalId: "g")
        #expect(inbox.pendingIds == ["b"])
    }

    @Test func aReconnectDoesNotAnnounceAgain() {
        var inbox = AttentionInbox()
        _ = inbox.loadItems([])
        #expect(inbox.apply(item("a", seq: 1))?.id == "a")
        // The stream drops and reconnects: the reload holds the same item, and
        // the stream sends it again.
        #expect(inbox.loadItems([item("a", seq: 1), item("b", seq: 2)]).map(\.id) == ["b"])
        #expect(inbox.apply(item("a", seq: 1)) == nil)
        #expect(inbox.loadItems([item("a", seq: 1), item("b", seq: 2)]).isEmpty)
    }

    @Test func notificationsThreadByWorkspaceThenSession() {
        #expect(attentionNotificationThread(item("a", seq: 1, workspace: "w", session: "s")) == "workspace:w")
        #expect(attentionNotificationThread(item("a", seq: 1, session: "s")) == "session:s")
        #expect(attentionNotificationThread(item("a", seq: 1)) == nil)
    }
}

@Suite struct AttentionToastTests {
    @Test func keepsTheThreeNewestAndDropsWhatIsDealtWith() {
        var toasts = AttentionToasts()
        for id in ["a", "b", "c", "d"] { toasts.show(AttentionToast(item(id, seq: 1))) }
        #expect(toasts.shown.map(\.id) == ["b", "c", "d"])
        toasts.keep(ids: ["b", "d"])
        #expect(toasts.shown.map(\.id) == ["b", "d"])
        toasts.hide(id: "b")
        #expect(toasts.shown.map(\.id) == ["d"])
        toasts.clear()
        #expect(toasts.shown.isEmpty)
    }

    @Test func showsAServerApprovalOnce() {
        let approval = Approval(id: "g", kind: "git.sign", summary: "Sign", data: .object([:]), createdAt: 1, expiresAt: 2)
        var toasts = AttentionToasts()
        toasts.show(AttentionToast(approval))
        toasts.show(AttentionToast(approval))
        #expect(toasts.shown.map(\.title) == ["Approval needed: git.sign"])
        #expect(toasts.shown.first?.body == "Sign")
        #expect(toasts.shown.first?.subject == .approval)
    }

    @Test func skipsWhatViewingTheWorkspaceClears() {
        let idle = item("i", seq: 1, kind: "idle", workspace: "w")
        #expect(wantsAttentionToast(idle, viewedWorkspaceId: nil))
        #expect(wantsAttentionToast(idle, viewedWorkspaceId: "other"))
        #expect(!wantsAttentionToast(idle, viewedWorkspaceId: "w"))
        #expect(wantsAttentionToast(item("p", seq: 1, kind: "permission", workspace: "w"), viewedWorkspaceId: "w"))
    }

    @Test func leavesMergesToTheirPopup() {
        var merge = item("m", seq: 1, session: "heads-down-merge:1")
        merge.payload = .object(["headsDownMerge": .object([
            "repo": .string("o/r"), "number": .number(1), "risk": .string("low"), "why": .string("ok"),
        ])])
        #expect(!wantsAttentionToast(merge, viewedWorkspaceId: nil))
    }
}

@Suite struct WipTests {
    @Test func decodesTheInProgressList() async throws {
        let (c, id) = client("""
        {"items":[
         {"id":"pr:1","source":"pr","title":"Fix it","subtitle":"a/b#1",
          "navTarget":{"type":"pr","owner":"a","repo":"b","number":1},
          "related":[{"id":"ws:1","source":"workspace","title":"Fix it","subtitle":null,
                      "navTarget":{"type":"workspace","workspaceId":"w"}}]},
         {"id":"issue:2","source":"issue","title":"Bug","subtitle":null,
          "navTarget":{"type":"issue","provider":"github","sourceKey":"a/b","externalId":"2"}},
         {"id":"x","source":"something-new","title":"New","subtitle":null,"navTarget":null}],
         "unavailable":["JIRA"]}
        """)
        let read = try await c.wipOverview()
        let list = read.items
        #expect(list.map(\.sourceLabel) == ["PR", "Issue", "Something-New"])
        #expect(list[0].related?.map(\.id) == ["ws:1"])
        #expect(list[1].subtitle == nil && list[1].related == nil)
        #expect(list[2].sourceHint == nil)
        #expect(read.unavailable == ["JIRA"])
        #expect(prRef(navTarget: list[0].navTarget) == .github(owner: "a", repo: "b", number: 1))
        let issue = try #require(issueSeed(navTarget: list[1].navTarget, title: list[1].title))
        #expect(issue.provider == .github && issue.sourceKey == "a/b" && issue.externalId == "2")
        #expect(issue.url == "https://github.com/a/b/issues/2" && issue.title == "Bug")

        _ = try await c.wipOverview(refresh: true)
        let urls = StubProtocol.recorded(id).map { $0.0.url }
        #expect(urls.map { $0?.path } == ["/api/sidecar/api/wip/overview", "/api/sidecar/api/wip/overview"])
        #expect(urls.map { $0?.query } == [nil, "refresh=true"])
    }

    @Test func theTasksPageLeavesTasksOutButKeepsTheWorkLinkedToThem() {
        let workspace = WipItem(id: "ws", source: "workspace", title: "W")
        let task = WipItem(id: "task", source: "task", title: "T", related: [workspace])
        let bare = WipItem(id: "bare", source: "task", title: "Alone")
        let pr = WipItem(id: "pr", source: "pr", title: "P", related: [task, workspace])
        let shown = wipWithoutTasks([task, bare, pr])
        #expect(shown.map(\.id) == ["ws", "pr"])
        #expect(shown[1].related?.map(\.id) == ["ws"])
    }

    @Test func saysWhatTheListIsMissing() {
        #expect(wipGaps(unavailable: [], error: nil) == [])
        #expect(wipGaps(unavailable: ["GitHub", "JIRA"], error: "timed out")
            == ["Couldn't read GitHub, JIRA.", "Couldn't load the list: timed out"])
    }

    @Test func opensAzurePrsAndTrackerIssues() {
        let azure: JSONValue = .object(["type": .string("azure-pr"), "org": .string("o"), "project": .string("p"),
                                        "repo": .string("r"), "prId": .number(7)])
        #expect(prRef(navTarget: azure) == .azure(org: "o", project: "p", repo: "r", prId: 7))
        let jira: JSONValue = .object(["type": .string("issue"), "provider": .string("jira"),
                                       "sourceKey": .string("ABC"), "externalId": .string("ABC-1")])
        let seed = issueSeed(navTarget: jira, title: "T")
        #expect(seed?.provider == .jira && seed?.url == "")
        #expect(prRef(navTarget: jira) == nil)
        #expect(issueSeed(navTarget: azure, title: "") == nil)
    }
}

@Suite struct TelegramAlertTests {
    func event(_ seq: Int64, _ type: String) -> TelegramSecurityEvent {
        event(seq, type, ts: 0)
    }

    func event(_ seq: Int64, _ type: String, ts: Int64) -> TelegramSecurityEvent {
        TelegramSecurityEvent(seq: seq, ts: ts, type: type, chatId: 1)
    }

    @Test func theFirstPollOnlySetsTheCursor() {
        var cursor = TelegramAlertCursor()
        #expect(cursor.take([event(1, "unlock"), event(2, "failed")], nowMs: 100).isEmpty)
        #expect(cursor.since == 2)
        #expect(cursor.take([event(3, "failed"), event(4, "lock"), event(5, "lockout")], nowMs: 200).map(\.seq) == [3, 5])
        #expect(cursor.since == 5)
        #expect(cursor.take([], nowMs: 300).isEmpty)
        #expect(cursor.since == 5)
    }

    @Test func afterLosingTheServerItRereadsAndAlertsOnlyOnNewerEvents() {
        var cursor = TelegramAlertCursor()
        _ = cursor.take([event(7, "unlock", ts: 1_000)], nowMs: 2_000)
        cursor.lostServer()
        // The server restarted: its sequence began again, below the cursor.
        #expect(cursor.since == 0)
        let fresh = cursor.take([event(1, "failed", ts: 1_500), event(2, "failed", ts: 3_000)], nowMs: 4_000)
        #expect(fresh.map(\.seq) == [2])
        #expect(cursor.since == 2)
        #expect(cursor.take([event(3, "lockout", ts: 5_000)], nowMs: 6_000).map(\.seq) == [3])
    }

    @Test func aBlipWithoutARestartRepeatsNothing() {
        var cursor = TelegramAlertCursor()
        _ = cursor.take([], nowMs: 1_000)
        #expect(cursor.take([event(1, "failed", ts: 2_000)], nowMs: 2_500).map(\.seq) == [1])
        cursor.lostServer()
        #expect(cursor.take([event(1, "failed", ts: 2_000), event(2, "unlock", ts: 3_000)], nowMs: 3_500).map(\.seq) == [2])
    }

    @Test func describesWhatIsWorthAnAlert() {
        #expect(describeSecurityEvent(event(1, "unlock"))?.title == "Telegram unlocked")
        #expect(describeSecurityEvent(event(1, "lockout"))?.title == "Telegram locked out")
        #expect(describeSecurityEvent(event(1, "failed"))?.title == "Telegram code refused")
        #expect(describeSecurityEvent(event(1, "tailscale"))?.title == "Telegram asked for Tailscale")
        #expect(describeSecurityEvent(event(1, "lock")) == nil)
    }

    @Test func readsEventsAfterTheCursor() async throws {
        let (c, id) = client(#"{"events":[{"seq":4,"ts":10,"type":"failed","chatId":-100}]}"#)
        #expect(try await c.telegramSecurityEvents(since: 3) == [TelegramSecurityEvent(seq: 4, ts: 10, type: "failed", chatId: -100)])
        let (req, _) = try #require(StubProtocol.recorded(id).first)
        #expect(req.url?.path == "/api/sidecar/api/telegram/security-events")
        #expect(req.url?.query == "since=3")
    }
}

@Suite struct NotificationRouteTests {
    func approval(_ id: String) -> Approval {
        Approval(id: id, kind: "git.sign", summary: "Sign", data: .object([:]), createdAt: 1, expiresAt: 2)
    }

    @Test func aClickBeforeTheFirstLoadWaits() {
        let inbox = AttentionInbox()
        #expect(routeNotificationTap(NotificationTap(subject: .item, id: "a"), in: inbox) == .wait)
        #expect(routeNotificationTap(NotificationTap(subject: .approval, id: "g", action: .approve), in: inbox) == .wait)
        // A plain click on an approval only shows the panel, which needs nothing loaded.
        #expect(routeNotificationTap(NotificationTap(subject: .approval, id: "g"), in: inbox) == .showPanel)
    }

    @Test func anItemOpensWhileItIsPendingAndShowsThePanelOnceGone() {
        var inbox = AttentionInbox()
        let a = item("a", seq: 1)
        _ = inbox.loadItems([a])
        #expect(routeNotificationTap(NotificationTap(subject: .item, id: "a"), in: inbox) == .open(a))
        #expect(routeNotificationTap(NotificationTap(subject: .item, id: "gone"), in: inbox) == .showPanel)
    }

    @Test func anApprovalIsAnsweredOnlyWhileStillPending() {
        var inbox = AttentionInbox()
        _ = inbox.loadApprovals([approval("g")])
        #expect(routeNotificationTap(NotificationTap(subject: .approval, id: "g", action: .approve), in: inbox)
            == .answerApproval(id: "g", approve: true))
        #expect(routeNotificationTap(NotificationTap(subject: .approval, id: "g", action: .deny), in: inbox)
            == .answerApproval(id: "g", approve: false))
        inbox.remove(approvalId: "g")
        #expect(routeNotificationTap(NotificationTap(subject: .approval, id: "g", action: .approve), in: inbox)
            == .showPanel)
    }
}
