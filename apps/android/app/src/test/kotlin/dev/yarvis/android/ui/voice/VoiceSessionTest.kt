package dev.yarvis.android.ui.voice

import dev.yarvis.android.api.TurnDetectorStatus
import dev.yarvis.android.api.VoiceConfig
import dev.yarvis.android.api.VoiceConfigPatch
import dev.yarvis.android.data.ChatTurns
import dev.yarvis.android.ui.chat.ThreadState
import java.io.IOException
import kotlin.time.Duration.Companion.milliseconds
import kotlin.time.Duration.Companion.minutes
import kotlin.time.TimeSource
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.UnconfinedTestDispatcher
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.testTimeSource
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

private const val GREEN = "The build is green and the deploy finished a couple of minutes ago."
private const val NEXT = "Done, the logs from the failed run are attached to the incident ticket."

@OptIn(ExperimentalCoroutinesApi::class)
class VoiceSessionTest {
    private val api = FakeVoiceApi()
    private val microphone = FakeMicrophone()
    private val speaker = FakeSpeaker()
    private val focus = FakeFocus()
    private var granted = true

    private val thread = MutableStateFlow(ThreadState())
    private val sent = mutableListOf<String>()

    /** Whether the thread takes a message. An accepted one starts a turn, as the real thread's does. */
    private var accepts = true
    private var nextTurn = 1L

    private val scope = CoroutineScope(SupervisorJob())

    @After
    fun stop() = scope.cancel()

    private fun TestScope.voice(config: VoiceConfig = CONFIGURED, visible: Boolean = true): VoiceSession {
        api.stored = config
        val session = VoiceSession(
            api,
            VoiceDevices({ granted }, microphone, speaker, focus),
            thread,
            CoroutineScope(scope.coroutineContext + UnconfinedTestDispatcher(testScheduler)),
            testTimeSource,
        ) { text ->
            sent += text
            if (accepts) startTurn()
            accepts
        }
        if (visible) session.setVisible(true)
        return session
    }

    /** A session in continuous mode with its microphone open. */
    private fun TestScope.listening(): VoiceSession = voice(CONFIGURED.copy(continuous = true)).also {
        it.startListening()
        assertTrue(it.state.value.recording)
    }

    private val detector get() = api.sockets.last()

    private fun startTurn(reply: String = "") {
        val turn = ChatTurns.Turn(nextTurn++, setOf("s1"), "s1", "hi", source = null, started = TimeSource.Monotonic.markNow(), reply = reply)
        thread.value = ThreadState(turn = turn)
    }

    private fun reply(text: String) {
        thread.value = ThreadState(turn = thread.value.turn!!.copy(reply = text))
    }

    private fun endTurn() {
        thread.value = ThreadState()
    }

    private fun VoiceSession.say(chunk: ShortArray = sound()) {
        startListening()
        microphone.hear(chunk)
        stopListening()
    }

    // ---- settings ----

    @Test
    fun `it waits for the settings, and says which halves are set up`() = runTest {
        val gate = CompletableDeferred<VoiceConfig>()
        api.configGate = gate
        val voice = voice()
        assertFalse(voice.state.value.loaded)

        gate.complete(VoiceConfig(sttProvider = "gemini", sttModel = "stt"))
        assertTrue(voice.state.value.loaded)
        assertTrue(voice.state.value.micEnabled)
        assertFalse(voice.state.value.config.canSpeak)

        assertFalse(voice(VoiceConfig()).state.value.configured)
    }

    @Test
    fun `a failed load is kept apart from other errors, and clears once one works`() = runTest {
        api.configError = IOException("offline")
        val voice = voice()
        assertEquals("Couldn't load the voice settings: offline", voice.state.value.loadError)
        assertNull(voice.state.value.error)

        api.configError = null
        voice.loadConfig()
        assertNull(voice.state.value.loadError)
        assertTrue(voice.state.value.loaded)
    }

    @Test
    fun `a voice activated elsewhere is picked up when the next turn starts`() = runTest {
        val voice = voice()
        api.stored = CONFIGURED.copy(activeVoiceId = "saved")
        startTurn()
        assertEquals("saved", voice.state.value.config.activeVoiceId)
    }

    @Test
    fun `a toggle applies at once, is saved, and a slower load can't undo it`() = runTest {
        val voice = voice()
        val gate = CompletableDeferred<VoiceConfig>()
        api.configGate = gate
        voice.loadConfig()

        voice.setSpeakReplies(false)
        assertFalse(voice.state.value.config.speakReplies)
        gate.complete(CONFIGURED)

        assertFalse(voice.state.value.config.speakReplies)
        assertEquals(listOf(VoiceConfigPatch(speakReplies = false)), api.patches)
    }

    @Test
    fun `a toggle that can't be saved says so`() = runTest {
        val voice = voice()
        api.saveError = IOException("offline")
        voice.setContinuous(true)
        assertEquals("Couldn't save the voice settings: offline", voice.state.value.error)
        assertNull(voice.state.value.loadError)
    }

    @Test
    fun `losing speech-to-text closes the mic in either mode`() = runTest {
        for (continuous in listOf(false, true)) {
            val voice = voice(CONFIGURED.copy(continuous = continuous))
            voice.startListening()
            assertEquals(1, microphone.open)
            api.stored = api.stored.copy(sttProvider = "", ttsProvider = "")
            voice.loadConfig()
            assertEquals(0, microphone.open)
            assertFalse(voice.state.value.recording)
            assertFalse(focus.held)
            assertEquals(NO_SPEECH_TO_TEXT, voice.state.value.error)
        }
    }

    // ---- push to talk ----

    @Test
    fun `a recording is transcribed and sent once the user stops it`() = runTest {
        val voice = voice()
        voice.startListening()
        assertEquals("Listening…", voice.state.value.status)
        assertTrue(focus.held)
        microphone.hear()
        assertTrue(voice.level.value > 0.2f)

        voice.stopListening()

        assertEquals(listOf("turn the build green"), sent)
        assertEquals("RIFF", String(api.transcribed.single().copyOf(4)))
        assertEquals(0, microphone.open)
        assertFalse(focus.held)
        assertEquals(0f, voice.level.value)
        assertNull(voice.state.value.status)
    }

    @Test
    fun `a silent recording is dropped, and trying again clears the message`() = runTest {
        val voice = voice()
        voice.say(sound(amplitude = 0f))
        assertEquals(NO_SPEECH, voice.state.value.error)
        assertTrue(api.transcribed.isEmpty())

        voice.startListening()
        assertNull(voice.state.value.error)
    }

    @Test
    fun `the length cap sends a recording with speech in it and drops one without`() = runTest {
        val voice = voice()
        voice.startListening()
        microphone.hear(sound(samples = MAX_UTTERANCE_SECONDS * SPEECH_SAMPLE_RATE))
        assertFalse(voice.state.value.recording)
        assertEquals(1, sent.size)
        endTurn()

        voice.startListening()
        // Loud enough not to be silence, too quiet to be speech.
        microphone.hear(sound(amplitude = 0.01f, samples = MAX_UTTERANCE_SECONDS * SPEECH_SAMPLE_RATE))
        assertEquals(NO_SPEECH, voice.state.value.error)
        assertEquals(1, sent.size)
        assertEquals(0, microphone.open)
    }

    @Test
    fun `a second tap opens no second microphone`() = runTest {
        val voice = voice()
        voice.startListening()
        voice.startListening()
        assertEquals(1, microphone.opens)
    }

    @Test
    fun `the mic waits for a transcription, and cancel drops it`() = runTest {
        val voice = voice()
        val gate = CompletableDeferred<String>()
        api.transcribeGates += gate
        voice.say()
        assertEquals("Transcribing…", voice.state.value.status)
        voice.startListening()
        assertEquals(1, microphone.opens)

        voice.cancel()
        gate.complete("delete the branch")

        assertTrue(sent.isEmpty())
        assertNull(voice.state.value.status)
        assertTrue(voice.state.value.micEnabled)
    }

    @Test
    fun `cancel drops the recording`() = runTest {
        val voice = voice()
        voice.startListening()
        microphone.hear()
        voice.cancel()
        assertEquals(0, microphone.open)
        assertTrue(api.transcribed.isEmpty())
        assertNull(voice.state.value.error)
    }

    @Test
    fun `an empty transcript isn't sent, and a failed one says why`() = runTest {
        val voice = voice()
        api.transcript = "   "
        voice.say()
        assertNull(voice.state.value.error)

        api.transcribeError = IOException("speech provider unavailable")
        voice.say()
        assertEquals("speech provider unavailable", voice.state.value.error)
        assertTrue(sent.isEmpty())
        assertTrue(voice.state.value.micEnabled)
    }

    @Test
    fun `a recording the thread refuses is reported rather than lost quietly`() = runTest {
        val voice = voice()
        accepts = false
        voice.say()
        assertEquals(NOT_SENT, voice.state.value.error)
    }

    @Test
    fun `a recording finished during a reply is held and sent when it ends`() = runTest {
        val voice = voice()
        startTurn()
        voice.say()
        assertEquals(1, voice.state.value.queued)
        assertTrue(sent.isEmpty())
        assertNull(voice.state.value.error)

        endTurn()
        assertEquals(listOf("turn the build green"), sent)
        assertEquals(0, voice.state.value.queued)
    }

    @Test
    fun `a queued message can be taken back with the mic closed`() = runTest {
        val voice = voice()
        startTurn()
        voice.say()
        assertFalse(voice.state.value.recording)
        assertNull(voice.state.value.status)
        assertTrue(voice.state.value.canStop)

        voice.cancel()
        assertEquals(0, voice.state.value.queued)
        assertFalse(voice.state.value.canStop)
        endTurn()
        assertTrue(sent.isEmpty())
    }

    @Test
    fun `a reply that starts during a recording stays silent to its end`() = runTest {
        val voice = voice()
        voice.startListening()
        microphone.hear()
        // A typed message or a Retry, sent while recording.
        startTurn("$GREEN ")
        assertTrue(api.spoken.isEmpty())
        voice.stopListening()
        reply("$GREEN $NEXT ")
        endTurn()
        assertTrue(api.spoken.isEmpty())

        // The recording's own reply is spoken.
        reply("$NEXT ")
        assertEquals(listOf(NEXT), api.spoken)
    }

    @Test
    fun `tapping the mic stops the reply, so it isn't recorded`() = runTest {
        val voice = voice()
        startTurn("$GREEN ")
        assertEquals(GREEN, speaker.playing)

        voice.startListening()
        assertNull(speaker.playing)
        reply("$GREEN $NEXT ")
        assertEquals(listOf(GREEN), api.spoken)
        assertTrue(voice.state.value.recording)
        assertTrue(focus.held)
    }

    @Test
    fun `a microphone that can't open or stops by itself says so`() = runTest {
        val voice = voice()
        microphone.openError = IOException("it couldn't be opened")
        voice.startListening()
        assertEquals("microphone unavailable: it couldn't be opened", voice.state.value.error)
        assertFalse(focus.held)

        microphone.openError = null
        voice.startListening()
        microphone.hear()
        microphone.fail()
        assertEquals(MIC_STOPPED, voice.state.value.error)
        assertFalse(voice.state.value.recording)
        assertTrue(api.transcribed.isEmpty())
    }

    // ---- permission ----

    @Test
    fun `the first tap asks for the microphone, and a yes starts recording`() = runTest {
        granted = false
        val voice = voice()
        assertEquals(PermissionStep.None, voice.state.value.permission)
        voice.startListening()
        assertEquals(PermissionStep.Wanted, voice.state.value.permission)
        assertEquals(0, microphone.opens)
        voice.permissionAsked()
        voice.startListening()
        assertEquals(PermissionStep.Asking, voice.state.value.permission)

        voice.permissionAnswered(granted = true, canAskAgain = false)
        assertTrue(voice.state.value.recording)
    }

    @Test
    fun `a refusal says so, and offers the phone's settings once Android stops asking`() = runTest {
        granted = false
        val voice = voice()
        voice.startListening()
        voice.permissionAsked()
        voice.permissionAnswered(granted = false, canAskAgain = true)
        assertEquals(PERMISSION_DENIED, voice.state.value.error)
        assertFalse(voice.state.value.permissionBlocked)

        voice.startListening()
        assertNull(voice.state.value.error)
        voice.permissionAsked()
        voice.permissionAnswered(granted = false, canAskAgain = false)
        assertTrue(voice.state.value.permissionBlocked)
        assertEquals(0, microphone.opens)

        // Another error replaces the refusal, so the settings button goes too.
        api.saveError = IOException("offline")
        voice.setSpeakReplies(false)
        assertFalse(voice.state.value.permissionBlocked)
    }

    @Test
    fun `leaving the chat while the prompt is up takes back the tap`() = runTest {
        granted = false
        val voice = voice()
        voice.startListening()
        voice.permissionAsked()
        voice.setVisible(false)
        voice.setVisible(true)
        voice.permissionAnswered(granted = true, canAskAgain = false)
        assertEquals(0, microphone.opens)
    }

    // ---- leaving, calls and headsets ----

    @Test
    fun `the microphone never opens off screen, and leaving the chat stops everything`() = runTest {
        val voice = voice(visible = false)
        voice.startListening()
        assertEquals(0, microphone.opens)

        voice.setVisible(true)
        startTurn("$GREEN ")
        voice.setContinuous(true)
        voice.startListening()
        detector.turn()
        assertEquals(1, voice.state.value.queued)

        voice.setVisible(false)
        assertEquals(0, microphone.open)
        assertTrue(detector.closed)
        assertNull(speaker.playing)
        assertFalse(focus.held)
        assertEquals(0, voice.state.value.queued)

        // Back on screen, the rest of that reply stays unspoken and nothing held goes out.
        voice.setVisible(true)
        reply("$GREEN $NEXT ")
        endTurn()
        assertEquals(listOf(GREEN), api.spoken)
        assertTrue(sent.isEmpty())
        assertEquals(1, microphone.opens)
    }

    @Test
    fun `a call that takes the sound closes the mic and says so`() = runTest {
        val voice = voice()
        voice.startListening()
        microphone.hear()
        focus.lose()
        assertEquals(0, microphone.open)
        assertEquals(MIC_STOPPED, voice.state.value.error)
        assertTrue(api.transcribed.isEmpty())
        assertFalse(focus.held)
    }

    @Test
    fun `a call during a reply silences it and drops what was queued`() = runTest {
        val voice = listening()
        startTurn("$GREEN ")
        detector.turn()
        voice.stopListening()
        assertEquals(1, voice.state.value.queued)
        assertEquals(GREEN, speaker.playing)

        focus.lose()
        assertNull(speaker.playing)
        assertEquals(0, voice.state.value.queued)
        assertNull(voice.state.value.error)
        endTurn()
        assertTrue(sent.isEmpty())
    }

    @Test
    fun `during a call the mic doesn't open and a reply stays silent`() = runTest {
        focus.available = false
        val voice = voice()
        voice.startListening()
        assertEquals(0, microphone.opens)
        assertTrue(voice.state.value.error!!.startsWith("microphone unavailable"))

        startTurn("$GREEN ")
        reply("$GREEN $NEXT ")
        assertTrue(api.spoken.isEmpty())
        assertFalse(voice.state.value.speaking)
    }

    @Test
    fun `unplugging a headset silences the reply but keeps listening`() = runTest {
        val voice = listening()
        startTurn("$GREEN ")
        focus.unplug()
        assertNull(speaker.playing)
        assertTrue(voice.state.value.recording)
        reply("$GREEN $NEXT ")
        assertEquals(listOf(GREEN), api.spoken)
    }

    // ---- spoken replies ----

    @Test
    fun `a reply is spoken a sentence at a time, then its last partial sentence`() = runTest {
        val voice = voice()
        startTurn()
        reply("$GREEN ")
        assertEquals(listOf(GREEN), api.spoken)
        assertEquals("Speaking…", voice.state.value.status)
        reply("$GREEN $NEXT And")
        assertEquals(listOf(GREEN, NEXT), api.spoken)
        endTurn()
        assertEquals(listOf(GREEN, NEXT, "And"), api.spoken)

        repeat(3) { speaker.finish() }
        assertEquals(api.spoken, speaker.started)
        assertFalse(voice.state.value.speaking)
        assertFalse(focus.held)
    }

    @Test
    fun `speaking ends with the audio while the reply waits on a tool, then picks up again`() = runTest {
        val voice = voice()
        startTurn("$GREEN ")
        speaker.finish()
        assertFalse(voice.state.value.speaking)
        // More is coming: the screen must not time out, and Stop still silences it.
        assertTrue(voice.state.value.keepsScreenOn(replying = false))
        assertTrue(voice.state.value.canStop)

        reply("$GREEN $NEXT ")
        assertEquals(NEXT, speaker.playing)
        assertTrue(voice.state.value.speaking)
        speaker.finish()
        endTurn()
        assertEquals(listOf(GREEN, NEXT), api.spoken)
        assertFalse(voice.state.value.speaking)
        assertFalse(voice.state.value.keepsScreenOn(replying = false))
        assertFalse(voice.state.value.canStop)
        assertFalse(focus.held)
    }

    @Test
    fun `just after the audio ends its echo is dropped, though the reply still runs`() = runTest {
        val voice = listening()
        startTurn("$GREEN ")
        speaker.finish()
        detector.speechStart()
        api.transcript = "the deploy finished a couple of minutes ago"
        detector.turn()
        assertEquals(0, voice.state.value.queued)
    }

    @Test
    fun `speech that was cut off leaves no echo to look for`() = runTest {
        val voice = listening()
        startTurn("$GREEN ")
        voice.silenceReply()
        detector.speechStart()
        api.transcript = "the deploy finished a couple of minutes ago"
        detector.turn()
        assertEquals(1, voice.state.value.queued)
    }

    @Test
    fun `what the user says long after the audio ended isn't echo, though the reply still runs`() = runTest {
        val voice = listening()
        startTurn("$GREEN ")
        speaker.finish()
        advanceTimeBy(5_000)

        detector.speechStart()
        api.transcript = "green"
        detector.turn()
        assertEquals(1, voice.state.value.queued)
    }

    @Test
    fun `it stays silent with Speak replies off or no text-to-speech`() = runTest {
        voice(CONFIGURED.copy(speakReplies = false))
        voice(CONFIGURED.copy(ttsProvider = ""))
        startTurn("$GREEN ")
        endTurn()
        assertTrue(api.spoken.isEmpty())
    }

    @Test
    fun `a reply already running when the chat opens isn't read from its start`() = runTest {
        startTurn("$GREEN ")
        voice()
        reply("$GREEN $NEXT ")
        endTurn()
        assertTrue(api.spoken.isEmpty())

        startTurn("$NEXT ")
        assertEquals(listOf(NEXT), api.spoken)
    }

    @Test
    fun `a reply that started while the chat was off screen stays silent on return`() = runTest {
        val voice = voice()
        voice.setVisible(false)
        startTurn("$GREEN ")
        voice.setVisible(true)
        reply("$GREEN $NEXT ")
        assertTrue(api.spoken.isEmpty())
    }

    @Test
    fun `stopping speech keeps the rest of that reply silent, and the next one is spoken`() = runTest {
        val voice = voice()
        startTurn("$GREEN ")
        voice.cancel()
        reply("$GREEN $NEXT ")
        endTurn()
        assertEquals(listOf(GREEN), api.spoken)

        startTurn("$NEXT ")
        assertEquals(listOf(GREEN, NEXT), api.spoken)
    }

    @Test
    fun `the next reply replaces the last one's unfinished speech`() = runTest {
        voice()
        startTurn("$GREEN ")
        endTurn()
        assertEquals(GREEN, speaker.playing)
        startTurn("$NEXT ")
        assertEquals(NEXT, speaker.playing)
    }

    // ---- continuous mode ----

    @Test
    fun `continuous mode streams to the detector and sends each finished turn`() = runTest {
        val voice = listening()
        val chunk = sound()
        microphone.hear(chunk)
        assertTrue(detector.sent.last().contentEquals(chunk))

        detector.speechStart()
        assertEquals("Hearing you…", voice.state.value.status)
        detector.turn()
        assertEquals(listOf("turn the build green"), sent)
        assertEquals("Listening…", voice.state.value.status)

        voice.stopListening()
        assertTrue(detector.closed)
        assertEquals(0, microphone.open)
    }

    @Test
    fun `turns finished mid-reply are held and sent together when it ends`() = runTest {
        val voice = listening()
        startTurn()
        api.transcript = "and add a step"
        detector.turn()
        api.transcript = "for two factor auth"
        detector.turn()
        assertEquals(2, voice.state.value.queued)
        assertTrue(sent.isEmpty())

        // Closing the mic keeps what was already said.
        voice.stopListening()
        endTurn()
        assertEquals(listOf("and add a step for two factor auth"), sent)
        assertEquals(0, voice.state.value.queued)
    }

    @Test
    fun `turns are sent in the order spoken, even when the first transcribes slower`() = runTest {
        val voice = listening()
        val first = CompletableDeferred<String>()
        api.transcribeGates += first
        detector.turn()
        api.transcript = "second"
        detector.turn()
        assertEquals(1, api.transcribed.size)

        first.complete("first")
        assertEquals(listOf("first"), sent)
        assertEquals(1, voice.state.value.queued)
        endTurn()
        assertEquals(listOf("first", "second"), sent)
    }

    @Test
    fun `a refused turn is retried once, then said to be dropped`() = runTest {
        val voice = listening()
        accepts = false
        detector.turn()
        assertEquals(2, sent.size)
        assertEquals(NOT_SENT, voice.state.value.error)
        assertEquals(0, voice.state.value.queued)
    }

    @Test
    fun `starting to talk stops the spoken reply and keeps it stopped`() = runTest {
        listening()
        startTurn("$GREEN ")
        detector.speechStart()
        assertNull(speaker.playing)
        reply("$GREEN $NEXT ")
        // The user stops talking, with nothing worth sending.
        api.transcript = ""
        detector.turn()
        endTurn()
        assertEquals(listOf(GREEN), api.spoken)

        startTurn("$NEXT ")
        assertEquals(listOf(GREEN, NEXT), api.spoken)
    }

    @Test
    fun `a reply the user talked over before it began isn't spoken`() = runTest {
        listening()
        startTurn()
        detector.speechStart()
        reply("$GREEN ")
        assertTrue(api.spoken.isEmpty())
        // The user stops talking, with nothing worth sending.
        api.transcript = ""
        detector.turn()
        endTurn()
        startTurn("$NEXT ")
        assertEquals(listOf(NEXT), api.spoken)
    }

    @Test
    fun `the reply to one turn stays silent when it lands during the next`() = runTest {
        listening()
        val first = CompletableDeferred<String>()
        api.transcribeGates += first
        detector.speechStart()
        detector.turn()
        detector.speechStart()
        first.complete("first")
        assertEquals(listOf("first"), sent)
        reply("$GREEN ")
        detector.turn()
        reply("$GREEN $NEXT ")
        assertTrue(api.spoken.isEmpty())
    }

    @Test
    fun `the reply to a held turn sent while the user talks stays silent`() = runTest {
        listening()
        startTurn()
        detector.turn()
        detector.speechStart()
        endTurn()
        assertEquals(1, sent.size)
        reply("$GREEN ")
        detector.turn()
        reply("$GREEN $NEXT ")
        assertTrue(api.spoken.isEmpty())
    }

    @Test
    fun `a turn that only repeats the reply it was heard over is dropped`() = runTest {
        val voice = listening()
        startTurn("$GREEN ")
        detector.speechStart()
        api.transcript = "the deploy finished a couple of minutes ago"
        detector.turn()
        assertEquals(0, voice.state.value.queued)

        // Nothing is playing now, so the reply's own words are the user's.
        detector.speechStart()
        detector.turn()
        assertEquals(1, voice.state.value.queued)
    }

    @Test
    fun `just after the reply only a longer repeat counts as echo`() = runTest {
        listening()
        startTurn("$GREEN ")
        endTurn()
        speaker.finish()

        detector.speechStart()
        api.transcript = "the deploy finished a couple of minutes ago"
        detector.turn()
        assertTrue(sent.isEmpty())

        detector.speechStart()
        api.transcript = "deploy — finished"
        detector.turn()
        assertEquals(listOf("deploy — finished"), sent)
        endTurn()

        advanceTimeBy(5_000)
        detector.speechStart()
        api.transcript = "the deploy finished a couple of minutes ago"
        detector.turn()
        assertEquals(2, sent.size)
    }

    @Test
    fun `it waits for a detector that is still starting, showing its latest output`() = runTest {
        api.detector = TurnDetectorStatus("starting", listOf("Resolved 30 packages", "Downloading onnxruntime"))
        val voice = voice(CONFIGURED.copy(continuous = true))
        voice.startListening()
        voice.startListening()
        assertEquals("Starting turn detection…", voice.state.value.status)
        assertTrue(voice.state.value.canStop)
        advanceTimeBy(1_000)
        runCurrent()
        assertEquals("Downloading onnxruntime", voice.state.value.startingDetail)
        assertEquals(0, microphone.opens)
        assertFalse(focus.held)

        api.detector = TurnDetectorStatus("running")
        advanceTimeBy(1_000)
        runCurrent()
        assertTrue(voice.state.value.recording)
        assertNull(voice.state.value.startingDetail)
        assertEquals(1, microphone.opens)
    }

    @Test
    fun `a stop while the detector starts or connects never opens the mic`() = runTest {
        api.detector = TurnDetectorStatus("starting")
        val voice = voice(CONFIGURED.copy(continuous = true))
        voice.startListening()
        voice.cancel()
        api.detector = TurnDetectorStatus("running")
        advanceTimeBy(5_000)
        runCurrent()
        assertEquals(0, microphone.opens)

        val gate = CompletableDeferred<Unit>()
        api.openGate = gate
        voice.startListening()
        voice.cancel()
        gate.complete(Unit)
        assertEquals(0, microphone.opens)
        assertNull(voice.state.value.status)
        assertNull(voice.state.value.error)
    }

    @Test
    fun `a detector that can't start or be reached says why, and the next tap tries again`() = runTest {
        api.detector = TurnDetectorStatus("failed", error = "uv is not installed")
        val voice = voice(CONFIGURED.copy(continuous = true))
        voice.startListening()
        assertEquals("turn detector didn't start: uv is not installed", voice.state.value.error)
        assertFalse(voice.state.value.starting)

        api.detector = TurnDetectorStatus("running")
        api.openError = IOException("could not reach the turn detector")
        voice.startListening()
        assertEquals("could not reach the turn detector", voice.state.value.error)

        api.openError = null
        voice.startListening()
        assertTrue(voice.state.value.recording)
        assertNull(voice.state.value.error)
    }

    @Test
    fun `a dropped socket closes the mic, keeps held turns, and the next tap reconnects`() = runTest {
        val voice = listening()
        startTurn()
        detector.turn()
        detector.drop()
        assertEquals(DETECTOR_LOST, voice.state.value.error)
        assertFalse(voice.state.value.recording)
        assertEquals(0, microphone.open)
        assertTrue(detector.closed)
        endTurn()
        assertEquals(1, sent.size)

        voice.startListening()
        assertTrue(voice.state.value.recording)
        assertEquals(2, api.sockets.size)
    }

    /** Checks the mic is open until [IDLE_LIMIT] from now, then closed. */
    private fun TestScope.assertClosesAfterLimit(voice: VoiceSession) {
        advanceTimeBy(IDLE_LIMIT - 1.milliseconds)
        runCurrent()
        assertTrue(voice.state.value.recording)
        assertNull(voice.state.value.notice)
        advanceTimeBy(1.milliseconds)
        runCurrent()
        assertFalse(voice.state.value.recording)
        assertEquals(IDLE_NOTICE, voice.state.value.notice)
    }

    @Test
    fun `an idle mic closes with a notice, leaves Continuous on, and the next tap reopens it`() = runTest {
        val voice = listening()
        microphone.hear()
        assertClosesAfterLimit(voice)
        assertEquals(0, microphone.open)
        assertTrue(detector.closed)
        assertFalse(focus.held)
        assertNull(voice.state.value.error)
        assertNull(voice.state.value.status)
        assertTrue(voice.state.value.config.continuous)
        assertTrue(api.patches.isEmpty())

        voice.startListening()
        assertNull(voice.state.value.notice)
        assertClosesAfterLimit(voice)
    }

    @Test
    fun `turning Continuous off clears the idle notice`() = runTest {
        val voice = listening()
        assertClosesAfterLimit(voice)
        voice.setContinuous(false)
        assertNull(voice.state.value.notice)
    }

    @Test
    fun `leaving the chat clears the idle notice, and a rotation keeps it`() = runTest {
        val voice = listening()
        assertClosesAfterLimit(voice)
        voice.screenStopped(rotating = true)
        voice.setVisible(true)
        assertEquals(IDLE_NOTICE, voice.state.value.notice)

        voice.screenStopped(rotating = false)
        voice.setVisible(true)
        assertNull(voice.state.value.notice)
    }

    @Test
    fun `speech restarts the idle clock, even when nothing is sent`() = runTest {
        val voice = listening()
        advanceTimeBy(4.minutes)
        detector.speechStart()
        advanceTimeBy(IDLE_LIMIT * 2)
        assertTrue(voice.state.value.recording)

        api.transcript = ""
        detector.turn()
        assertTrue(sent.isEmpty())
        assertClosesAfterLimit(voice)
    }

    @Test
    fun `the idle clock waits for a reply to end and finish being spoken`() = runTest {
        val voice = listening()
        advanceTimeBy(4.minutes)
        startTurn("$GREEN ")
        advanceTimeBy(IDLE_LIMIT * 2)
        endTurn()
        advanceTimeBy(IDLE_LIMIT * 2)
        assertEquals(GREEN, speaker.playing)
        assertTrue(voice.state.value.recording)

        speaker.finish()
        assertClosesAfterLimit(voice)
    }

    @Test
    fun `a queued message and the reply to it restart the idle clock`() = runTest {
        val voice = listening()
        startTurn()
        detector.speechStart()
        detector.turn()
        assertEquals(1, voice.state.value.queued)
        advanceTimeBy(IDLE_LIMIT * 2)
        endTurn()
        assertEquals(1, sent.size)
        advanceTimeBy(IDLE_LIMIT * 2)
        assertTrue(voice.state.value.recording)

        endTurn()
        assertClosesAfterLimit(voice)
    }

    @Test
    fun `push to talk has no idle clock`() = runTest {
        val voice = voice()
        voice.startListening()
        advanceTimeBy(IDLE_LIMIT * 2)
        runCurrent()
        assertTrue(voice.state.value.recording)
    }

    @Test
    fun `turning Continuous off closes the mic`() = runTest {
        val voice = listening()
        voice.setContinuous(false)
        assertEquals(0, microphone.open)
        assertTrue(detector.closed)
    }

    @Test
    fun `a failed transcription keeps listening`() = runTest {
        val voice = listening()
        api.transcribeError = IOException("speech provider unavailable")
        detector.turn()
        assertEquals("speech provider unavailable", voice.state.value.error)
        assertTrue(voice.state.value.recording)

        api.transcribeError = null
        detector.turn()
        assertEquals(1, sent.size)
    }

    // ---- auto-stop ----

    /** A session with auto-stop on and its microphone open. */
    private fun TestScope.autoStopping(): VoiceSession = voice(CONFIGURED.copy(autoStop = true)).also {
        it.startListening()
        assertTrue(it.state.value.recording)
    }

    @Test
    fun `auto-stop sends the turn when the detector ends it, and closes the mic`() = runTest {
        val voice = autoStopping()
        val chunk = sound()
        microphone.hear(chunk)
        assertTrue(detector.sent.last().contentEquals(chunk))
        detector.speechStart()
        assertEquals("Hearing you…", voice.state.value.status)

        detector.turn()
        assertEquals(listOf("turn the build green"), sent)
        assertEquals(0, microphone.open)
        assertTrue(detector.closed)
        assertFalse(voice.state.value.recording)
        assertFalse(voice.state.value.hearing)
    }

    @Test
    fun `a second tap sends an auto-stop recording early, once`() = runTest {
        val voice = autoStopping()
        microphone.hear()
        voice.stopListening()
        detector.turn()
        assertEquals(1, api.transcribed.size)
        assertEquals(1, sent.size)
        assertEquals(0, microphone.open)
    }

    @Test
    fun `auto-stop keeps push to talk's length cap`() = runTest {
        val voice = autoStopping()
        microphone.hear(sound(amplitude = 0.01f, samples = MAX_UTTERANCE_SECONDS * SPEECH_SAMPLE_RATE))
        assertEquals(NO_SPEECH, voice.state.value.error)
        assertEquals(0, microphone.open)
        assertTrue(detector.closed)
        assertTrue(sent.isEmpty())
    }

    @Test
    fun `auto-stop sends a recording with speech in it at the cap`() = runTest {
        autoStopping()
        detector.speechStart()
        microphone.hear(sound(samples = MAX_UTTERANCE_SECONDS * SPEECH_SAMPLE_RATE))
        assertEquals(1, sent.size)
        assertEquals(0, microphone.open)
    }

    @Test
    fun `auto-stop drops a loud recording at the cap when the detector heard no speech`() = runTest {
        val voice = autoStopping()
        microphone.hear(sound(samples = MAX_UTTERANCE_SECONDS * SPEECH_SAMPLE_RATE))
        assertEquals(NO_SPEECH, voice.state.value.error)
        assertTrue(api.transcribed.isEmpty())
        assertEquals(0, microphone.open)
    }

    @Test
    fun `auto-stop silences the reply when the mic opens`() = runTest {
        val voice = voice(CONFIGURED.copy(autoStop = true))
        startTurn("$GREEN ")
        assertEquals(GREEN, speaker.playing)
        voice.startListening()
        assertNull(speaker.playing)
        reply("$GREEN $NEXT ")
        assertEquals(listOf(GREEN), api.spoken)
    }

    @Test
    fun `auto-stop says why when the detector can't start or goes away`() = runTest {
        val voice = voice(CONFIGURED.copy(autoStop = true))
        api.detector = TurnDetectorStatus("failed", error = "uv is not installed")
        voice.startListening()
        assertEquals("turn detector didn't start: uv is not installed", voice.state.value.error)
        assertEquals(0, microphone.opens)

        api.detector = TurnDetectorStatus("running")
        voice.startListening()
        assertTrue(voice.state.value.recording)
        detector.drop()
        assertEquals(DETECTOR_LOST, voice.state.value.error)
        assertEquals(0, microphone.open)
    }

    @Test
    fun `Continuous wins over auto-stop`() = runTest {
        val voice = voice(CONFIGURED.copy(autoStop = true, continuous = true))
        voice.startListening()
        detector.turn()
        assertEquals(1, sent.size)
        assertTrue(voice.state.value.recording)
    }

    @Test
    fun `the auto-stop toggle is saved for every client`() = runTest {
        voice().setAutoStop(true)
        assertEquals(listOf(VoiceConfigPatch(autoStop = true)), api.patches)
    }

    @Test
    fun `an older server that ignores auto-stop is named as the reason it stays off`() = runTest {
        api.knowsAutoStop = false
        val voice = voice()
        voice.setAutoStop(true)
        assertFalse(voice.state.value.config.autoStop)
        assertEquals(AUTO_STOP_UNSUPPORTED, voice.state.value.error)
    }

    // ---- hands-free ----

    @Test
    fun `hands-free speaks replies without changing the shared setting`() = runTest {
        val voice = voice(CONFIGURED.copy(speakReplies = false))
        voice.setHandsFree(true)
        startTurn("$GREEN ")
        assertEquals(listOf(GREEN), api.spoken)
        assertTrue(api.patches.isEmpty())

        voice.setHandsFree(false)
        assertNull(speaker.playing)
        reply("$GREEN $NEXT ")
        assertEquals(listOf(GREEN), api.spoken)
    }

    @Test
    fun `leaving hands-free lets a reply carry on when Speak replies is on`() = runTest {
        val voice = voice()
        voice.setHandsFree(true)
        startTurn("$GREEN ")
        voice.setHandsFree(false)
        assertEquals(GREEN, speaker.playing)
    }

    @Test
    fun `hands-free says when a call keeps it from reading the reply aloud`() = runTest {
        focus.available = false
        val voice = voice()
        voice.setHandsFree(true)
        startTurn("$GREEN ")
        assertTrue(api.spoken.isEmpty())
        assertEquals(REPLY_NOT_SPOKEN, voice.state.value.error)
    }

    @Test
    fun `hands-free says when a call or an unplugged headset cuts a reply off`() = runTest {
        for (interrupt in listOf(focus::lose, focus::unplug)) {
            val voice = voice()
            voice.setHandsFree(true)
            startTurn("$GREEN ")
            assertEquals(GREEN, speaker.playing)
            interrupt()
            assertNull(speaker.playing)
            assertEquals(REPLY_NOT_SPOKEN, voice.state.value.error)
            // Off screen, or it would take the sound for the next session's reply too.
            voice.setVisible(false)
            endTurn()
        }
    }

    @Test
    fun `hands-free says both when a call stops the mic and a reply`() = runTest {
        val voice = listening()
        voice.setHandsFree(true)
        startTurn("$GREEN ")
        focus.lose()
        assertEquals(0, microphone.open)
        assertEquals(MIC_AND_REPLY_STOPPED, voice.state.value.error)

        voice.setHandsFree(false)
        assertNull(voice.state.value.error)
    }

    @Test
    fun `a call blames only the mic when the user had already silenced the reply`() = runTest {
        val voice = voice()
        voice.setHandsFree(true)
        startTurn("$GREEN ")
        voice.startListening()
        focus.lose()
        assertEquals(MIC_STOPPED, voice.state.value.error)
    }

    @Test
    fun `hands-free says when a call cuts off a finished reply still playing`() = runTest {
        val voice = voice()
        voice.setHandsFree(true)
        startTurn("$GREEN ")
        endTurn()
        assertEquals(GREEN, speaker.playing)
        focus.lose()
        assertEquals(REPLY_NOT_SPOKEN, voice.state.value.error)
    }

    @Test
    fun `hands-free stays on when the chat leaves the screen, and says the reply was cut off`() = runTest {
        val voice = voice()
        voice.setHandsFree(true)
        startTurn("$GREEN ")
        voice.setVisible(false)
        assertNull(speaker.playing)
        voice.setVisible(true)
        assertTrue(voice.state.value.handsFree)
        assertEquals(REPLY_NOT_SPOKEN, voice.state.value.error)
    }

    @Test
    fun `stopping everything doesn't send what was queued behind the reply`() = runTest {
        val voice = voice()
        startTurn()
        voice.say()
        assertEquals(1, voice.state.value.queued)
        voice.stopAll { endTurn() }
        assertNull(thread.value.turn)
        assertTrue(sent.isEmpty())
    }

    @Test
    fun `hands-free ends, and says why, when speech is no longer set up`() = runTest {
        val voice = voice()
        voice.setHandsFree(true)
        api.stored = CONFIGURED.copy(ttsProvider = "")
        voice.loadConfig()
        assertFalse(voice.state.value.handsFree)
        assertEquals(HANDS_FREE_ENDED, voice.state.value.error)
    }

    @Test
    fun `hands-free keeps the screen on until the answer has been spoken`() {
        val waiting = VoiceState(config = CONFIGURED)
        assertFalse(waiting.keepsScreenOn(replying = true))
        assertTrue(waiting.copy(handsFree = true).keepsScreenOn(replying = true))
        assertTrue(waiting.copy(handsFree = true, transcribing = true).keepsScreenOn(replying = false))
        assertFalse(waiting.copy(handsFree = true).keepsScreenOn(replying = false))
    }

    @Test
    fun `hands-free needs both halves of speech`() {
        assertTrue(VoiceState(config = CONFIGURED).canGoHandsFree)
        assertFalse(VoiceState(config = CONFIGURED.copy(ttsProvider = "")).canGoHandsFree)
        assertFalse(VoiceState(config = CONFIGURED.copy(sttProvider = "")).canGoHandsFree)
    }

    @Test
    fun `hands-free says what is going on, the microphone first`() {
        val idle = VoiceState(config = CONFIGURED, handsFree = true)
        assertEquals("Tap the microphone to talk", handsFreeLabel(idle, replying = false, approvalWaiting = false))
        assertEquals("Thinking…", handsFreeLabel(idle, replying = true, approvalWaiting = false))
        assertEquals("Speaking…", handsFreeLabel(idle.copy(speaking = true), replying = true, approvalWaiting = false))
        assertEquals("Waiting for your approval", handsFreeLabel(idle, replying = true, approvalWaiting = true))
        assertEquals("Listening…", handsFreeLabel(idle.copy(recording = true), replying = true, approvalWaiting = true))
    }
}
