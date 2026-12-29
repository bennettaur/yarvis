package dev.yarvis.android.ui.voice

import dev.yarvis.android.api.pcm16
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.math.sqrt

/** Sample rate the turn detector and every speech model here work in. */
const val SPEECH_SAMPLE_RATE = 16_000

/** Hard cap on one push-to-talk recording. */
const val MAX_UTTERANCE_SECONDS = 60

/** RMS above which we consider the user to be speaking (0..1). */
private const val SPEECH_LEVEL = 0.04f

/** RMS a recording has to reach somewhere to have sound in it. Far below quiet speech, so it only catches a muted mic. */
private const val SILENCE_LEVEL = 0.001f

/** 50 ms: short enough that one word in a long recording isn't averaged away. */
private const val LOUDNESS_WINDOW = SPEECH_SAMPLE_RATE / 20

/** One push-to-talk recording: its samples, and whether they are worth sending. */
class Recording(
    private val maxSamples: Int = MAX_UTTERANCE_SECONDS * SPEECH_SAMPLE_RATE,
    /** False when the turn detector says when it hears speech, which it tells apart from other loud sounds. */
    private val speechByLevel: Boolean = true,
) {
    private var samples = ShortArray(SPEECH_SAMPLE_RATE * 4)
    private var size = 0
    private var heardSpeech = false

    val full: Boolean get() = size >= maxSamples

    fun speechDetected() {
        heardSpeech = true
    }

    fun append(chunk: ShortArray) {
        val count = minOf(chunk.size, maxSamples - size)
        if (count <= 0) return
        if (size + count > samples.size) samples = samples.copyOf(minOf(maxOf(samples.size * 2, size + count), maxSamples))
        chunk.copyInto(samples, size, 0, count)
        size += count
        if (speechByLevel && rms(chunk) >= SPEECH_LEVEL) heardSpeech = true
    }

    /**
     * The recording as WAV, or null when it should be dropped. One the cap ended
     * with no speech heard is a mic left open near nobody. A silent one is
     * dropped too: some speech models make up text when given silence, and that
     * would be sent as the user's own words.
     */
    fun finish(): ByteArray? {
        if (full && !heardSpeech) return null
        val silent = (0 until size step LOUDNESS_WINDOW).all { rms(samples, it, minOf(it + LOUDNESS_WINDOW, size)) < SILENCE_LEVEL }
        return if (silent) null else wav(pcm16(samples.copyOf(size)))
    }
}

/** Loudness of [samples] from [from] until [to], 0..1. */
internal fun rms(samples: ShortArray, from: Int = 0, to: Int = samples.size): Float {
    if (to <= from) return 0f
    var sum = 0.0
    for (i in from until to) {
        val sample = samples[i] / 32768.0
        sum += sample * sample
    }
    return sqrt(sum / (to - from)).toFloat()
}

/** Wraps 16 kHz mono 16-bit little-endian PCM in a WAV container, which every speech backend accepts. */
fun wav(pcm: ByteArray): ByteArray {
    val out = ByteBuffer.allocate(44 + pcm.size).order(ByteOrder.LITTLE_ENDIAN)
    out.put("RIFF".toByteArray()).putInt(36 + pcm.size).put("WAVEfmt ".toByteArray())
    // PCM, mono, then the byte rate, block size and bits per sample.
    out.putInt(16).putShort(1).putShort(1).putInt(SPEECH_SAMPLE_RATE).putInt(SPEECH_SAMPLE_RATE * 2).putShort(2).putShort(16)
    out.put("data".toByteArray()).putInt(pcm.size).put(pcm)
    return out.array()
}
