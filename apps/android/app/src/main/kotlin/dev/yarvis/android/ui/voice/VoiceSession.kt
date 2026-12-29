package dev.yarvis.android.ui.voice

import dev.yarvis.android.api.DetectorMessage
import dev.yarvis.android.api.TurnDetectorSocket
import dev.yarvis.android.api.VoiceApi
import dev.yarvis.android.api.VoiceConfig
import dev.yarvis.android.api.VoiceConfigPatch
import dev.yarvis.android.ui.chat.ThreadState
import java.io.IOException
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.minutes
import kotlin.time.TimeMark
import kotlin.time.TimeSource
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancelChildren
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.job
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock

/** Asking for the microphone: [Wanted] until the screen shows the system's prompt, then [Asking]. */
enum class PermissionStep { None, Wanted, Asking }

data class VoiceState(
    val config: VoiceConfig = VoiceConfig(),
    /** False until the server's voice settings first arrive. */
    val loaded: Boolean = false,
    val loadError: String? = null,
    /** The microphone is open, push-to-talk or continuous. */
    val recording: Boolean = false,
    /** Continuous mode or auto-stop is waiting on the turn detector or the microphone. */
    val starting: Boolean = false,
    /** The turn detector's latest output line while [starting], if it printed one. */
    val startingDetail: String? = null,
    /** Continuous mode or auto-stop hears the user mid-turn. */
    val hearing: Boolean = false,
    /** Finished turns waiting for the current reply to end. */
    val queued: Int = 0,
    val transcribing: Boolean = false,
    /** A reply is being read aloud. */
    val speaking: Boolean = false,
    /** A reply has started being read aloud and isn't over, though it can be silent for a while, such as while a tool runs. */
    val replyOpen: Boolean = false,
    val error: String? = null,
    /** Why continuous mode closed the microphone by itself, until the next tap on it, Continuous goes off or the user leaves the chat. */
    val notice: String? = null,
    val permission: PermissionStep = PermissionStep.None,
    /** Android won't ask for the microphone again, so only its settings can allow it. */
    val permissionBlocked: Boolean = false,
    /** The chat shows large controls instead of its text, and reads replies aloud whatever Speak replies is set to. */
    val handsFree: Boolean = false,
) {
    val configured: Boolean get() = config.canTranscribe || config.canSpeak

    /** Without both halves there would be no way to talk, or no way to get the answer. */
    val canGoHandsFree: Boolean get() = config.canTranscribe && config.canSpeak

    val speaksReplies: Boolean get() = config.canSpeak && (config.speakReplies || handsFree)

    /** Continuous mode transcribes while the mic stays open, so only push-to-talk waits for a transcription. */
    val micEnabled: Boolean get() = config.canTranscribe && (!transcribing || config.continuous)

    /** Queued turns count, so the user can take one back before it is sent. */
    val canStop: Boolean get() = recording || starting || transcribing || replyOpen || queued > 0

    /**
     * A screen that times out closes voice, which would stop the user mid-turn or the rest of a reply being read.
     * Hands-free, it would also lose an answer still on its way ([replying]), which only speech delivers.
     */
    fun keepsScreenOn(replying: Boolean): Boolean =
        recording || starting || replyOpen || (handsFree && (transcribing || replying))

    /** The microphone is open and nothing the user said is being heard, transcribed, held or answered aloud. */
    val quiet: Boolean get() = recording && !hearing && !transcribing && !speaking && queued == 0

    /** What voice is doing, or null when it is idle. */
    val status: String?
        get() = when {
            starting -> "Starting turn detection…"
            recording && hearing -> "Hearing you…"
            transcribing -> "Transcribing…"
            recording -> "Listening…"
            speaking -> "Speaking…"
            else -> null
        }
}

private const val DETECTOR_POLL_MS = 1_000L

/** A phone left listening drains its battery, since the open microphone also keeps the screen on. */
internal val IDLE_LIMIT = 5.minutes

/**
 * How long after a reply stops playing a new turn is still checked as its echo.
 * Covers the detector's own delay in confirming speech.
 */
private val ECHO_TAIL = 1_500.milliseconds

/**
 * A turn that starts within [ECHO_TAIL] is only checked for echo when it has at
 * least this many words. That is when the user answers the reply's closing
 * question, and a short answer often repeats one of its words.
 */
private const val ECHO_TAIL_MIN_WORDS = 3

/** Samples behind each level reading: 100 ms. */
private const val LEVEL_WINDOW = SPEECH_SAMPLE_RATE / 10

internal const val NO_SPEECH = "Didn't hear anything, so the recording was dropped. Check your microphone."
internal const val NOT_SENT = "couldn't send what you said; it's been dropped"
internal const val NO_SPEECH_TO_TEXT = "choose a speech-to-text provider and model in Settings → Voice in the web UI"
internal const val AUTO_STOP_UNSUPPORTED = "your Yarvis server doesn't support Auto-stop yet. Update it, then try again."
internal const val REPLY_NOT_SPOKEN = "the reply wasn't read out in full. Exit hands-free to read it."
internal const val MIC_AND_REPLY_STOPPED = "the microphone stopped, and the reply wasn't read out in full. Exit hands-free to read it."

/** Errors that tell the user to leave hands-free, so leaving it clears them. */
private val EXIT_TO_READ = setOf(REPLY_NOT_SPOKEN, MIC_AND_REPLY_STOPPED)
internal const val HANDS_FREE_ENDED = "hands-free turned off: it needs both speech to text and text to speech"
internal const val MIC_STOPPED = "the microphone stopped"
internal const val DETECTOR_LOST = "lost the connection to the turn detector"
internal val IDLE_NOTICE = "The microphone turned off after ${IDLE_LIMIT.inWholeMinutes} minutes with no speech. Tap it to talk again."
internal const val PERMISSION_DENIED = "microphone unavailable: Permission denied"

/**
 * Speech around a chat thread: talk instead of typing, and hear the reply as it
 * streams. The rules are those of the web's `src/lib/useVoice.ts`.
 *
 * It doesn't own the conversation. It uses the thread's own [send], which must
 * mark the turn as spoken and return false when the thread refuses it, and
 * watches the reply the thread is already gathering. It never answers an
 * approval: whatever is said while one waits is held as the next message.
 *
 * What the user finishes saying during a reply is held and sent once the reply
 * ends. Starting to talk stops the spoken reply, and a reply that starts while
 * they talk isn't spoken at all.
 *
 * With auto-stop on, the server's turn detector also ends a push-to-talk
 * recording: one tap, one turn, and the microphone closes.
 *
 * In continuous mode the server's turn detector decides when each turn ends. A
 * turn that starts over the reply and only repeats its words is the reply
 * leaking into the microphone, and is dropped. The microphone closes by itself
 * after [IDLE_LIMIT] with no speech and no reply.
 *
 * Everything here runs on [scope]'s one thread.
 */
class VoiceSession(
    private val api: VoiceApi,
    private val devices: VoiceDevices,
    private val thread: StateFlow<ThreadState>,
    private val scope: CoroutineScope,
    private val clock: TimeSource = TimeSource.Monotonic,
    private val send: (String) -> Boolean,
) {
    private val _state = MutableStateFlow(VoiceState())
    val state: StateFlow<VoiceState> = _state.asStateFlow()

    /** Microphone loudness, 0..1. Apart from [state], since it changes ten times a second. */
    private val _level = MutableStateFlow(0f)
    val level: StateFlow<Float> = _level.asStateFlow()

    private val config get() = _state.value.config
    private val busy get() = thread.value.running

    /** The chat is on screen. The microphone is never open while it isn't. */
    private var visible = false
    private var closed = false

    // The microphone. [mic] covers push-to-talk and continuous mode, from the tap on.
    private var mic: Job? = null
    private var capturing = false
    private var continuousMic = false
    private var utterance: Recording? = null

    /** A push-to-talk recording is open or being opened, or continuous mode hears the user mid-turn. */
    private val userTalking get() = _state.value.hearing || (mic?.isActive == true && !continuousMic)

    // Finished turns: transcribed one at a time, so a quick second turn can't be sent ahead of the first.
    private val turns = CoroutineScope(scope.coroutineContext + SupervisorJob(scope.coroutineContext.job))
    private val inOrder = Mutex()
    private var held = emptyList<String>()

    // The reply being spoken.
    private var turnId: Long? = thread.value.runningId
    private var queue: SpeechQueue? = null
    private var splitter: SentenceSplitter? = null

    /** How much of the reply has already been handed to the splitter. */
    private var spokenThrough = 0

    /** The rest of this reply stays unspoken. A reply already running when the chat opens isn't read from its start. */
    private var silenced = turnId != null

    /** The reply text queued for speech so far, for spotting echo. */
    private var spokenText = ""

    /** The reply text the user's current turn may be an echo of; "" when none was playing or had just played. */
    private var echoReference = ""

    /** The user's current turn started after the reply's speech ended, inside [ECHO_TAIL]. */
    private var echoTail = false
    private var playbackEnded: TimeMark? = null

    private var hasFocus = false

    // Settings go one request at a time, and [edits] lets a reply older than the user's last change be ignored.
    private val settings = Mutex()
    private var edits = 0

    init {
        loadConfig()
        scope.launch { thread.collect(::onThread) }
    }

    // ---- settings ----

    /** Read again as each turn starts: a voice activated on another client must reach the next reply. */
    fun loadConfig() {
        scope.launch {
            settings.withLock {
                val asOf = edits
                try {
                    val loaded = api.voiceConfig()
                    if (asOf == edits) applyConfig(loaded)
                    _state.update { it.copy(loaded = true, loadError = null) }
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    _state.update { it.copy(loadError = "Couldn't load the voice settings: ${e.message}") }
                }
            }
        }
    }

    fun setSpeakReplies(on: Boolean) = change(VoiceConfigPatch(speakReplies = on), config.copy(speakReplies = on))

    fun setContinuous(on: Boolean) = change(VoiceConfigPatch(continuous = on), config.copy(continuous = on))

    fun setAutoStop(on: Boolean) = change(VoiceConfigPatch(autoStop = on), config.copy(autoStop = on))

    /** For this chat on this phone only: Speak replies is shared with every client, so it isn't changed. */
    fun setHandsFree(on: Boolean) {
        _state.update { it.copy(handsFree = on, error = it.error.takeUnless { e -> !on && e in EXIT_TO_READ }) }
        if (!_state.value.speaksReplies) silenceReply()
    }

    // Applied here first: a toggle that waits for a round trip feels broken.
    private fun change(patch: VoiceConfigPatch, local: VoiceConfig) {
        val edit = ++edits
        applyConfig(local)
        scope.launch {
            settings.withLock {
                try {
                    val saved = api.saveVoiceConfig(patch)
                    if (edit == edits) applyConfig(saved)
                    // An older server ignores the field, which would untick the box without a word.
                    if (patch.autoStop == true && !saved.autoStop) fail(AUTO_STOP_UNSUPPORTED)
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    fail("Couldn't save the voice settings: ${e.message}")
                }
            }
        }
    }

    private fun applyConfig(config: VoiceConfig) {
        _state.update { it.copy(config = config, notice = it.notice.takeIf { config.continuous }) }
        // The reply would be neither shown nor read out.
        if (_state.value.handsFree && !_state.value.canGoHandsFree) {
            _state.update { it.copy(handsFree = false) }
            fail(HANDS_FREE_ENDED)
        }
        if (mic?.isActive != true) return
        if (!config.canTranscribe) {
            closeMic()
            fail(NO_SPEECH_TO_TEXT)
        } else if (continuousMic && !config.continuous) {
            closeMic()
        }
    }

    // ---- what the user does ----

    /** Ends voice for good: returning to the chat doesn't bring it back. */
    fun close() {
        closed = true
        setVisible(false)
    }

    fun setVisible(visible: Boolean) {
        if (visible && closed) return
        // A reply that started while the chat was off screen isn't read from its start.
        if (visible && !this.visible && busy) silenced = true
        this.visible = visible
        if (!visible) {
            replyInterrupted(::cancel)
            _state.update { it.copy(notice = null) }
        }
    }

    /**
     * The chat's screen stopped. A rotation rebuilds it without leaving the chat,
     * so voice carries on. If the app goes to the background before the new screen
     * appears, [ChatVoiceViewModel] ends voice instead.
     */
    fun screenStopped(rotating: Boolean) {
        if (!rotating) setVisible(false)
    }

    /** Opens the microphone, asking for permission first when the app doesn't have it. A second tap changes nothing. */
    fun startListening() {
        val s = _state.value
        if (!visible || !s.micEnabled || mic?.isActive == true || s.permission != PermissionStep.None) return
        _state.update { it.copy(error = null, notice = null, permissionBlocked = false) }
        if (devices.permission.granted()) openMic() else _state.update { it.copy(permission = PermissionStep.Wanted) }
    }

    /** The screen is showing the system's prompt, so it must not show a second one. */
    fun permissionAsked() = _state.update { it.copy(permission = PermissionStep.Asking) }

    /** [canAskAgain] is false once Android stops showing its prompt for this app. */
    fun permissionAnswered(granted: Boolean, canAskAgain: Boolean) {
        // Leaving the chat while the prompt was up takes back the tap.
        if (_state.value.permission == PermissionStep.None) return
        _state.update { it.copy(permission = PermissionStep.None) }
        when {
            !granted -> _state.update { it.copy(error = PERMISSION_DENIED, permissionBlocked = !canAskAgain) }
            visible && _state.value.micEnabled -> openMic()
        }
    }

    /** Push-to-talk, auto-stop included: ends the recording and sends it. Continuous: closes the microphone. */
    fun stopListening() = if (utterance != null) finishUtterance() else closeMic()

    /** Drops the recording, transcriptions and held turns, silences speech and closes the microphone. */
    fun cancel() {
        turns.coroutineContext.cancelChildren()
        held = emptyList()
        _state.update { it.copy(queued = 0, transcribing = false, permission = PermissionStep.None) }
        closeMic()
        silenceReply()
    }

    /** Hands-free's Stop: [cancel], then [stopTurn]. In that order, or a queued turn would be sent as the reply ends. */
    fun stopAll(stopTurn: () -> Unit) {
        cancel()
        stopTurn()
    }

    /** Stops speaking the current reply. Its text still arrives. */
    fun silenceReply() {
        if (busy) silenced = true
        endSpeech()
    }

    // ---- microphone ----

    private fun openMic() {
        val previous = mic
        val continuous = config.continuous
        val autoStop = config.autoStop
        continuousMic = continuous
        // Talking over the phone's own loudspeaker would put the reply in the recording.
        if (!continuous) silenceReply()
        // Lazy, so [mic] is set before anything in it can close it.
        val job = scope.launch(start = CoroutineStart.LAZY) {
            previous?.join()
            try {
                when {
                    continuous -> withTurnDetector { socket ->
                        launch { closeWhenIdle() }
                        capture(socket::send)
                    }
                    autoStop -> withTurnDetector { socket -> recordUtterance(socket::send) }
                    else -> recordUtterance()
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                currentCoroutineContext().ensureActive()
                closeMic()
                fail(e.message ?: "microphone unavailable")
            }
        }
        mic = job
        job.start()
    }

    /** With auto-stop, [onSamples] streams the recording to the turn detector. It is kept here too, so a second tap can send it early. */
    private suspend fun recordUtterance(onSamples: ((ShortArray) -> Unit)? = null) {
        val recording = Recording(speechByLevel = onSamples == null)
        utterance = recording
        capture { samples ->
            onSamples?.invoke(samples)
            recording.append(samples)
            if (recording.full) finishUtterance()
        }
    }

    /**
     * Connects to the turn detector and runs [listen], which streams the
     * microphone to it. The detector is a process the server starts on first
     * use, and that first start downloads its models, so it can take minutes.
     */
    private suspend fun withTurnDetector(listen: suspend CoroutineScope.(TurnDetectorSocket) -> Unit) {
        _state.update { it.copy(starting = true) }
        var status = api.startTurnDetector()
        while (status.state == "starting") {
            delay(DETECTOR_POLL_MS)
            status = api.turnDetector()
            _state.update { it.copy(startingDetail = status.log.lastOrNull()) }
        }
        if (status.state != "running") {
            val detail = status.error ?: status.log.lastOrNull() ?: "detector is ${status.state}"
            throw IOException("turn detector didn't start: $detail")
        }
        val socket = api.openTurnDetector()
        try {
            coroutineScope {
                launch {
                    socket.messages.collect(::onDetector)
                    throw IOException(DETECTOR_LOST)
                }
                listen(socket)
            }
        } finally {
            socket.close()
        }
    }

    private suspend fun closeWhenIdle() {
        combine(_state, thread) { voice, thread -> voice.quiet && thread.runningId == null }
            .distinctUntilChanged()
            .collectLatest { idle ->
                if (!idle) return@collectLatest
                delay(IDLE_LIMIT)
                closeMic()
                _state.update { it.copy(notice = IDLE_NOTICE) }
            }
    }

    /** Records until cancelled. Always throws, since a microphone that ends by itself is a failure. */
    private suspend fun capture(onSamples: (ShortArray) -> Unit) {
        capturing = true
        if (!holdFocus()) throw IOException("microphone unavailable: a call or another app is using the phone's sound")
        var opened = false
        var sum = 0f
        var count = 0
        try {
            devices.microphone.record().collect { samples ->
                if (!opened) {
                    opened = true
                    _state.update { it.copy(recording = true, starting = false, startingDetail = null) }
                }
                sum += rms(samples) * samples.size
                count += samples.size
                if (count >= LEVEL_WINDOW) {
                    _level.value = sum / count
                    sum = 0f
                    count = 0
                }
                onSamples(samples)
            }
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            if (!opened) throw IOException("microphone unavailable: ${e.message}", e)
        }
        throw IOException(MIC_STOPPED)
    }

    private fun closeMic() {
        mic?.cancel()
        utterance = null
        capturing = false
        continuousMic = false
        _level.value = 0f
        _state.update { it.copy(recording = false, starting = false, startingDetail = null, hearing = false) }
        releaseFocusWhenIdle()
    }

    // ---- turns ----

    private fun finishUtterance() {
        val finished = utterance ?: return
        val opened = _state.value.recording
        closeMic()
        val wav = finished.finish()
        if (wav == null) {
            if (opened) fail(NO_SPEECH)
            return
        }
        transcribeTurn(wav, ::sendOrHold)
    }

    private fun onDetector(message: DetectorMessage) = when (message) {
        DetectorMessage.SpeechStart -> onSpeechStart()
        is DetectorMessage.Turn -> onTurn(message.pcm)
    }

    /**
     * Cutting in: the user talking over the reply means they want to be heard. A
     * reply that hasn't started speaking yet is silenced too, or it would talk
     * over them.
     */
    private fun onSpeechStart() {
        _state.update { it.copy(hearing = true) }
        utterance?.speechDetected()
        val replyPlaying = queue?.playing == true
        val justPlayed = playbackEnded?.let { it.elapsedNow() < ECHO_TAIL } == true
        echoReference = if (replyPlaying || justPlayed) spokenText else ""
        echoTail = !replyPlaying && justPlayed
        silenceReply()
    }

    private fun onTurn(pcm: ByteArray) {
        // Auto-stop: the reply was silenced when the microphone opened, so there is no echo to check for.
        if (utterance != null) {
            closeMic()
            transcribeTurn(wav(pcm), ::sendOrHold)
            return
        }
        _state.update { it.copy(hearing = false) }
        // Taken and cleared here, so one speech start's reference never applies to a later turn.
        val reference = echoReference
        val inTail = echoTail
        echoReference = ""
        echoTail = false
        transcribeTurn(wav(pcm)) { text ->
            val tooShortForTail = inTail && wordCount(text) < ECHO_TAIL_MIN_WORDS
            val echo = reference.isNotEmpty() && !tooShortForTail && looksLikeEcho(text, reference)
            if (!echo) sendOrHold(text)
        }
    }

    private fun transcribeTurn(wav: ByteArray, deliver: (String) -> Unit) {
        turns.launch {
            inOrder.withLock {
                val text = transcribe(wav)
                if (!text.isNullOrEmpty()) deliver(text)
            }
        }
    }

    private suspend fun transcribe(wav: ByteArray): String? {
        if (!config.canTranscribe) {
            fail(NO_SPEECH_TO_TEXT)
            return null
        }
        _state.update { it.copy(transcribing = true, error = null) }
        try {
            return api.transcribe(config, wav).trim()
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            fail(e.message ?: "transcribe failed")
            return null
        } finally {
            // A cancelled one was already cleared, and a newer turn may be transcribing by now.
            if (currentCoroutineContext().job.isActive) _state.update { it.copy(transcribing = false) }
        }
    }

    private fun sendOrHold(text: String) {
        if (busy || held.isNotEmpty()) {
            setHeld(held + text)
        } else if (!send(text)) {
            // Tried once more, now or when the reply that got in first ends. A second refusal drops it.
            setHeld(listOf(text))
            sendHeld()
        }
    }

    private fun setHeld(texts: List<String>) {
        held = texts
        _state.update { it.copy(queued = texts.size) }
    }

    /** Held turns go out as one message: they were one follow-up, split only by pauses. A refusal drops them. */
    private fun sendHeld() {
        if (busy || held.isEmpty()) return
        val text = held.joinToString(" ")
        setHeld(emptyList())
        if (!send(text)) fail(NOT_SENT)
    }

    // ---- the reply ----

    private fun onThread(thread: ThreadState) {
        val now = thread.runningId
        if (now != turnId) {
            if (turnId != null) finishReply()
            turnId = now
            // Silent to its end, or it would start from the top once the user stops talking.
            silenced = now != null && userTalking
            if (now != null) loadConfig()
        }
        thread.streaming?.let(::speakNew)
        if (now == null) sendHeld()
    }

    private fun speakNew(reply: String) {
        if (!_state.value.speaksReplies || silenced || !visible || reply.length <= spokenThrough) return
        val splitter = splitter ?: startSpeech() ?: return
        val delta = reply.substring(spokenThrough)
        spokenThrough = reply.length
        splitter.push(delta).forEach(::speakChunk)
    }

    private fun startSpeech(): SentenceSplitter? {
        // The last reply's tail may still be playing; the new reply replaces it.
        endSpeech()
        spokenText = ""
        queue = SpeechQueue(
            scope,
            synthesize = { text -> api.speak(config, text) },
            play = devices.speaker::play,
            // One unspeakable sentence shouldn't silence the rest of the reply.
            onError = { fail(it.message ?: "audio playback failed") },
        )
        if (!holdFocus()) {
            replyInterrupted(::silenceReply)
            return null
        }
        _state.update { it.copy(replyOpen = true) }
        return SentenceSplitter().also { splitter = it }
    }

    private fun speakChunk(chunk: String) {
        val speech = queue ?: return
        spokenText += " $chunk"
        speech.push(chunk)
        _state.update { it.copy(speaking = true) }
        scope.launch {
            speech.drain()
            if (queue === speech && !speech.playing) onPlayed()
        }
    }

    /**
     * Everything queued so far has played. The reply may still be running, such
     * as while an approval waits, so the splitter stays for the rest of it.
     */
    private fun onPlayed() {
        playbackEnded = clock.markNow()
        if (splitter == null) endSpeech() else _state.update { it.copy(speaking = false) }
    }

    /** Speaks the reply's last partial sentence. [onPlayed] ends the speech once it has played. */
    private fun finishReply() {
        splitter?.flush()?.forEach(::speakChunk)
        splitter = null
        spokenThrough = 0
        if (queue?.playing == false) endSpeech()
    }

    private fun endSpeech() {
        // Cleared first: cancelling can wake [speakChunk]'s wait at once, which would take this for the audio ending.
        val ending = queue
        queue = null
        ending?.cancel()
        splitter = null
        spokenThrough = 0
        _state.update { it.copy(speaking = false, replyOpen = false) }
        releaseFocusWhenIdle()
    }

    // ---- the phone's sound ----

    private fun holdFocus(): Boolean {
        if (!hasFocus) hasFocus = devices.focus.request(onLost = ::onFocusLost, onUnplugged = { replyInterrupted(::silenceReply) })
        return hasFocus
    }

    private fun releaseFocusWhenIdle() {
        if (!hasFocus || capturing || queue != null) return
        hasFocus = false
        devices.focus.release()
    }

    /** A call came in, or another app started playing. */
    private fun onFocusLost() {
        // Can still arrive just after the focus was given back.
        if (!hasFocus) return
        val listening = mic?.isActive == true
        val replyLost = replyInterrupted(::cancel)
        if (listening) fail(if (replyLost) MIC_AND_REPLY_STOPPED else MIC_STOPPED)
    }

    /**
     * Runs [silence] for something other than the user, and answers whether it said that a reply was lost.
     * It only does in hands-free, where the text isn't on screen.
     */
    private fun replyInterrupted(silence: () -> Unit): Boolean {
        val lost = _state.value.handsFree && ((busy && !silenced) || _state.value.replyOpen)
        silence()
        if (lost) fail(REPLY_NOT_SPOKEN)
        return lost
    }

    // Clears [VoiceState.permissionBlocked], so another error isn't shown with a button for the phone's settings.
    private fun fail(message: String) = _state.update { it.copy(error = message, permissionBlocked = false) }
}

private val ThreadState.runningId: Long? get() = turn?.takeIf { it.running }?.id
