package dev.yarvis.android.api

import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.Json
import mockwebserver3.MockWebServer
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

class FactoryClientTest {
    private val server = MockWebServer()
    private lateinit var client: YarvisClient
    private var codesAsked = 0

    @Before
    fun setUp() {
        server.start()
        client = YarvisClient(server.url("/"), "tok-123", testHttp) {
            codesAsked++
            "123456"
        }
    }

    @After
    fun tearDown() = server.close()

    private fun assertJson(expected: String, actual: String) =
        assertEquals(Json.parseToJsonElement(expected), Json.parseToJsonElement(actual))

    private val runJson = """{"id":"f1","repoId":"r1","repoOwner":"acme","repoName":"widget","sourceKind":"github_issue",
        "sourceNumber":7,"sourceTitle":"Ship it","sourceUrl":"https://github.com/acme/widget/issues/7","lineId":"main","lineName":"Main",
        "status":"building","stage":"build","criteria":["It works"],"refineVerdict":"complete","gateAPassedBy":"user","tooBig":false,
        "priority":1,"position":2.5,"approvalReviewId":null,"pausedAt":null,"awaitingConfirm":false,"somethingNew":1,
        "steps":[{"id":"s1","runId":"f1","kind":"build","status":"running","outcome":null,"summary":null,"data":null,"workspaceId":"w1",
          "createdAt":"2026-12-13T10:00:00Z","finishedAt":null,"updatedAt":"2026-12-13T10:00:00Z"}],
        "criteriaReviews":[{"id":"c1","runId":"f1","stepId":"s0","round":1,"verdict":"pass","problems":[],"criteria":["It works"],
          "evidence":[{"n":1,"ok":true,"evidence":"yes"}],"checkoutDirty":null}],
        "prReviews":[{"id":"p1","runId":"f1","ticketId":"t1","stepId":"s2","round":1,"prNumber":4,"verdict":"fix",
          "findings":[{"kind":"bug","criterion":null,"location":"a.kt:3","detail":"off by one"}],
          "criteriaResults":[{"n":1,"met":false,"evidence":"no"}],"criteria":["It works"]}],
        "tickets":[{"id":"t1","repoId":"r1","repoOwner":"acme","repoName":"widget","status":"build","criteria":["It works"],
          "prNumber":4,"prUrl":"https://github.com/acme/widget/pull/4","approved":false,"markedReady":false,"replaced":false}]}"""

    private val requestJson = """{"id":"q1","runId":"f1","ticketId":null,"stepId":null,"kind":"gate","status":"open",
        "title":"Factory criteria to approve","body":"1. It works","bodySource":"planner","purpose":"gate","checkerNotes":null,
        "options":[{"label":"Approve","recommended":true},{"label":"Send back","recommended":false}],"answer":null,"choice":null,
        "answeredBy":null,"answeredVia":null,"createdAt":"2026-12-13T10:00:00Z","answeredAt":null,"repoOwner":"acme","repoName":"widget",
        "sourceNumber":7,"sourceTitle":"Ship it","runTickets":1}"""

    @Test
    fun `it lists the runs`() = runTest {
        server.enqueue(json(200, """{"runs":[$runJson]}"""))

        val run = client.factoryRuns().single()

        assertEquals("build", run.stage)
        assertEquals("w1", run.steps.single().workspaceId)
        assertEquals("off by one", run.prReviews.single().findings?.single()?.detail)
        assertEquals("widget", run.tickets.single().repoName)
        assertEquals("/api/sidecar/api/factory/runs", server.next().url.encodedPath)
    }

    @Test
    fun `a run's page comes with its events, requests and unread notes`() = runTest {
        server.enqueue(
            json(
                200,
                """{"run":$runJson,"events":[{"id":"e1","runId":"f1","kind":"queued","detail":null,"createdAt":"2026-12-13T10:00:00Z"}],
                    "requests":[$requestJson],"unreadNoteIds":["e1"],"metrics":null}""",
            ),
        )

        val detail = client.factoryRun("a/b")

        assertEquals("gate", detail.requests.single().purpose)
        assertEquals(listOf("e1"), detail.unreadNoteIds)
        assertNull(detail.metrics)
        assertEquals("/api/sidecar/api/factory/runs/a%2Fb", server.next().url.encodedPath)
    }

    @Test
    fun `queueing sends an issue's number or a description, never both`() = runTest {
        repeat(2) { server.enqueue(json(200, """{"run":$runJson}""")) }

        client.enqueueFactoryRun(NewFactoryRun("main", "r1", number = 7))
        client.enqueueFactoryRun(NewFactoryRun("main", "r1", title = "Dark mode", description = ""))

        val issue = server.next()
        assertEquals("POST", issue.method)
        assertEquals("/api/sidecar/api/factory/runs", issue.url.encodedPath)
        assertJson("""{"lineId":"main","repoId":"r1","number":7}""", issue.text)
        assertJson("""{"lineId":"main","repoId":"r1","title":"Dark mode","description":""}""", server.next().text)
    }

    @Test
    fun `the run's actions name it by its encoded id`() = runTest {
        repeat(6) { server.enqueue(json(200, """{"ok":true,"delivered":true}""")) }

        client.cancelFactoryRun("f/1")
        client.retryFactoryTicket("f/1", "t/1")
        client.moveFactoryRun("f/1", up = false)
        client.setFactoryRunPaused("f/1", paused = true)
        client.setFactoryRunPaused("f/1", paused = false)
        assertTrue(client.tellFactoryRun("f/1", "use v2"))

        val requests = List(6) { server.next() }
        assertTrue(requests.all { it.method == "POST" })
        assertEquals(
            listOf("cancel", "tickets/t%2F1/retry", "move", "pause", "resume", "notes").map { "/api/sidecar/api/factory/runs/f%2F1/$it" },
            requests.map { it.url.encodedPath },
        )
        assertJson("""{"direction":"down"}""", requests[2].text)
        assertJson("""{"text":"use v2"}""", requests[5].text)
    }

    @Test
    fun `an answer sends only what the user gave, and asks for a code when the server wants one`() = runTest {
        server.enqueue(json(403, """{"error":"reauth_required"}"""))
        server.enqueue(json(200, """{"verifiedAt":1,"validUntil":2}"""))
        server.enqueue(json(200, """{"ok":true,"approved":true}"""))

        client.answerFactoryRequest("q1", FactoryAnswer(choice = "Approve"))

        assertEquals(1, codesAsked)
        val first = server.next()
        assertEquals("/api/sidecar/api/factory/requests/q1/answer", first.url.encodedPath)
        assertJson("""{"choice":"Approve"}""", first.text)
        assertEquals("/api/auth/reverify", server.next().url.encodedPath)
        assertJson("""{"choice":"Approve"}""", server.next().text)
    }

    @Test
    fun `an answer in the user's own words sends only those`() = runTest {
        server.enqueue(json(200, """{"ok":true}"""))

        client.answerFactoryRequest("q1", FactoryAnswer(answer = "Use v2"))

        assertJson("""{"answer":"Use v2"}""", server.next().text)
    }

    // Each has a default, so a wrong name would read as "no signature needed" or "commit unknown" and not fail.
    @Test
    fun `what an approval is checked against comes from the run`() = runTest {
        server.enqueue(
            json(
                200,
                """{"runs":[{"id":"f1","repoOwner":"acme","repoName":"widget","sourceKind":"description","sourceTitle":"Ship it",
                    "status":"pr_open","shippedHeadSha":"abc","githubIdentity":"app","tickets":[{"id":"t1","repoOwner":"acme","repoName":"widget",
                    "status":"pr_open","githubIdentity":"app","shippedHeadSha":"def"}]}]}""",
            ),
        )

        val run = client.factoryRuns().single()

        assertEquals("abc", run.shippedHeadSha)
        assertEquals("app", run.githubIdentity)
        assertEquals("def", run.tickets.single().shippedHeadSha)
        assertEquals("app", run.tickets.single().githubIdentity)
    }

    @Test
    fun `the config is read and saved whole`() = runTest {
        server.enqueue(json(200, """{"paused":false,"buildTimeoutMinutes":60}"""))
        server.enqueue(json(200, """{"paused":true,"buildTimeoutMinutes":90}"""))

        assertEquals(FactoryConfig(false, 60), client.factoryConfig())
        val get = server.next()
        assertEquals("GET /api/sidecar/api/factory/config", "${get.method} ${get.url.encodedPath}")

        val saved = client.saveFactoryConfig(FactoryConfig(paused = true, buildTimeoutMinutes = 90))

        assertEquals(FactoryConfig(true, 90), saved)
        val put = server.next()
        assertEquals("PUT", put.method)
        assertEquals("/api/sidecar/api/factory/config", put.url.encodedPath)
        assertJson("""{"paused":true,"buildTimeoutMinutes":90}""", put.text)
    }

    @Test
    fun `the lines come from the server's settings, which may have none`() = runTest {
        server.enqueue(
            json(
                200,
                """{"agentName":"Claude","factoryInFlightWarning":3,"factoryLines":[{"id":"main","name":"Main","priority":"normal",
                    "repos":["r1"],"harness":"claude","inFlight":{"limit":2,"mode":"warn"},
                    "feeder":{"kind":"github-issues","repo":"r1","authorIds":[1],"keepQueued":1,"labels":[]}}]}""",
            ),
        )
        server.enqueue(json(200, """{"factoryLines":null,"factoryInFlightWarning":null}"""))

        val settings = client.factorySettings()

        assertEquals(FactoryLine("main", "Main", listOf("r1"), FactoryInFlight(2, "warn"), FactoryFeeder("r1")), settings.factoryLines?.single())
        assertEquals(3, settings.factoryInFlightWarning)
        assertEquals("/api/core/get_settings", server.next().url.encodedPath)
        assertEquals(FactorySettings(), client.factorySettings())
    }

    @Test
    fun `a line this build can't read leaves the others`() = runTest {
        server.enqueue(
            json(
                200,
                """{"factoryLines":[{"id":"new","name":"New","inFlight":"none"},
                    {"id":"main","name":"Main","inFlight":{"limit":2,"mode":"later"}}]}""",
            ),
        )

        assertEquals(listOf("main"), client.factorySettings().factoryLines?.map { it.id })
    }

    @Test
    fun `a split run and values this build doesn't know still load`() = runTest {
        val split = """{"id":"f2","repoId":"r1","repoOwner":"acme","repoName":"widget","sourceKind":"a_new_tracker","sourceNumber":8,
            "sourceTitle":"Split it","status":"resting","stage":"gate_d","gateAPassedBy":"user","gateBPassedBy":"someone_new",
            "breakdown":{"checks":["Old links open"],"notes":null},
            "steps":[{"id":"s1","kind":"polish","status":"dreaming"}],
            "criteriaReviews":[{"id":"c1","subject":"weather","round":1,"verdict":"maybe","criteria":["a"],
              "problems":[{"kind":"odd","criterion":1,"repo":"acme/widget","detail":"x"}]}],
            "tickets":[{"id":"t2","repoId":"r1","repoOwner":"acme","repoName":"widget","number":2,"title":"API","scope":"The API",
              "dependsOn":[1],"trackerUrl":"https://t.test/2","status":"thinking","criteria":["a"]}]}"""
        server.enqueue(json(200, """{"runs":[$runJson,$split]}"""))

        val run = client.factoryRuns().last()

        assertEquals("gate_d", run.stage)
        assertEquals(listOf("Old links open"), run.breakdown?.checks)
        assertEquals("weather", run.criteriaReviews.single().subject)
        assertEquals("acme/widget", run.criteriaReviews.single().problems?.single()?.repo)
        val ticket = run.tickets.single()
        assertEquals(2, ticket.number)
        assertEquals("API", ticket.title)
        assertEquals("The API", ticket.scope)
        assertEquals(listOf(1), ticket.dependsOn)
        assertEquals("https://t.test/2", ticket.trackerUrl)
    }

    @Test
    fun `it lists the open requests and the feeders' skips`() = runTest {
        server.enqueue(json(200, """{"requests":[$requestJson]}"""))
        server.enqueue(json(200, """{"skips":[{"lineId":"main","repoId":"r1","number":9,"title":"Old","reason":"edited","seenAt":"x"}]}"""))

        assertEquals(listOf("Approve", "Send back"), client.factoryRequests().single().options.map { it.label })
        assertEquals("edited", client.factoryFeedSkips().single().reason)
        assertEquals("/api/sidecar/api/factory/requests", server.next().url.encodedPath)
        assertEquals("/api/sidecar/api/factory/feed-skips", server.next().url.encodedPath)
    }

    private val shapingJson = """{"id":"s1","kind":"pitch","title":"Refunds","pitch":"Money back","status":"active","workspaceId":"w1",
        "workspaceStatus":"active","workspaceError":null,"createdAt":"2026-12-13T10:00:00Z","finishedAt":null}"""

    @Test
    fun `shaping runs are listed, started, read, saved and finished`() = runTest {
        server.enqueue(json(200, """{"runs":[$shapingJson]}"""))
        server.enqueue(json(200, """{"run":$shapingJson}"""))
        server.enqueue(
            json(200, """{"run":$shapingJson,"doc":{"content":"# Doc","hash":"h1","problem":null},"builds":[{"id":"f1","repo":"acme/api","status":"pr_open"}]}"""),
        )
        server.enqueue(json(200, """{"hash":"h2"}"""))
        server.enqueue(json(200, """{"ok":true}"""))

        assertEquals("Refunds", client.shapingRuns().single().title)
        assertEquals("s1", client.startShapingRun(NewShapingRun("pitch", "Refunds", "Money back")).id)
        val detail = client.shapingRun("s/1")
        assertEquals(ShapingDoc("# Doc", "h1"), detail.doc)
        assertEquals(PlanBuild("f1", "acme/api", "pr_open"), detail.builds.single())
        assertEquals("h2", client.saveShapingDoc("s1", "# New", "h1"))
        client.finishShapingRun("s1")

        val requests = List(5) { server.next() }
        val base = "/api/sidecar/api/factory/shaping"
        assertEquals(
            listOf("GET $base", "POST $base", "GET $base/s%2F1", "PUT $base/s1/doc", "POST $base/s1/finish"),
            requests.map { "${it.method} ${it.url.encodedPath}" },
        )
        assertJson("""{"kind":"pitch","title":"Refunds","pitch":"Money back"}""", requests[1].text)
        assertJson("""{"content":"# New","hash":"h1"}""", requests[3].text)
    }

    @Test
    fun `a plan is accepted under its hash, after a code when the server wants one`() = runTest {
        server.enqueue(
            json(
                200,
                """{"hash":"h1","doc":"# Doc","title":"Refunds","repos":[{"cloneUrl":"u","criteria":["a"],"buildAndTest":"b","tooling":"t","registered":null}],
                    "lines":[{"id":"default","name":"Default","repos":null}],"problem":null}""",
            ),
        )
        server.enqueue(json(403, """{"error":"reauth_required"}"""))
        server.enqueue(json(200, """{"verifiedAt":1,"validUntil":2}"""))
        server.enqueue(json(200, """{"builds":[]}"""))

        val plan = client.shapingPlan("s1")
        assertEquals(PlanLine("default", "Default", null), plan.lines.single())
        client.acceptShapingPlan("s1", AcceptedPlan("h1", "Refunds", "default", listOf(AcceptedRepo("u", listOf("a"), "b", ""))))

        assertEquals("/api/sidecar/api/factory/shaping/s1/plan", server.next().url.encodedPath)
        val accept = server.next()
        assertEquals("/api/sidecar/api/factory/shaping/s1/accept", accept.url.encodedPath)
        assertJson(
            """{"hash":"h1","title":"Refunds","lineId":"default","repos":[{"cloneUrl":"u","criteria":["a"],"buildAndTest":"b","tooling":""}]}""",
            accept.text,
        )
        assertEquals("/api/auth/reverify", server.next().url.encodedPath)
        assertEquals(accept.text, server.next().text)
        assertEquals(1, codesAsked)
    }

    @Test
    fun `a review's ledger decodes, nulls included`() = runTest {
        val review = """{"id":"p1","round":1,"prNumber":4,"uncovered":[{"behaviour":"b","path":"a.kt","minor":true}],
            "covered":[{"behaviour":"c","path":"a.kt","line":2,"criteria":[1],"quote":null}],"ledgerNotes":["Left out x"],
            "commentsNote":null,"costUsd":0.5}"""
        server.enqueue(json(200, runJson.replace("\"prReviews\":[", "\"prReviews\":[$review,").let { """{"runs":[$it]}""" }))

        val (ledger, without) = client.factoryRuns().single().prReviews
        assertTrue(ledger.uncovered!!.single().minor)
        assertEquals(listOf(1), ledger.covered!!.single().criteria)
        assertEquals(0.5, ledger.costUsd!!, 0.0)
        assertNull(without.covered)
    }

    @Test
    fun `a problem posts to its ticket, and stage times decode`() = runTest {
        server.enqueue(json(200, """{"run":{}}"""))
        server.enqueue(
            json(
                200,
                """{"stages":[{"lineId":"main","lineName":null,"stage":"build","stays":3,"medianSeconds":61.5,"longestSeconds":90}],
                   "slow":[{"runId":"f1","ticketId":null,"stage":"build","since":"2026-12-13T10:00:00Z","longestSeconds":90.2}]}""",
            ),
        )

        client.reportFactoryProblem("f1", "t1", FactoryProblem("It crashes", ""))
        val timing = client.factoryTiming()

        val post = server.next()
        assertEquals("POST", post.method)
        assertEquals("/api/sidecar/api/factory/runs/f1/tickets/t1/problem", post.url.encodedPath)
        assertJson("""{"title":"It crashes","details":""}""", post.text)
        assertEquals("/api/sidecar/api/factory/timing", server.next().url.encodedPath)
        assertEquals(61.5, timing.stages.single().medianSeconds, 0.0)
        assertEquals("f1", timing.slow.single().runId)
    }
}
