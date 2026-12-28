package dev.yarvis.android.api

import dev.yarvis.android.ui.headsdown.config
import dev.yarvis.android.ui.headsdown.describeFailedCall
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonObject
import mockwebserver3.MockWebServer
import mockwebserver3.RecordedRequest
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

class HeadsDownClientTest {
    private val server = MockWebServer()
    private lateinit var client: YarvisClient

    @Before
    fun setUp() {
        server.start()
        client = YarvisClient(server.url("/"), "tok-123", testHttp) { null }
    }

    @After
    fun tearDown() = server.close()

    private val root = "/api/sidecar/api/heads-down"
    private val RecordedRequest.line get() = "$method ${url.encodedPath}"
    private val RecordedRequest.json: JsonObject get() = YarvisJson.parseToJsonElement(text).jsonObject

    @Test
    fun `status decodes with and without a run`() = runTest {
        server.enqueue(
            json(
                200,
                """{"run":{"id":"r1","focus":null,"status":"active","startedAt":"2026-12-20T10:00:00.000Z","stoppedAt":null,"pausedAt":null,"stopAt":null},
                   "lastPass":{"id":"p1","startedAt":"","finishedAt":"","notes":"Did it","sleepMinutes":20,"sleepReason":null,"error":null},
                   "nextPassAt":null,"passesToday":4,"maxPassesPerDay":100,"model":{"provider":"anthropic","model":"sonnet","source":"saved"}}""",
            ),
        )
        server.enqueue(json(200, """{"run":null,"lastPass":null,"nextPassAt":null,"passesToday":0,"maxPassesPerDay":null,"model":null}"""))

        val running = client.headsDownStatus()
        assertEquals("r1", running.run!!.id)
        assertEquals("Did it", running.lastPass!!.notes)
        assertEquals("sonnet", running.model!!.model)
        assertNull(client.headsDownStatus().run)
        assertEquals("GET $root", server.next().line)
    }

    @Test
    fun `what passes used decodes, and an older server that says nothing does too`() = runTest {
        val usage = """{"inputTokens":1200000,"outputTokens":3000,"cacheReadTokens":900000,"costUsd":0.84,"models":["sonnet"],"steps":7,
            "firstTokenMs":1500,"toolsOffered":31}"""
        server.enqueue(json(200, """{"run":null,"passesToday":2,"usageToday":$usage}"""))
        server.enqueue(json(200, """[{"id":"p1","startedAt":"","usage":$usage},{"id":"p2","startedAt":"","usage":null},{"id":"p3","startedAt":""}]"""))

        assertEquals(1_200_000, client.headsDownStatus().usageToday!!.inputTokens)
        val passes = client.headsDownPasses()
        assertEquals(0.84, passes[0].usage!!.costUsd!!, 0.0)
        assertNull(passes[1].usage)
        assertNull(passes[2].usage)
    }

    @Test
    fun `the scorecard decodes weeks and denied tools`() = runTest {
        server.enqueue(
            json(
                200,
                """{"weeks":[{"start":"2026-12-21","passes":12,"failedPasses":1,"idlePasses":3,"calls":40,"invalidCalls":2,"questions":5,
                   "repeatQuestions":1,"answers":4,"medianAnswerSeconds":90.5,"modelApproved":3,"modelAsked":1,"modelApprovedAnswered":2,
                   "modelApprovedDenied":1,"streamsClosed":6,"tokens":null}],
                   "tools":[{"tool":"mcp:slack:send","weeks":[{"answered":4,"denied":3}]}]}""",
            ),
        )

        val scorecard = client.headsDownScorecard()

        assertEquals("GET $root/scorecard", server.next().line)
        assertEquals(90.5, scorecard.weeks.single().medianAnswerSeconds!!, 0.0)
        assertNull(scorecard.weeks.single().tokens)
        assertEquals(3, scorecard.tools.single().weeks.single().denied)
    }

    @Test
    fun `the run's controls post to their routes`() = runTest {
        repeat(8) { server.enqueue(json(200, "{}")) }

        client.startHeadsDown("Ship it", null)
        client.startHeadsDown("", "2026-12-20T22:00:00Z")
        for (control in HeadsDownControl.entries) client.controlHeadsDown(control)
        client.setHeadsDownStopAt(null)

        val start = server.next()
        assertEquals("POST $root/start", start.line)
        assertEquals("""{"focus":"Ship it"}""", start.text)
        assertEquals("""{"focus":"","stopAt":"2026-12-20T22:00:00Z"}""", server.next().text)
        assertEquals(listOf("stop", "pause", "resume", "wake", "clear").map { "POST $root/$it" }, List(5) { server.next().line })
        val clear = server.next()
        assertEquals("PUT $root/stop-at", clear.line)
        assertEquals("""{"stopAt":null}""", clear.text)
    }

    @Test
    fun `questions are answered by id, dismissed, and their tool allowed`() = runTest {
        server.enqueue(
            json(
                200,
                """[{"id":"h1","kind":"approval","streamId":null,"question":"Merge #12?","situation":null,"options":["approve","deny"],
                   "action":"merge","toolArgs":null,"toolHash":"h1","status":"open","choice":null,"answer":null,"answeredBy":null,"argsHash":null,
                   "usedAt":null,"createdAt":"2026-11-20T10:00:00.000Z","answeredAt":null}]""",
            ),
        )
        repeat(3) { server.enqueue(json(200, "{}")) }

        val question = client.headsDownQuestions().single()
        client.answerHeadsDown(question.id, HeadsDownAnswer(choice = "approve"))
        client.dismissHeadsDown("a/b")
        client.stopAllowingHeadsDownTool("mcp:slack:send")

        assertEquals(listOf("approve", "deny"), question.options)
        assertEquals("h1", question.toolHash)
        assertEquals("GET $root/questions", server.next().line)
        val answer = server.next()
        assertEquals("POST $root/questions/h1/answer", answer.line)
        assertEquals("""{"choice":"approve"}""", answer.text)
        assertEquals("POST $root/questions/a%2Fb/dismiss", server.next().line)
        val stop = server.next()
        assertTrue(stop.line, stop.line.startsWith("PUT $root/allowed-tools/mcp"))
        assertEquals("""{"allowed":false}""", stop.text)
    }

    @Test
    fun `a tool is allowed by the hash the user was asked about, and one that changed isn't`() = runTest {
        server.enqueue(json(200, """{"updated":["mcp:slack:send"],"changed":[],"missing":[]}"""))
        server.enqueue(json(200, """{"updated":[],"changed":["mcp:slack:send"],"missing":[]}"""))
        val tool = SeenTool("mcp:slack:send", "h1")

        assertTrue(client.allowTool(tool, chat = false, headsDown = true))
        assertFalse(client.allowTool(tool, chat = true, headsDown = false))

        val allow = server.next()
        assertEquals("PUT /api/sidecar/api/mcp/tools/consent", allow.line)
        assertEquals("""{"tools":[{"id":"mcp:slack:send","contentHash":"h1"}],"headsDown":true}""", allow.text)
        assertEquals("""{"tools":[{"id":"mcp:slack:send","contentHash":"h1"}],"chat":"auto"}""", server.next().text)
    }

    @Test
    fun `a rating and a server's trust carry what the user was shown`() = runTest {
        server.enqueue(json(200, """{"updated":["mcp:slack:send"],"changed":[],"missing":[]}"""))
        server.enqueue(json(200, """{"updated":[],"changed":["mcp:slack:send"],"missing":[]}"""))
        server.enqueue(json(200, "{}"))
        val tool = SeenTool("mcp:slack:send", "h1")

        assertTrue(client.rateTool(tool, suggestedRisk = "write", risk = "read"))
        assertFalse(client.rateTool(tool, suggestedRisk = "write", risk = "read"))
        client.trustMcpServer(McpServer("s1", "Slack", command = "npx", args = listOf("slack"), endpointHash = "e1"), trusted = true)

        val rate = server.next()
        assertEquals("PUT /api/sidecar/api/mcp/tools/risk", rate.line)
        assertEquals("""{"tools":[{"id":"mcp:slack:send","contentHash":"h1","suggestedRisk":"write","risk":"read"}]}""", rate.text)
        server.next()
        val trust = server.next()
        assertEquals("PUT /api/sidecar/api/mcp/servers/s1/trust", trust.line)
        assertEquals("""{"trusted":true,"endpointHash":"e1"}""", trust.text)
    }

    @Test
    fun `a tool's rating is read by id, and one that is gone reads as null`() = runTest {
        server.enqueue(json(200, """{"id":"mcp:slack:send","contentHash":"h1","suggestedRisk":"write","confirmedRisk":"high",
            "server":{"id":"s1","name":"Slack","url":null,"command":"npx","args":["slack-mcp"],"trusted":true,"endpointHash":"e1"}}"""))
        server.enqueue(json(404, """{"error":"not found"}"""))
        server.enqueue(json(500, "{}"))

        val tool = client.mcpTool("mcp:slack:send")!!
        assertEquals("high", tool.risk)
        assertEquals(McpServer("s1", "Slack", command = "npx", args = listOf("slack-mcp"), trusted = true, endpointHash = "e1"), tool.server)
        assertNull(client.mcpTool("mcp:slack:gone"))
        assertEquals(500, (runCatching { client.mcpTool("mcp:slack:send") }.exceptionOrNull() as ApiException).status)
        assertEquals("GET /api/sidecar/api/mcp/tools/mcp%3Aslack%3Asend", server.next().line)
    }

    @Test
    fun `the page's other lists decode from their routes`() = runTest {
        server.enqueue(json(200, """[{"id":"h1","kind":"approval","question":"Send it?","options":[],"action":"mcp:slack:send","status":"answered","createdAt":""}]"""))
        server.enqueue(json(200, """[{"id":"p1","startedAt":"","finishedAt":null,"failedCalls":[{"name":null,"server":null,"error":"403","noResult":false}]}]"""))
        server.enqueue(json(200, """[{"id":"m1","body":"Hi","createdAt":"","seenAt":null}]"""))
        server.enqueue(json(200, """[{"id":"mcp:slack:send","name":"send"}]"""))
        server.enqueue(json(200, """{"keepDisplayOn":true,"duringHeadsDown":false}"""))

        assertEquals("h1", client.headsDownAutoApprovals().single().id)
        assertEquals("tool: 403", describeFailedCall(client.headsDownPasses().single().failedCalls.single()))
        assertEquals("Hi", client.headsDownMessages().single().body)
        assertEquals("send", client.headsDownAllowedTools().single().name)
        assertTrue(client.keepAwakeConfig().keepDisplayOn)

        assertEquals(
            listOf("GET $root/auto-approvals", "GET $root/passes", "GET $root/messages", "GET $root/allowed-tools", "GET /api/sidecar/api/keep-awake/config"),
            List(5) { server.next().line },
        )
    }

    @Test
    fun `work streams decode and change`() = runTest {
        server.enqueue(
            json(
                200,
                """[{"id":"s1","title":"Billing","status":"active","priority":"p1","kind":"work","nextAction":"Merge",
                   "links":[{"id":"l1","ref":{"kind":"pr","url":"https://github.com/a/b/pull/1"},"title":null,"state":"open"}],
                   "ship":{"repo":"a/b","number":1,"url":"https://github.com/a/b/pull/1","stage":"ci","stages":{"ci":{"status":"done","note":"","at":""}},"monitorUntil":null,"log":[]},
                   "comments":[{"id":"c1","body":"Hi","createdAt":"","seenAt":null}]}]""",
            ),
        )
        repeat(2) { server.enqueue(json(200, "{}")) }
        server.enqueue(json(200, """{"headSha":"abc1234def"}"""))
        repeat(4) { server.enqueue(json(200, "{}")) }

        val stream = client.workStreams().single()
        client.setWorkStreamPaused("s1", true)
        client.setWorkStreamStatus("s1", "done")
        assertEquals("abc1234def", client.safeToShipHead("s1"))
        client.markSafeToShip("s1", "abc1234def")
        client.unmarkSafeToShip("s1")
        client.sendHeadsDownMessage("Ask Sam", "s1")
        client.deleteHeadsDownMessage("c1")

        assertEquals("pr", stream.links.single().ref.kind)
        assertEquals("ci", stream.ship!!.stage)
        assertEquals("https://github.com/a/b/pull/1", stream.ship?.url)
        val base = "/api/sidecar/api/work-streams"
        assertEquals("GET $base", server.next().line)
        assertEquals("""{"paused":true}""", server.next().also { assertEquals("PATCH $base/s1", it.line) }.text)
        assertEquals("""{"status":"done"}""", server.next().text)
        assertEquals("GET $base/s1/safe-to-ship", server.next().line)
        assertEquals("""{"headSha":"abc1234def"}""", server.next().also { assertEquals("POST $base/s1/safe-to-ship", it.line) }.text)
        assertEquals("DELETE $base/s1/safe-to-ship", server.next().line)
        assertEquals("""{"body":"Ask Sam","streamId":"s1"}""", server.next().text)
        assertEquals("DELETE $root/messages/c1", server.next().line)
    }

    @Test
    fun `routine changes answer with the new list`() = runTest {
        val list = """{"routines":[{"name":"triage","description":"d","everyMinutes":60,"enabled":true,"source":"builtin","config":{"a":["b"]}}],
            "problems":[{"path":"x.md","message":"bad"}],"userDir":"/r","maxRoutinesPerPass":2}"""
        repeat(5) { server.enqueue(json(200, list)) }

        assertEquals("triage", client.headsDownRoutines().routines.single().name)
        assertEquals("bad", client.reloadHeadsDownRoutines().problems.single().message)
        client.createHeadsDownRoutine(NewHeadsDownRoutine("check", "d", every = "1d", body = "Look"))
        client.setHeadsDownRoutineEnabled("triage", false)
        client.deleteHeadsDownRoutine("triage")

        assertEquals("GET $root/routines", server.next().line)
        assertEquals("POST $root/routines/reload", server.next().line)
        assertEquals("""{"name":"check","description":"d","every":"1d","body":"Look"}""", server.next().text)
        val toggle = server.next()
        assertEquals("PUT $root/routines/triage/enabled", toggle.line)
        assertEquals("""{"enabled":false}""", toggle.text)
        assertEquals("DELETE $root/routines/triage", server.next().line)
    }

    @Test
    fun `saving settings sends cleared fields as null, and always-on only when asked`() = runTest {
        val stored = YarvisJson.encodeToString(HeadsDownConfig.serializer(), config())
        repeat(2) { server.enqueue(json(200, stored)) }

        client.saveHeadsDownConfig(config(), sendAlwaysOn = false)
        client.saveHeadsDownConfig(config(alwaysOn = true), sendAlwaysOn = true)

        val kept = server.next().json
        assertEquals(JsonNull, kept["workingHours"])
        assertEquals(JsonNull, kept["maxPassesPerDay"])
        assertFalse("alwaysOn" in kept)
        assertEquals("true", server.next().json["alwaysOn"].toString())
    }

    @Test
    fun `the stream carries the pass's chat events and skips frames it can't read`() = runTest {
        server.enqueue(
            sse(
                """{"type":"pass-started","passId":"p1"}""",
                "not json",
                """{"type":"pass-event","passId":"p1","event":{"type":"delta","text":"Hi"}}""",
                """{"type":"changed"}""",
            ),
        )

        val events = client.headsDownStream().toList()

        assertEquals(listOf("pass-started", "pass-event", "changed"), events.map { it.type })
        assertEquals("Hi", events[1].event!!.text)
        assertEquals("GET $root/stream", server.next().line)
    }

    @Test
    fun `a pass's messages come out of its detail`() = runTest {
        server.enqueue(json(200, """{"pass":{"id":"p1"},"messages":[{"id":"m1","role":"assistant","content":"Done","toolCalls":null}]}"""))

        assertEquals(listOf(PassMessage("m1", "assistant", "Done")), client.headsDownPassMessages("p1"))
    }
}
