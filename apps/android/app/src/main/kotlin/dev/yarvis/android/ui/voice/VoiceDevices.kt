package dev.yarvis.android.ui.voice

import kotlinx.coroutines.flow.Flow

/** The phone's audio, behind interfaces so [VoiceSession] can be tested without it. */
class VoiceDevices(
    val permission: MicPermission,
    val microphone: Microphone,
    val speaker: Speaker,
    val focus: SoundFocus,
)

fun interface MicPermission {
    fun granted(): Boolean
}

fun interface Microphone {
    /**
     * Opens the microphone and emits 16 kHz mono samples until the collector is
     * cancelled, which closes it. Throws when it can't be opened. Ends or throws
     * when it stops by itself.
     */
    fun record(): Flow<ShortArray>
}

fun interface Speaker {
    /** Returns once the audio has played. Cancelling stops it. */
    suspend fun play(audio: ByteArray)
}

/** The phone's sound, which calls and other apps also want. */
interface SoundFocus {
    /**
     * Asks for the phone's sound. False while a call or another app holds it.
     * [onLost] runs when something else takes it. [onUnplugged] runs when a
     * headset disconnects and sound would move to the loudspeaker.
     */
    fun request(onLost: () -> Unit, onUnplugged: () -> Unit): Boolean
    fun release()
}
