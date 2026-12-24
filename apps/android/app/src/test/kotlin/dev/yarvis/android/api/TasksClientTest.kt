package dev.yarvis.android.api

import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.Json
import mockwebserver3.MockWebServer
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Before
import org.junit.Test

class TasksClientTest {
    private val server = MockWebServer()
    private lateinit var client: YarvisClient

    @Before
    fun setUp() {
        server.start()
        client = YarvisClient(server.url("/"), "tok-123", testHttp) { null }
    }

    @After
    fun tearDown() = server.close()

    @Test
    fun `it lists an owner's open tasks`() = runTest {
        server.enqueue(
            json(
                200,
                """[{"id":"t1","title":"Chase CI","status":"open","scope":"weekly","targetDate":null,"notes":null,
                     "sourceSessionId":null,"createdAt":"2026-11-27T10:00:00.000Z","completedAt":null,"owner":"yarvis","reporter":"yarvis",
                     "reporterName":null,"stage":"blocked","priority":"high","dueAt":null,
                     "progress":[{"at":"2026-11-27T10:00:00.000Z","text":"waiting","by":"user"}]}]""",
            ),
        )

        val task = client.openUserTasks(TaskOwner.Yarvis).single()

        assertEquals(TaskOwner.Yarvis, task.owner)
        assertEquals(TaskScope.Weekly, task.scope)
        assertEquals("blocked", task.stage)
        assertEquals(listOf("waiting"), task.progress.map { it.text })
        val request = server.next()
        assertEquals("/api/sidecar/api/tasks", request.url.encodedPath)
        assertEquals("status=open&owner=yarvis", request.url.query)
    }

    @Test
    fun `a server too old to send an owner sends the user's tasks`() = runTest {
        server.enqueue(json(200, """[{"id":"t1","title":"Ship it","status":"done","scope":"daily","targetDate":"2026-11-27"}]"""))

        val task = client.doneUserTasks(TaskOwner.User, limit = 30).single()

        assertEquals(UserTask("t1", "Ship it", status = "done", scope = TaskScope.Daily, targetDate = "2026-11-27"), task)
        assertEquals("status=done&owner=user&limit=30", server.next().url.query)
    }

    @Test
    fun `create sends a daily task's date and leaves out a weekly one's`() = runTest {
        repeat(2) { server.enqueue(json(201, "{}")) }

        client.createTask(NewTask("Write tests", TaskScope.Daily, "2026-11-27"))
        client.createTask(NewTask("Plan", TaskScope.Weekly))

        val daily = server.next()
        assertEquals("POST", daily.method)
        assertEquals("/api/sidecar/api/tasks", daily.url.encodedPath)
        assertEquals(
            Json.parseToJsonElement("""{"title":"Write tests","scope":"daily","targetDate":"2026-11-27"}"""),
            Json.parseToJsonElement(daily.text),
        )
        assertEquals(Json.parseToJsonElement("""{"title":"Plan","scope":"weekly"}"""), Json.parseToJsonElement(server.next().text))
    }

    @Test
    fun `complete, reopen and delete name the task by its encoded id`() = runTest {
        repeat(3) { server.enqueue(json(200, "{}")) }

        client.completeTask("a/b")
        client.reopenTask("a/b")
        client.deleteTask("a/b")

        val complete = server.next()
        assertEquals("POST", complete.method)
        assertEquals("/api/sidecar/api/tasks/a%2Fb/complete", complete.url.encodedPath)
        val reopen = server.next()
        assertEquals("PATCH", reopen.method)
        assertEquals("/api/sidecar/api/tasks/a%2Fb", reopen.url.encodedPath)
        assertEquals("""{"status":"open"}""", reopen.text)
        val delete = server.next()
        assertEquals("DELETE", delete.method)
        assertEquals("/api/sidecar/api/tasks/a%2Fb", delete.url.encodedPath)
    }

    @Test
    fun `create workspace carries the task and startWork`() = runTest {
        server.enqueue(json(201, """{"id":"w1","name":"Ship it","status":"creating","rootPath":"/w"}"""))

        client.createWorkspace(NewWorkspace("Ship it", repoIds = emptyList(), taskId = "t1", startWork = true))

        assertEquals(
            Json.parseToJsonElement("""{"name":"Ship it","repoIds":[],"taskId":"t1","startWork":true}"""),
            Json.parseToJsonElement(server.next().text),
        )
    }
}
