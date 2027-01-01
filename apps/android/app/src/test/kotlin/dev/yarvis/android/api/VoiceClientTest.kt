package dev.yarvis.android.api

import java.io.IOException
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.withTimeout
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import mockwebserver3.MockResponse
import mockwebserver3.MockWebServer
import mockwebserver3.SocketEffect
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okio.Buffer
import okio.ByteString
import okio.ByteString.Companion.toByteString
import org.junit.After
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Before
import org.junit.Test

class VoiceClientTest {
    private val server = MockWebServer()
    private lateinit var client: YarvisClient

    @Before
    fun setUp() {
        server.start()
        client = YarvisClient(server.url("/"), "tok-123", testHttp) { null }
    }

    @After
    fun tearDown() = server.close()

    private fun audio(vararg bytes: Byte) =
        MockResponse.Builder().setHeader("Content-Type", "audio/mpeg").body(Buffer().write(bytes)).build()

    @Test
    fun `a spoken turn carries the voice source on the wire, and a typed one carries none`() = runTest {
        repeat(2) { server.enqueue(sse("""{"type":"done"}""")) }
        client.streamChat(ChatRequest("s1", "hi", "p", "m", TurnSource.Voice)).toList()
        client.streamChat(ChatRequest("s1", "hi", "p", "m")).toList()
        assertEquals(
            Json.parseToJsonElement("""{"sessionId":"s1","message":"hi","provider":"p","model":"m","source":"voice"}"""),
            Json.parseToJsonElement(server.next().text),
        )
        assertEquals(
            Json.parseToJsonElement("""{"sessionId":"s1","message":"hi","provider":"p","model":"m"}"""),
            Json.parseToJsonElement(server.next().text),
        )
    }

    @Test
    fun `settings are read, and a patch sends only what changed`() = runTest {
        server.enqueue(json(200, """{"sttProvider":"a","sttModel":"b","continuous":true,"translationModel":"x","ttsExtras":{"speed":1.5}}"""))
        server.enqueue(json(200, """{"continuous":false}"""))

        val config = client.voiceConfig()
        assertTrue(config.canTranscribe && config.continuous && config.speakReplies && !config.canSpeak)
        assertEquals("/api/sidecar/api/voice/config", server.next().url.encodedPath)

        assertEquals(false, client.saveVoiceConfig(VoiceConfigPatch(continuous = false)).continuous)
        val patch = server.next()
        assertEquals("PATCH", patch.method)
        assertEquals("""{"continuous":false}""", patch.text)

        server.enqueue(json(200, """{"autoStop":true}"""))
        assertTrue(client.saveVoiceConfig(VoiceConfigPatch(autoStop = true)).autoStop)
        assertEquals("""{"autoStop":true}""", server.next().text)
    }

    @Test
    fun `transcribe sends WAV with the provider, model and any language`() = runTest {
        repeat(2) { server.enqueue(json(200, """{"text":"hola"}""")) }
        val config = VoiceConfig(sttProvider = "custom:abc", sttModel = "org/whisper", sttLanguage = "es")

        assertEquals("hola", client.transcribe(config, byteArrayOf(1, 2)))
        val request = server.next()
        assertEquals("/api/sidecar/api/voice/transcribe", request.url.encodedPath)
        assertEquals("audio/wav", request.headers["Content-Type"])
        assertEquals("custom:abc", request.url.queryParameter("provider"))
        assertEquals("org/whisper", request.url.queryParameter("model"))
        assertEquals("es", request.url.queryParameter("language"))
        assertEquals(byteArrayOf(1, 2).toByteString(), request.body)

        client.transcribe(config.copy(sttLanguage = ""), byteArrayOf(1))
        assertNull(server.next().url.queryParameter("language"))
    }

    @Test
    fun `speak uses the settings, leaving out what isn't set, or the saved voice by id`() = runTest {
        repeat(3) { server.enqueue(audio(1, 2, 3)) }
        val config = VoiceConfig(ttsProvider = "gemini", ttsModel = "tts")

        assertArrayEquals(byteArrayOf(1, 2, 3), client.speak(config, "hi"))
        val plain = server.next()
        assertEquals("/api/sidecar/api/voice/speak", plain.url.encodedPath)
        assertEquals("""{"provider":"gemini","model":"tts","text":"hi"}""", plain.text)

        client.speak(
            config.copy(ttsVoice = "Kore", ttsRefAudio = "data:x", ttsExtras = JsonObject(mapOf("speed" to JsonPrimitive(1.5)))),
            "hi",
        )
        assertEquals(
            """{"provider":"gemini","model":"tts","text":"hi","voice":"Kore","refAudio":"data:x","extras":{"speed":1.5}}""",
            server.next().text,
        )

        client.speak(config.copy(activeVoiceId = "v1"), "hi")
        val saved = server.next()
        assertEquals("/api/sidecar/api/voice/voices/v1/speak", saved.url.encodedPath)
        assertEquals("""{"text":"hi"}""", saved.text)
    }

    @Test
    fun `a refusal carries the server's reason`() = runTest {
        server.enqueue(json(400, """{"error":"Gemini API key not configured"}"""))
        try {
            client.speak(VoiceConfig(ttsProvider = "gemini", ttsModel = "tts"), "hi")
            fail("expected a refusal")
        } catch (e: ApiException) {
            assertEquals("Gemini API key not configured", e.message)
        }
    }

    @Test
    fun `the turn detector is started and polled`() = runTest {
        server.enqueue(json(200, """{"state":"starting","log":[],"error":null}"""))
        server.enqueue(json(200, """{"state":"failed","log":["x"],"error":"no uv"}"""))
        assertEquals("starting", client.startTurnDetector().state)
        val start = server.next()
        assertEquals("POST", start.method)
        assertEquals("/api/sidecar/api/voice/turn-detector/start", start.url.encodedPath)
        assertEquals(TurnDetectorStatus("failed", listOf("x"), "no uv"), client.turnDetector())
        assertEquals("/api/sidecar/api/voice/turn-detector", server.next().url.encodedPath)
    }

    @Test
    fun `the detector's socket signs in first, streams little-endian PCM and hands back turns`() = runTest {
        val received = LinkedBlockingQueue<Any>()
        server.enqueue(
            MockResponse.Builder().webSocketUpgrade(object : WebSocketListener() {
                override fun onMessage(webSocket: WebSocket, text: String) {
                    received.add(text)
                }

                override fun onMessage(webSocket: WebSocket, bytes: ByteString) {
                    received.add(bytes)
                    webSocket.send(byteArrayOf(9, 9).toByteString())
                    webSocket.send("""{"type":"speech_start"}""")
                    webSocket.send("""{"type":"pause","probability":0.1}""")
                    webSocket.send("{not json")
                    webSocket.send("""{"type":"turn","reason":"complete","probability":0.9}""")
                    webSocket.send(byteArrayOf(5, 6).toByteString())
                    webSocket.close(1011, null)
                }
            }).build(),
        )

        val socket = client.openTurnDetector()
        socket.send(shortArrayOf(1, -2))
        // The flow ends when the server closes, which is how a lost connection shows.
        val messages = socket.messages.toList()
        socket.close()

        val request = server.next()
        assertEquals("/api/voice/turn-detector/socket", request.url.encodedPath)
        assertNull(request.url.query)
        assertEquals(Json.parseToJsonElement("""{"type":"auth","token":"tok-123"}"""), Json.parseToJsonElement(received.poll(5, TimeUnit.SECONDS) as String))
        assertEquals(byteArrayOf(1, 0, -2, -1).toByteString(), received.poll(5, TimeUnit.SECONDS))
        assertEquals(2, messages.size)
        assertEquals(DetectorMessage.SpeechStart, messages[0])
        assertArrayEquals(byteArrayOf(5, 6), (messages[1] as DetectorMessage.Turn).pcm)
    }

    @Test
    fun `a connection that drops with no close ends the detector's messages`() = runTest {
        server.enqueue(
            MockResponse.Builder().webSocketUpgrade(object : WebSocketListener() {
                override fun onMessage(webSocket: WebSocket, text: String) = webSocket.cancel()
            }).build(),
        )
        assertTrue(client.openTurnDetector().messages.toList().isEmpty())
    }

    @Test
    fun `speech uses its own HTTP client, and an approval's answer doesn't`() = runTest {
        val voiceHttp = testHttp.newBuilder()
            .addInterceptor { it.proceed(it.request().newBuilder().header("X-Client", "voice").build()) }
            .build()
        val client = YarvisClient(server.url("/"), "tok-123", testHttp, voiceHttp = voiceHttp) { null }
        server.enqueue(json(200, """{"text":"hi"}"""))
        server.enqueue(audio(1))
        server.enqueue(json(200, """{"delivered":true}"""))

        client.transcribe(VoiceConfig(), byteArrayOf(1))
        client.speak(VoiceConfig(), "hi")
        client.answerToolApproval("c1", approved = false)
        assertEquals(listOf("voice", "voice", null), List(3) { server.next().headers["X-Client"] })
    }

    @Test
    fun `a detector socket that can't open fails`() = runTest {
        server.enqueue(json(502, "{}"))
        try {
            client.openTurnDetector()
            fail("expected a failure")
        } catch (e: IOException) {
            assertEquals("could not reach the turn detector", e.message)
        }
    }

    @Test
    fun `a detector socket the server never answers gives up, though the stream client waits forever`() = runBlocking {
        val patient = testHttp.newBuilder().readTimeout(0, TimeUnit.MILLISECONDS).build()
        val client = YarvisClient(server.url("/"), "tok-123", testHttp, patient, detectorTimeout = 100.milliseconds) { null }
        server.enqueue(MockResponse.Builder().onResponseStart(SocketEffect.Stall).build())

        val error = withTimeout(5.seconds) { runCatching { client.openTurnDetector() }.exceptionOrNull() }

        assertEquals("could not reach the turn detector", error?.message)
    }
}
