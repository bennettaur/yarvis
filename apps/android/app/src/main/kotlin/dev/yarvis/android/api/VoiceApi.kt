package dev.yarvis.android.api

import kotlinx.coroutines.flow.Flow
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.JsonObject

/** The server's speech routes behind `/api/sidecar`, and its turn detector's socket. */
interface VoiceApi {
    suspend fun voiceConfig(): VoiceConfig

    /** Saves the given fields, leaving the rest as they are. */
    suspend fun saveVoiceConfig(patch: VoiceConfigPatch): VoiceConfig
    suspend fun transcribe(config: VoiceConfig, wav: ByteArray): String

    /** One chunk of speech, in whatever format the provider returned. */
    suspend fun speak(config: VoiceConfig, text: String): ByteArray
    suspend fun turnDetector(): TurnDetectorStatus

    /** Starts the detector if it isn't running. Answers before it is ready. */
    suspend fun startTurnDetector(): TurnDetectorStatus
    suspend fun openTurnDetector(): TurnDetectorSocket
}

/** The speech settings every client shares. The rest of the server's fields aren't needed here. */
@Serializable
data class VoiceConfig(
    val sttProvider: String = "",
    val sttModel: String = "",
    /** ISO-639-1 hint; blank lets the model detect the language. */
    val sttLanguage: String = "",
    val ttsProvider: String = "",
    val ttsModel: String = "",
    val ttsVoice: String = "",
    /** Reference clip for a voice-cloning model, as a base64 audio data URI. */
    val ttsRefAudio: String = "",
    val ttsExtras: JsonObject = JsonObject(emptyMap()),
    val speakReplies: Boolean = true,
    /** Keep the mic open and let the turn detector decide when each turn ends. */
    val continuous: Boolean = false,
    /** Let the turn detector end a push-to-talk recording. Continuous mode takes precedence. */
    val autoStop: Boolean = false,
    /** Saved voice replies are spoken in; blank uses the `tts*` fields. */
    val activeVoiceId: String = "",
) {
    val canTranscribe: Boolean get() = sttProvider.isNotEmpty() && sttModel.isNotEmpty()
    val canSpeak: Boolean get() = activeVoiceId.isNotEmpty() || (ttsProvider.isNotEmpty() && ttsModel.isNotEmpty())
}

@Serializable
data class VoiceConfigPatch(val speakReplies: Boolean? = null, val continuous: Boolean? = null, val autoStop: Boolean? = null)

/** [state] is `stopped`, `starting`, `running` or `failed`. */
@Serializable
data class TurnDetectorStatus(val state: String, val log: List<String> = emptyList(), val error: String? = null)

@Serializable
internal data class Transcript(val text: String)

/** Speech in a saved voice; the server holds its provider, model and clip. */
@Serializable
internal data class SavedVoiceSpeech(val text: String)

@Serializable
internal data class DirectSpeech(
    val provider: String,
    val model: String,
    val text: String,
    val voice: String? = null,
    val refAudio: String? = null,
    val extras: JsonObject? = null,
)

/** An open connection to the turn detector. */
interface TurnDetectorSocket {
    /** What the detector hears. Ends when the connection does. */
    val messages: Flow<DetectorMessage>

    /** Streams 16 kHz mono 16-bit samples. */
    fun send(samples: ShortArray)
    fun close()
}

sealed interface DetectorMessage {
    /** The user started talking. Once per turn. */
    data object SpeechStart : DetectorMessage

    /** A finished turn, as 16 kHz mono 16-bit little-endian PCM. */
    class Turn(val pcm: ByteArray) : DetectorMessage
}
