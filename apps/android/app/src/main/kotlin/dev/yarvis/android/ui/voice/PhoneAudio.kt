package dev.yarvis.android.ui.voice

import android.Manifest
import android.annotation.SuppressLint
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioRecord
import android.media.MediaDataSource
import android.media.MediaPlayer
import android.media.MediaRecorder
import android.media.audiofx.AcousticEchoCanceler
import android.media.audiofx.AudioEffect
import android.media.audiofx.AutomaticGainControl
import android.media.audiofx.NoiseSuppressor
import androidx.core.content.ContextCompat
import java.io.IOException
import kotlin.coroutines.resume
import kotlin.coroutines.resumeWithException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.flow.flowOn
import kotlinx.coroutines.suspendCancellableCoroutine

fun phoneVoiceDevices(context: Context) = VoiceDevices(
    permission = {
        ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
    },
    microphone = PhoneMicrophone,
    speaker = PhoneSpeaker,
    focus = PhoneSoundFocus(context),
)

private val SPEECH: AudioAttributes = AudioAttributes.Builder()
    .setUsage(AudioAttributes.USAGE_ASSISTANT)
    .setContentType(AudioAttributes.CONTENT_TYPE_SPEECH)
    .build()

/** 32 ms, the detector's own frame. */
private const val FRAME_SAMPLES = 512

private object PhoneMicrophone : Microphone {
    override fun record(): Flow<ShortArray> = flow {
        val record = open()
        var effects = emptyList<AudioEffect>()
        try {
            effects = echoControls(record.audioSessionId)
            record.startRecording()
            if (record.recordingState != AudioRecord.RECORDSTATE_RECORDING) throw IOException("another app is using it")
            val frame = ShortArray(FRAME_SAMPLES)
            while (true) {
                val count = record.read(frame, 0, frame.size)
                if (count <= 0) return@flow
                emit(frame.copyOf(count))
            }
        } finally {
            effects.forEach { it.release() }
            record.release()
        }
    }.flowOn(Dispatchers.IO)

    // The caller checks the permission first, and a refusal surfaces as "microphone unavailable".
    @SuppressLint("MissingPermission")
    private fun open(): AudioRecord {
        val channel = AudioFormat.CHANNEL_IN_MONO
        val encoding = AudioFormat.ENCODING_PCM_16BIT
        val smallest = AudioRecord.getMinBufferSize(SPEECH_SAMPLE_RATE, channel, encoding)
        // Half a second, so a busy phone doesn't drop samples.
        val buffer = maxOf(smallest, SPEECH_SAMPLE_RATE)
        // This source turns on the phone's echo cancellation, or a spoken reply would hear itself.
        val record = AudioRecord(MediaRecorder.AudioSource.VOICE_COMMUNICATION, SPEECH_SAMPLE_RATE, channel, encoding, buffer)
        if (record.state != AudioRecord.STATE_INITIALIZED) {
            record.release()
            throw IOException("it couldn't be opened")
        }
        return record
    }

    /** Asked for by name as well, since not every phone turns them on with the source. */
    private fun echoControls(session: Int): List<AudioEffect> = listOfNotNull(
        if (AcousticEchoCanceler.isAvailable()) AcousticEchoCanceler.create(session) else null,
        if (NoiseSuppressor.isAvailable()) NoiseSuppressor.create(session) else null,
        if (AutomaticGainControl.isAvailable()) AutomaticGainControl.create(session) else null,
    ).onEach { it.enabled = true }
}

/** Plays from memory, so speech never reaches the phone's storage. */
private object PhoneSpeaker : Speaker {
    override suspend fun play(audio: ByteArray) {
        val player = MediaPlayer()
        try {
            suspendCancellableCoroutine { done ->
                player.setAudioAttributes(SPEECH)
                player.setOnPreparedListener { it.start() }
                player.setOnCompletionListener { if (done.isActive) done.resume(Unit) }
                player.setOnErrorListener { _, _, _ ->
                    if (done.isActive) done.resumeWithException(IOException("audio playback failed"))
                    true
                }
                player.setDataSource(MemorySource(audio))
                player.prepareAsync()
            }
        } finally {
            player.release()
        }
    }
}

private class MemorySource(private val audio: ByteArray) : MediaDataSource() {
    override fun readAt(position: Long, buffer: ByteArray, offset: Int, size: Int): Int {
        if (position >= audio.size) return -1
        val count = minOf(size, audio.size - position.toInt())
        audio.copyInto(buffer, offset, position.toInt(), position.toInt() + count)
        return count
    }

    override fun getSize(): Long = audio.size.toLong()

    override fun close() = Unit
}

private class PhoneSoundFocus(private val context: Context) : SoundFocus {
    private val manager = context.getSystemService(AudioManager::class.java)
    private var held: Pair<AudioFocusRequest, BroadcastReceiver>? = null

    override fun request(onLost: () -> Unit, onUnplugged: () -> Unit): Boolean {
        // Exclusive, so a notification's sound isn't recorded as part of what the user says.
        val request = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN_TRANSIENT_EXCLUSIVE)
            .setAudioAttributes(SPEECH)
            .setOnAudioFocusChangeListener { change ->
                // A sound that only wants others quieter is no reason to stop.
                if (change == AudioManager.AUDIOFOCUS_LOSS || change == AudioManager.AUDIOFOCUS_LOSS_TRANSIENT) onLost()
            }
            .build()
        if (manager.requestAudioFocus(request) != AudioManager.AUDIOFOCUS_REQUEST_GRANTED) return false
        val unplugged = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) = onUnplugged()
        }
        ContextCompat.registerReceiver(
            context,
            unplugged,
            IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY),
            ContextCompat.RECEIVER_NOT_EXPORTED,
        )
        held = request to unplugged
        return true
    }

    override fun release() {
        val (request, unplugged) = held ?: return
        held = null
        manager.abandonAudioFocusRequest(request)
        context.unregisterReceiver(unplugged)
    }
}
