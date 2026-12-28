package dev.yarvis.android.ui.artifacts

import dev.yarvis.android.api.ToolActivity
import kotlinx.serialization.json.Json
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class ArtifactLinksTest {
    private val id = "6f1c2b3a-4d5e-4f60-8a9b-0c1d2e3f4a5b"
    private val link = "yarvis://artifact/$id"

    @Test
    fun `it reads an artifact link, with or without a trailing slash`() {
        assertEquals(id, parseArtifactLink(link))
        assertEquals(id, parseArtifactLink("$link/"))
        assertEquals(id, parseArtifactLink("yarvis://artifact/${id.uppercase()}"))
    }

    @Test
    fun `anything that isn't exactly one id is no artifact link`() {
        for (href in listOf("", "yarvis://artifact/", "$link/extra", "${link}x", "https://artifact/$id", "$link\n")) {
            assertNull(href, parseArtifactLink(href))
        }
    }

    @Test
    fun `web links leave the app, and artifact and page links open in it`() {
        assertEquals(LinkAction.Browse("https://example.com"), linkAction("https://example.com", untrusted = false))
        assertEquals(LinkAction.Browse("HTTP://example.com"), linkAction("HTTP://example.com", untrusted = false))
        assertEquals(LinkAction.OpenArtifact(id), linkAction(link, untrusted = false))
        assertEquals(LinkAction.OpenPlace(AppPlace.Tasks), linkAction("yarvis://tab/tasks", untrusted = false))
    }

    @Test
    fun `an untrusted text's web links ask first, and its links into the app do nothing`() {
        assertEquals(LinkAction.AskToBrowse("https://example.com/a?b=c"), linkAction("https://example.com/a?b=c", untrusted = true))
        assertEquals(LinkAction.AskToBrowse("http://example.com/"), linkAction("HTTP://example.com", untrusted = true))
        for (href in listOf(link, "yarvis://tab/tasks", "intent://x#Intent;end")) {
            assertEquals(href, LinkAction.Ignore, linkAction(href, untrusted = true))
        }
    }

    @Test
    fun `the site shown is the one the browser goes to`() {
        assertEquals("evil.example", linkHost("https://google.com%2Fsignin@evil.example/x"))
        assertEquals("evil.example", linkHost("https://evil.example\\@google.com"))
        assertEquals(LinkAction.Ignore, linkAction("https://", untrusted = true))
        assertEquals(LinkAction.AskToBrowse("https://evil.example/@google.com"), linkAction("HTTPS://evil.example\\@google.com", untrusted = true))
    }

    @Test
    fun `other schemes, and pages this app doesn't have, do nothing`() {
        val hrefs = listOf(
            "intent://x#Intent;end", "file:///etc/hosts", "javascript:alert(1)", "tel:1", "relative",
            "yarvis://settings", "yarvis://settings/voice", "yarvis://setup", "yarvis://tab/prs",
        )
        for (href in hrefs) assertEquals(href, LinkAction.Ignore, linkAction(href, untrusted = false))
    }

    @Test
    fun `a page link names exactly one page this app has`() {
        for (place in AppPlace.entries) {
            assertEquals(place, parseAppPlace("yarvis://tab/${place.id}"))
            assertEquals(place, parseAppPlace("yarvis://tab/${place.id}/"))
        }
        for (href in listOf("yarvis://tab", "yarvis://tab/", "yarvis://tab/Tasks", "yarvis://tab/tasks/x", "yarvis://tasks")) {
            assertNull(href, parseAppPlace(href))
        }
    }

    private fun call(name: String, result: String?, args: String = "{}", server: String? = null, status: String = "ok") =
        ToolActivity("c1", name, server, Json.parseToJsonElement(args), status, result)

    @Test
    fun `a tool that wrote an artifact opens the one its result links`() {
        for (tool in listOf("create_artifact", "update_artifact", "create_diagram", "update_diagram")) {
            assertEquals(tool, id, artifactOf(call(tool, """{"id":"$id","title":"Brief","link":"$link"}""")))
        }
    }

    @Test
    fun `a call that names its artifact opens it when the result was cut or has no link`() {
        assertEquals(id, artifactOf(call("get_artifact", """{"title":"x"}""", """{"id":"$id"}""")))
        assertEquals(id, artifactOf(call("update_diagram", """{"bounds":"0…""", """{"id":"$id"}""")))
        assertNull(artifactOf(call("create_diagram", """{"bounds":"0…""", """{"id":"$id"}""")))
    }

    @Test
    fun `failed calls, other tools and an MCP server's tool of the same name open nothing`() {
        val result = """{"link":"$link"}"""
        assertNull(artifactOf(call("create_artifact", result, status = "error")))
        assertNull(artifactOf(call("create_artifact", null, status = "pending")))
        assertNull(artifactOf(call("update_artifact", """{"error":"no artifact with that id"}""", """{"id":"$id"}""")))
        assertNull(artifactOf(call("read_web_page", result)))
        assertNull(artifactOf(call("create_artifact", result, server = "GitHub")))
        assertNull(artifactOf(call("get_artifact", "{}", """{"id":"../x"}""")))
    }

    @Test
    fun `a title can't pose as the result's link`() {
        val result = """{"title":"\"link\":\"yarvis://artifact/00000000-0000-0000-0000-000000000000\"","link":"$link"}"""
        assertEquals(id, artifactOf(call("create_artifact", result)))
    }
}
