package dev.yarvis.android.api

import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.test.runTest
import mockwebserver3.MockWebServer
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Before
import org.junit.Test

class ArtifactsClientTest {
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
    fun `it lists artifacts`() = runTest {
        server.enqueue(
            json(
                200,
                """[{"id":"a1","title":"Brief","format":"markdown","createdBy":"heads-down","untrusted":true,"length":12,
                     "createdAt":"2026-12-01T10:00:00.000Z","updatedAt":"2026-12-02T10:00:00.000Z"}]""",
            ),
        )

        assertEquals(
            listOf(ArtifactSummary("a1", "Brief", "markdown", "heads-down", untrusted = true, updatedAt = "2026-12-02T10:00:00.000Z")),
            client.artifacts(),
        )
        assertEquals("/api/sidecar/api/artifacts", server.next().url.encodedPath)
    }

    @Test
    fun `it reads one artifact, and a missing one as null`() = runTest {
        server.enqueue(
            json(
                200,
                """{"id":"a1","title":"Map","format":"excalidraw","createdBy":"chat","untrusted":false,"content":"{}",
                    "createdAt":"2026-12-01T10:00:00.000Z","updatedAt":"2026-12-02T10:00:00.000Z"}""",
            ),
        )
        server.enqueue(json(404, """{"error":"not found"}"""))

        assertTrue(client.artifact("a/1")!!.isDiagram)
        assertNull(client.artifact("a1"))
        assertEquals("/api/sidecar/api/artifacts/a%2F1", server.next().url.encodedPath)
    }

    @Test
    fun `a read the server fails is an error, not a missing artifact`() = runTest {
        server.enqueue(json(500, """{"error":"broken"}"""))

        try {
            client.artifact("a1")
            fail("expected an error")
        } catch (e: ApiException) {
            assertEquals(500, e.status)
        }
    }

    @Test
    fun `the change stream gives each frame's type and skips one it can't read`() = runTest {
        server.enqueue(sse("""{"type":"ping"}""", "nonsense", """{"type":"updated"}""", """{"type":"deleted"}"""))

        assertEquals(listOf("ping", "updated", "deleted"), client.artifactStream("a1").toList())
        assertEquals("/api/sidecar/api/artifacts/a1/stream", server.next().url.encodedPath)
    }

    @Test
    fun `the change stream of a deleted artifact is a 404`() = runTest {
        server.enqueue(json(404, """{"error":"not found"}"""))

        try {
            client.artifactStream("a1").toList()
            fail("expected an error")
        } catch (e: ApiException) {
            assertEquals(404, e.status)
        }
    }

    @Test
    fun `deletes one by its id and several in one request`() = runTest {
        repeat(2) { server.enqueue(json(200, "{}")) }

        client.deleteArtifact("a1")
        client.deleteArtifacts(listOf("a1", "a2"))

        val one = server.next()
        assertEquals("DELETE", one.method)
        assertEquals("/api/sidecar/api/artifacts/a1", one.url.encodedPath)
        val several = server.next()
        assertEquals("POST", several.method)
        assertEquals("/api/sidecar/api/artifacts/delete", several.url.encodedPath)
        assertEquals("""{"ids":["a1","a2"]}""", several.text)
    }
}
