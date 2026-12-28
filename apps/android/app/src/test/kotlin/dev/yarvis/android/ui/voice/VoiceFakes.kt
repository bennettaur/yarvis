package dev.yarvis.android.ui.voice

import dev.yarvis.android.api.DetectorMessage
import dev.yarvis.android.api.TurnDetectorSocket
import dev.yarvis.android.api.TurnDetectorStatus
import dev.yarvis.android.api.VoiceApi
import dev.yarvis.android.api.VoiceConfig
import dev.yarvis.android.api.VoiceConfigPatch
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.emitAll
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.flow.receiveAsFlow

internal val CONFIGURED = VoiceConfig(sttProvider = "gemini", sttModel = "stt", ttsProvider = "gemini", ttsModel = "tts")

/** 100 ms of a square wave, [amplitude] loud on a 0..1 scale. */
internal fun sound(amplitude: Float = 0.3f, samples: Int = SPEECH_SAMPLE_RATE / 10): ShortArray =
    ShortArray(samples) { ((if (it % 2 == 0) amplitude else -amplitude) * 32767).toInt().toShort() }

internal class FakeVoiceApi(var stored: VoiceConfig = CONFIGURED) : VoiceApi {
    val patches = mutableListOf<VoiceConfigPatch>()
    var configError: Exception? = null
    var saveError: Exception? = null

    /** False for a server from before auto-stop, which ignores the field. */
    var knowsAutoStop = true

    /** When set, the next config read waits for it. */
    var configGate: CompletableDeferred<VoiceConfig>? = null

    var transcript = "turn the build green"
    var transcribeError: Exception? = null

    /** Transcriptions a test answers by hand, one per call, in order. */
    val transcribeGates = ArrayDeque<CompletableDeferred<String>>()
    val transcribed = mutableListOf<ByteArray>()
    val spoken = mutableListOf<String>()

    var detector = TurnDetectorStatus("running")
    var openError: Exception? = null
    var openGate: CompletableDeferred<Unit>? = null
    val sockets = mutableListOf<FakeSocket>()

    override suspend fun voiceConfig(): VoiceConfig {
        configError?.let { throw it }
        return configGate?.also { configGate = null }?.await() ?: stored
    }

    override suspend fun saveVoiceConfig(patch: VoiceConfigPatch): VoiceConfig {
        saveError?.let { throw it }
        patches += patch
        stored = stored.copy(
            speakReplies = patch.speakReplies ?: stored.speakReplies,
            continuous = patch.continuous ?: stored.continuous,
            autoStop = patch.autoStop?.takeIf { knowsAutoStop } ?: stored.autoStop,
        )
        return stored
    }

    override suspend fun transcribe(config: VoiceConfig, wav: ByteArray): String {
        transcribed += wav
        transcribeGates.removeFirstOrNull()?.let { return it.await() }
        transcribeError?.let { throw it }
        return transcript
    }

    override suspend fun speak(config: VoiceConfig, text: String): ByteArray {
        spoken += text
        return text.toByteArray()
    }

    override suspend fun turnDetector() = detector

    override suspend fun startTurnDetector() = detector

    override suspend fun openTurnDetector(): TurnDetectorSocket {
        openGate?.await()
        openError?.let { throw it }
        return FakeSocket().also { sockets += it }
    }
}

internal class FakeSocket : TurnDetectorSocket {
    private val incoming = Channel<DetectorMessage>(Channel.UNLIMITED)
    override val messages: Flow<DetectorMessage> = incoming.receiveAsFlow()
    val sent = mutableListOf<ShortArray>()
    var closed = false

    fun speechStart() = check(incoming.trySend(DetectorMessage.SpeechStart).isSuccess)
    fun turn() = check(incoming.trySend(DetectorMessage.Turn(ByteArray(4))).isSuccess)

    /** The connection going away by itself. */
    fun drop() = incoming.close()

    override fun send(samples: ShortArray) {
        sent += samples
    }

    override fun close() {
        closed = true
    }
}

internal class FakeMicrophone : Microphone {
    var openError: Exception? = null
    var opens = 0

    /** How many recordings are open now. */
    var open = 0
    private var samples = Channel<ShortArray>(Channel.UNLIMITED)

    override fun record(): Flow<ShortArray> = flow {
        openError?.let { throw it }
        opens++
        open++
        samples = Channel(Channel.UNLIMITED)
        // The first frame is what tells the session the microphone is open.
        samples.trySend(ShortArray(0))
        try {
            emitAll(samples.receiveAsFlow())
        } finally {
            open--
        }
    }

    fun hear(chunk: ShortArray = sound()) = check(samples.trySend(chunk).isSuccess)

    /** The microphone stopping by itself. */
    fun fail() = samples.close()
}

internal class FakeSpeaker : Speaker {
    val started = mutableListOf<String>()
    var playing: String? = null
    private var finished = CompletableDeferred<Unit>()

    override suspend fun play(audio: ByteArray) {
        val text = String(audio)
        started += text
        playing = text
        finished = CompletableDeferred()
        try {
            finished.await()
        } finally {
            playing = null
        }
    }

    fun finish() = finished.complete(Unit)
}

internal class FakeFocus : SoundFocus {
    var available = true
    var held = false
    private var lost: () -> Unit = {}
    private var unplugged: () -> Unit = {}

    override fun request(onLost: () -> Unit, onUnplugged: () -> Unit): Boolean {
        check(!held) { "asked twice" }
        lost = onLost
        unplugged = onUnplugged
        held = available
        return available
    }

    override fun release() {
        held = false
    }

    fun lose() = lost()
    fun unplug() = unplugged()
}

