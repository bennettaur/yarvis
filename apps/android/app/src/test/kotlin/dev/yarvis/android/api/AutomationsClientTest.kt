package dev.yarvis.android.api

import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.jsonObject
import mockwebserver3.Dispatcher
import mockwebserver3.MockResponse
import mockwebserver3.MockWebServer
import mockwebserver3.RecordedRequest
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

class AutomationsClientTest {
    private val server = MockWebServer()
    private lateinit var client: YarvisClient

    @Before
    fun setUp() {
        server.start()
        client = YarvisClient(server.url("/"), "tok-123", testHttp) { null }
    }

    @After
    fun tearDown() = server.close()

    private val root = "/api/sidecar/api"
    private val RecordedRequest.line get() = "$method ${url.encodedPath}"
    private val RecordedRequest.json: JsonObject get() = YarvisJson.parseToJsonElement(text).jsonObject

    private val jobJson = """{"id":"j1","name":"Audit","description":null,"cron":"0 9 * * *","prompt":"Look","enabled":false,
        "target":{"kind":"claude-code","cwd":"/repo","model":null,"permissionMode":"plan"},"createdAt":"","updatedAt":""}"""

    @Test
    fun `scheduled jobs decode with their target and last run`() = runTest {
        server.enqueue(
            json(
                200,
                """{"jobs":[{"job":$jobJson,"nextRunAt":null,"cronValid":true,"running":false,
                    "lastRun":{"id":"r1","jobId":"j1","trigger":"schedule","status":"error","output":null,"error":"no","startedAt":"a","finishedAt":"b"}}]}""",
            ),
        )
        val status = client.scheduledJobs().single()
        assertEquals(JobTarget("claude-code", cwd = "/repo", permissionMode = "plan"), status.job.target)
        assertEquals("no", status.lastRun!!.error)
        assertEquals("GET $root/jobs/agent-jobs", server.next().line)
    }

    @Test
    fun `built-in jobs decode with either kind of schedule`() = runTest {
        server.enqueue(
            json(
                200,
                """{"jobs":[{"name":"embed-memories","schedule":{"kind":"interval","everyMs":60000},"running":true},
                    {"name":"recap","schedule":{"kind":"daily","hour":3},"lastStatus":"error","lastError":"no","nextRunAt":"a"}]}""",
            ),
        )
        val (interval, daily) = client.builtInJobs()
        assertEquals(JobSchedule("interval", everyMs = 60_000), interval.schedule)
        assertTrue(interval.running)
        assertEquals(JobSchedule("daily", hour = 3), daily.schedule)
        assertEquals("no", daily.lastError)
        assertEquals("GET $root/jobs", server.next().line)
    }

    @Test
    fun `saving a job sends every field that has a value`() = runTest {
        repeat(2) { server.enqueue(json(200, """{"job":$jobJson}""")) }
        val input = ScheduledJobInput("Audit", null, "0 9 * * *", "Look", enabled = false, target = JobTarget("yarvis"))

        assertEquals("j1", client.createScheduledJob(input).id)
        client.updateScheduledJob("j1", input)

        val created = server.next()
        assertEquals("POST $root/jobs/agent-jobs", created.line)
        assertEquals(
            YarvisJson.parseToJsonElement("""{"name":"Audit","cron":"0 9 * * *","prompt":"Look","enabled":false,"target":{"kind":"yarvis"}}"""),
            created.json,
        )
        assertEquals("PUT $root/jobs/agent-jobs/j1", server.next().line)
    }

    @Test
    fun `a job that is already running is an outcome, not a failure`() = runTest {
        server.enqueue(json(409, """{"ran":false,"status":"busy","detail":"already running"}"""))
        server.enqueue(json(200, """{"ran":true,"status":"error","detail":"no key"}"""))
        assertEquals("busy", client.runScheduledJob("j1").status)
        assertEquals(JobRunOutcome("error", "no key"), client.runBuiltInJob("sync"))
        assertEquals("POST $root/jobs/agent-jobs/j1/run", server.next().line)
        assertEquals("POST $root/jobs/sync/run", server.next().line)
    }

    @Test
    fun `a run the server couldn't start is a failure`() {
        server.enqueue(json(500, """{"error":"broken"}"""))
        assertThrows(ApiException::class.java) { runBlocking { client.runScheduledJob("j1") } }
    }

    @Test
    fun `a run may take longer than an ordinary request`() = runTest {
        val ordinary = testHttp.newBuilder().callTimeout(100, TimeUnit.MILLISECONDS).build()
        val patient = YarvisClient(server.url("/"), "tok-123", ordinary, streamHttp = testHttp) { null }
        server.enqueue(
            MockResponse.Builder().code(200).body("""{"ran":true,"status":"ok"}""").headersDelay(400, TimeUnit.MILLISECONDS).build(),
        )
        assertEquals("ok", patient.runScheduledJob("j1").status)
    }

    @Test
    fun `runs that take long leave room for other requests`() = runTest {
        val finish = CountDownLatch(1)
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                if (!request.url.encodedPath.endsWith("/run")) return json(200, """{"jobs":[]}""")
                finish.await()
                return json(200, """{"ran":true,"status":"ok"}""")
            }
        }
        val runs = List(6) { async(Dispatchers.IO) { client.runScheduledJob("j$it") } }
        repeat(6) { assertTrue(server.next().url.encodedPath.endsWith("/run")) }

        assertTrue(client.scheduledJobs().isEmpty())
        finish.countDown()
        assertEquals(List(6) { "ok" }, runs.awaitAll().map { it.status })
    }

    @Test
    fun `chat tasks, watches and specialists use the web's routes`() = runTest {
        server.enqueue(json(200, """{"tasks":[{"id":"t1","sessionId":"s","title":"T","prompt":"P","dueAt":"a","createdAt":"b","wakesPass":true}]}"""))
        server.enqueue(json(200, """{"cancelled":true}"""))
        server.enqueue(json(200, "{}"))
        server.enqueue(
            json(200, """{"specialists":[{"name":"a","enabled":true,"kind":"task"},{"name":"b","enabled":true,"kind":"decision"},{"name":"c","enabled":false}]}"""),
        )
        assertEquals("P", client.chatTasks().single().prompt)
        client.cancelChatTask("t1")
        client.createWatch("Release", "it is out")
        assertEquals(listOf("a"), client.jobSpecialists().map { it.name })

        assertEquals("GET $root/scheduled-tasks", server.next().line)
        assertEquals("DELETE $root/scheduled-tasks/t1", server.next().line)
        val watch = server.next()
        assertEquals("POST $root/work-streams/quick-task", watch.line)
        assertEquals(
            YarvisJson.parseToJsonElement("""{"kind":"watch","title":"Release","focus":"it is out","priority":"medium","links":[]}"""),
            watch.json,
        )
    }

    @Test
    fun `turning a job off and its history go to the job's own routes`() = runTest {
        server.enqueue(json(200, "{}"))
        server.enqueue(json(200, """{"runs":[]}"""))
        server.enqueue(json(200, "{}"))
        client.setScheduledJobEnabled("j1", false)
        assertFalse(client.scheduledJobRuns("j1").isNotEmpty())
        client.deleteScheduledJob("j1")
        val toggle = server.next()
        assertEquals("PUT $root/jobs/agent-jobs/j1/enabled", toggle.line)
        assertEquals("""{"enabled":false}""", toggle.text)
        assertEquals("GET $root/jobs/agent-jobs/j1/runs", server.next().line)
        assertEquals("DELETE $root/jobs/agent-jobs/j1", server.next().line)
    }
}
