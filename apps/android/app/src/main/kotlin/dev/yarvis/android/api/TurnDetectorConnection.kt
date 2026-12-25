package dev.yarvis.android.api

import java.io.IOException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.put
import okhttp3.HttpUrl
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okio.ByteString
import okio.ByteString.Companion.toByteString

/**
 * Reads the detector's messages. A `turn` event is always followed by one
 * binary message holding that turn's audio.
 */
internal class DetectorMessageReader {
    private var turnAnnounced = false

    fun text(message: String): DetectorMessage? {
        val event = runCatching { YarvisJson.parseToJsonElement(message).jsonObject }.getOrNull() ?: return null
        when ((event["type"] as? JsonPrimitive)?.contentOrNull) {
            "speech_start" -> return DetectorMessage.SpeechStart
            "turn" -> turnAnnounced = true
        }
        return null
    }

    fun binary(audio: ByteArray): DetectorMessage? {
        val announced = turnAnnounced
        turnAnnounced = false
        return if (announced) DetectorMessage.Turn(audio) else null
    }
}

/**
 * [TurnDetectorSocket] over `/api/voice/turn-detector/socket`. The token goes in
 * the first message, never the URL. A dropped connection isn't reopened, since
 * the detector would have lost the turn in progress.
 */
internal class OkHttpTurnDetectorSocket private constructor(url: HttpUrl, private val token: String, http: OkHttpClient) :
    TurnDetectorSocket {
    private val opened = CompletableDeferred<Unit>()
    private val received = Channel<DetectorMessage>(Channel.UNLIMITED)
    override val messages: Flow<DetectorMessage> = received.receiveAsFlow()

    private val socket = http.newWebSocket(
        Request.Builder().url(url).build(),
        object : WebSocketListener() {
            private val reader = DetectorMessageReader()

            override fun onOpen(webSocket: WebSocket, response: Response) {
                webSocket.send(
                    buildJsonObject {
                        put("type", "auth")
                        put("token", token)
                    }.toString(),
                )
                opened.complete(Unit)
            }

            override fun onMessage(webSocket: WebSocket, text: String) {
                reader.text(text)?.let(received::trySend)
            }

            override fun onMessage(webSocket: WebSocket, bytes: ByteString) {
                reader.binary(bytes.toByteArray())?.let(received::trySend)
            }

            override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
                // Answer the server's close so the socket is released.
                webSocket.close(code, null)
                received.close()
            }

            override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) {
                opened.completeExceptionally(IOException("could not reach the turn detector", t))
                received.close()
            }
        },
    )

    override fun send(samples: ShortArray) {
        socket.send(pcm16(samples).toByteString())
    }

    // Not a graceful close, which would first send the audio still queued after the user stopped.
    override fun close() = socket.cancel()

    companion object {
        suspend fun open(baseUrl: HttpUrl, token: String, http: OkHttpClient): TurnDetectorSocket {
            val socket = OkHttpTurnDetectorSocket(baseUrl.resolve("api/voice/turn-detector/socket")!!, token, http)
            try {
                socket.opened.await()
            } catch (e: Exception) {
                socket.close()
                throw e
            }
            return socket
        }
    }
}

/** Samples as 16-bit little-endian PCM. */
fun pcm16(samples: ShortArray): ByteArray {
    val bytes = ByteArray(samples.size * 2)
    for (i in samples.indices) {
        val sample = samples[i].toInt()
        bytes[2 * i] = sample.toByte()
        bytes[2 * i + 1] = (sample shr 8).toByte()
    }
    return bytes
}
