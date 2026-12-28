package dev.yarvis.android.ui.headsdown

import dev.yarvis.android.FakeAttentionApi
import dev.yarvis.android.MainDispatcherRule
import dev.yarvis.android.api.ChatEvent
import dev.yarvis.android.api.HeadsDownAnswer
import dev.yarvis.android.api.HeadsDownControl
import dev.yarvis.android.api.HeadsDownMessage
import dev.yarvis.android.api.HeadsDownRoutines
import dev.yarvis.android.api.HeadsDownStatus
import dev.yarvis.android.api.HeadsDownStreamEvent
import dev.yarvis.android.api.PassMessage
import dev.yarvis.android.api.RatedTool
import dev.yarvis.android.api.ReauthCancelledException
import dev.yarvis.android.api.Scorecard
import dev.yarvis.android.api.SeenTool
import dev.yarvis.android.api.UnauthorizedException
import dev.yarvis.android.api.WeekScore
import dev.yarvis.android.api.WorkspaceSummary
import dev.yarvis.android.data.AttentionRepository
import dev.yarvis.android.item
import dev.yarvis.android.ui.tools.ToolRisk
import dev.yarvis.android.ui.workspaces.summary
import java.io.IOException
import java.time.Instant
import java.time.LocalTime
import java.time.ZoneId
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.emptyFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class HeadsDownViewModelTest {
    @get:Rule
    val main = MainDispatcherRule()

    private val api = FakeHeadsDownApi()
    private val attentionApi = FakeAttentionApi()
    private val signingOut = MutableStateFlow(false)

    private fun TestScope.viewModel(workspaces: suspend () -> List<WorkspaceSummary> = { emptyList() }): HeadsDownViewModel {
        val repository = AttentionRepository(attentionApi, { emptyFlow() }, backgroundScope, onSignedOut = {})
        return HeadsDownViewModel(api, api, repository, signingOut, workspaces)
    }

    private suspend fun TestScope.loaded(vm: HeadsDownViewModel = viewModel()): HeadsDownViewModel {
        vm.refresh()
        advanceUntilIdle()
        return vm
    }

    private val review = MergeReview("q1", listOf(PrFeedback("acme/api", 7, threads = emptyList(), changesRequestedBy = emptyList())))

    @Test
    fun `a list that fails to reload stays up beside the error, which clears on the next load`() = runTest {
        api.streams = listOf(stream("s1"))
        val vm = loaded()
        api.readError = IOException("timeout")
        loaded(vm)

        assertEquals("Couldn't load heads-down mode: timeout", vm.state.value.loadError)
        assertEquals(listOf("s1"), vm.state.value.streams!!.map { it.id })
        assertNotNull(vm.state.value.status)

        api.readError = null
        loaded(vm)
        assertNull(vm.state.value.loadError)
    }

    @Test
    fun `workspaces are named by lowercase id, and keep their names when a read fails`() = runTest {
        val listed = summary("W1", name = "api")
        var error: Exception? = null
        val vm = loaded(viewModel { error?.let { throw it } ?: listOf(listed) })
        assertEquals(mapOf("w1" to "api"), vm.state.value.workspaceNames)

        error = IOException("timeout")
        loaded(vm)
        assertEquals(mapOf("w1" to "api"), vm.state.value.workspaceNames)
    }

    @Test
    fun `calls it approved on its own reach the page`() = runTest {
        api.autoApprovals = listOf(question("q9", kind = "approval", status = "answered"))
        assertEquals(listOf("q9"), loaded().state.value.autoApprovals.map { it.id })
    }

    @Test
    fun `routines that fail to load say so in their own tab, not over the page`() = runTest {
        api.sideError = IOException("timeout")
        val vm = loaded()

        assertEquals("timeout", vm.state.value.routinesError)
        assertNull(vm.state.value.loadError)
    }

    @Test
    fun `a refresh during a load runs after it, so the newest answer wins`() = runTest {
        api.statusGate = CompletableDeferred()
        val vm = viewModel()
        vm.refresh()
        api.status = HeadsDownStatus(run = null)
        vm.refresh()
        vm.refresh()
        assertEquals(1, api.statusLoads)

        api.statusGate!!.complete(Unit)
        advanceUntilIdle()

        assertEquals(2, api.statusLoads)
        assertNull(vm.state.value.status!!.run)
    }

    @Test
    fun `a slow tool rating doesn't hold up the page`() = runTest {
        api.ratingGate = CompletableDeferred()
        api.questions = listOf(toolApproval("q1"))
        val vm = viewModel()
        vm.refresh()
        advanceUntilIdle()

        assertFalse(vm.state.value.refreshing)
        assertEquals(1, vm.state.value.questions!!.size)
        api.ratingGate!!.complete(Unit)
    }

    @Test
    fun `nothing acts once the user signs out`() = runTest {
        api.questions = listOf(toolApproval("q1"))
        val vm = loaded()
        signingOut.value = true
        vm.allowTool(toolApproval("q1"))
        vm.answer(toolApproval("q1"), HeadsDownAnswer(choice = "approve"))
        advanceUntilIdle()

        assertTrue(api.calls.isEmpty())
    }

    @Test
    fun `signing out while an approval is sent allows no tool`() = runTest {
        api.questions = listOf(toolApproval("q1"))
        val vm = loaded()
        api.actionGate = CompletableDeferred()
        vm.allowTool(toolApproval("q1"))
        signingOut.value = true
        api.actionGate!!.complete(Unit)
        advanceUntilIdle()

        assertTrue(api.calls.none { it.startsWith("allow:") })
        assertEquals(1, api.calls.size)
    }

    @Test
    fun `starting sends the focus and stop time and clears them`() = runTest {
        val vm = loaded()
        vm.setDraft(ActionKey.RUN, " Ship the billing PR ")
        vm.setStartStopTime(LocalTime.of(17, 0))

        vm.start()
        advanceUntilIdle()

        val (focus, stopAt) = api.calls.single().removePrefix("start:").split(":", limit = 2)
        assertEquals("Ship the billing PR", focus)
        assertEquals(LocalTime.of(17, 0), localTime(stopAt))
        assertNull(vm.state.value.drafts[ActionKey.RUN])
        assertNull(vm.state.value.startStopTime)
    }

    @Test
    fun `a running run's stop time is the time picked`() = runTest {
        val vm = loaded()
        vm.setStopTime(LocalTime.of(17, 0))
        advanceUntilIdle()

        assertEquals(LocalTime.of(17, 0), localTime(api.calls.single().removePrefix("stop-at:")))
    }

    private fun localTime(iso: String): LocalTime = Instant.parse(iso).atZone(ZoneId.systemDefault()).toLocalTime()

    @Test
    fun `a failed start keeps what was typed and says why`() = runTest {
        val vm = loaded()
        vm.setDraft(ActionKey.RUN, "Ship it")
        api.actionError = IOException("already running")

        vm.start()
        advanceUntilIdle()

        assertEquals("already running", vm.state.value.actionErrors[ActionKey.RUN])
        assertEquals("Ship it", vm.state.value.drafts[ActionKey.RUN])
        assertNull(vm.state.value.loadError)
    }

    @Test
    fun `each control is sent once while its request runs`() = runTest {
        val vm = loaded()
        api.actionGate = CompletableDeferred()
        vm.control(HeadsDownControl.Pause)
        vm.control(HeadsDownControl.Pause)
        assertTrue(ActionKey.RUN in vm.state.value.busy)

        api.actionGate!!.complete(Unit)
        advanceUntilIdle()
        vm.setStopTime(null)
        vm.control(HeadsDownControl.Stop)
        advanceUntilIdle()

        assertEquals(listOf("pause", "stop-at:null", "stop"), api.calls)
        assertTrue(vm.state.value.busy.isEmpty())
    }

    @Test
    fun `an answer goes to the question it was given for and clears its attention item`() = runTest {
        api.questions = listOf(question("q1"), question("q2"))
        attentionApi.pending += item("a1", 1, sessionKey = "heads-down:q1")
        attentionApi.pending += item("a2", 2, sessionKey = "heads-down:q2")
        val repository = AttentionRepository(attentionApi, { emptyFlow() }, backgroundScope, onSignedOut = {})
        repository.reloadAttention()
        val vm = loaded(HeadsDownViewModel(api, api, repository, signingOut) { emptyList() })

        vm.answer(question("q2"), HeadsDownAnswer(answer = "Yes"))
        advanceUntilIdle()

        assertEquals(listOf("answer:q2:null:Yes"), api.calls)
        assertEquals(listOf("q1"), vm.state.value.questions.map { it.id })
        assertEquals(listOf("a1"), repository.state.value.items.map { it.id })
    }

    @Test
    fun `an answered question a stale list still holds isn't offered again`() = runTest {
        api.questions = listOf(question("q1"))
        val vm = loaded()

        vm.dismiss(question("q1"))
        advanceUntilIdle()

        assertEquals(listOf("dismiss:q1"), api.calls)
        assertTrue(vm.state.value.questions.isEmpty())
    }

    @Test
    fun `an answer that failed leaves the question and the draft`() = runTest {
        api.questions = listOf(question("q1"))
        val vm = loaded()
        vm.setDraft(ActionKey.question("q1"), "Yes")
        api.actionError = IOException("already answered")

        vm.answer(question("q1"), HeadsDownAnswer(answer = "Yes"))
        advanceUntilIdle()

        assertEquals("already answered", vm.state.value.actionErrors[ActionKey.question("q1")])
        assertEquals(listOf("q1"), vm.state.value.questions.map { it.id })
        assertEquals("Yes", vm.state.value.drafts[ActionKey.question("q1")])
    }

    @Test
    fun `closing the code prompt leaves the question with no error`() = runTest {
        api.questions = listOf(question("q1"))
        val vm = loaded()
        api.actionError = ReauthCancelledException()

        vm.answer(question("q1"), HeadsDownAnswer(choice = "approve"))
        advanceUntilIdle()

        assertTrue(vm.state.value.actionErrors.isEmpty())
        assertEquals(listOf("q1"), vm.state.value.questions.map { it.id })
    }

    @Test
    fun `always allow approves the call, then allows the tool the user was asked about`() = runTest {
        val vm = loaded()
        vm.allowTool(toolApproval("q1"))
        vm.allowTool(question("q2", kind = "approval", action = "merge_pr"))
        advanceUntilIdle()

        assertEquals(listOf("answer:q1:approve:null", "allow:mcp:slack:send@h1:heads-down"), api.calls)
        assertTrue(vm.state.value.actionErrors.isEmpty())
    }

    @Test
    fun `always allow in chat too covers both places`() = runTest {
        val vm = loaded()
        vm.allowTool(toolApproval("q1"), inChatToo = true)
        advanceUntilIdle()

        assertEquals(listOf("answer:q1:approve:null", "allow:mcp:slack:send@h1:chat+heads-down"), api.calls)
    }

    @Test
    fun `setting a tool's risk from its card leaves the approval waiting`() = runTest {
        api.questions = listOf(toolApproval("q1"))
        val vm = loaded()

        vm.setToolRisk(toolApproval("q1"), ToolRisk.High)
        advanceUntilIdle()

        assertEquals(listOf("rate:mcp:slack:send@h1:write->high"), api.calls)
        assertEquals(listOf("q1"), vm.state.value.questions.map { it.id })
        assertEquals("high", vm.state.value.promptTools.values.single().tool!!.risk)
        assertEquals(setOf(SeenTool("mcp:slack:send", "h1")), vm.state.value.alwaysAsking)
    }

    @Test
    fun `a high-risk tool is known to always ask until a later read says otherwise`() = runTest {
        api.questions = listOf(toolApproval("q1"))
        val vm = loaded()
        assertTrue(vm.state.value.alwaysAsking.isEmpty())

        api.ratedTools = mapOf("mcp:slack:send" to RatedTool("h1", suggestedRisk = "high"))
        loaded(vm)
        assertEquals(setOf(SeenTool("mcp:slack:send", "h1")), vm.state.value.alwaysAsking)

        api.sideError = IOException("timeout")
        loaded(vm)
        assertEquals(setOf(SeenTool("mcp:slack:send", "h1")), vm.state.value.alwaysAsking)

        api.sideError = null
        api.ratedTools = mapOf("mcp:slack:send" to RatedTool("h1", suggestedRisk = "high", confirmedRisk = "write"))
        loaded(vm)
        assertTrue(vm.state.value.alwaysAsking.isEmpty())
    }

    @Test
    fun `always allow whose answer is refused allows nothing`() = runTest {
        api.questions = listOf(toolApproval("q1"))
        val vm = loaded()
        for (refusal in listOf(IOException("already answered"), ReauthCancelledException())) {
            api.answerError = refusal
            vm.allowTool(api.questions.single())
            advanceUntilIdle()
        }

        assertTrue(api.calls.isEmpty())
        assertEquals(listOf("q1"), vm.state.value.questions.map { it.id })
        assertNull(vm.state.value.actionErrors[ActionKey.ALLOW_TOOL])
    }

    @Test
    fun `a tool that changed since the user was asked still asks, and the page says so`() = runTest {
        api.questions = listOf(toolApproval("q1"))
        val vm = loaded()
        api.toolChanged = true

        vm.allowTool(api.questions.single())
        advanceUntilIdle()

        assertEquals(
            "The call was approved, but mcp:slack:send still asks each time: " +
                "it or its suggested risk changed after this prompt was shown, or the server removed it.",
            vm.state.value.actionErrors[ActionKey.ALLOW_TOOL],
        )
    }

    @Test
    fun `a tool that couldn't be allowed says so after its card is gone`() = runTest {
        api.questions = listOf(toolApproval("q1"))
        val vm = loaded()
        api.allowToolError = IOException("timeout")

        vm.allowTool(api.questions.single())
        advanceUntilIdle()

        assertEquals(listOf("answer:q1:approve:null"), api.calls)
        assertTrue(vm.state.value.questions.isEmpty())
        assertEquals(
            mapOf(ActionKey.ALLOW_TOOL to "The call was approved, but mcp:slack:send still asks each time: timeout"),
            vm.state.value.actionErrors,
        )
        vm.clearError(ActionKey.ALLOW_TOOL)
        assertTrue(vm.state.value.actionErrors.isEmpty())
    }

    private fun TestScope.openedBy(vm: HeadsDownViewModel): List<String> {
        val opened = mutableListOf<String>()
        backgroundScope.launch(main.dispatcher) { vm.openUrls.collect { opened += it } }
        return opened
    }

    @Test
    fun `denying a merge opens its PR once the denial is delivered`() = runTest {
        val vm = loaded()
        val opened = openedBy(vm)
        api.actionGate = CompletableDeferred()
        vm.denyMerge(question("q1", kind = "approval"), review, " Fix the tests ")
        assertTrue(opened.isEmpty())

        api.actionGate!!.complete(Unit)
        advanceUntilIdle()

        assertEquals(listOf("answer:q1:deny:Fix the tests"), api.calls)
        assertEquals(listOf("https://github.com/acme/api/pull/7"), opened)
    }

    @Test
    fun `a denied merge's PR doesn't open later when the page was off screen`() = runTest {
        val vm = loaded()
        vm.denyMerge(question("q1", kind = "approval"), review, "")
        advanceUntilIdle()
        assertEquals(listOf("answer:q1:deny:null"), api.calls)

        assertTrue(openedBy(vm).isEmpty())
    }

    @Test
    fun `a merge denial that failed opens nothing, and one for another question isn't sent`() = runTest {
        val vm = loaded()
        val opened = openedBy(vm)
        api.actionError = IOException("timeout")
        vm.denyMerge(question("q1", kind = "approval"), review, "")
        advanceUntilIdle()

        api.actionError = null
        vm.denyMerge(question("q2", kind = "approval"), review, "")
        advanceUntilIdle()

        assertTrue(opened.isEmpty())
        assertTrue(api.calls.isEmpty())
    }

    @Test
    fun `got it dismisses the merge alert`() = runTest {
        val vm = loaded()
        vm.acknowledgeMerge(item("a1", 1))
        advanceUntilIdle()

        assertEquals(listOf("status:a1:dismissed"), attentionApi.calls)
    }

    @Test
    fun `stream controls and comments name their stream`() = runTest {
        val vm = loaded()
        val s1 = stream("s1")
        vm.setStreamPaused(s1, true)
        vm.setStreamStatus(s1, "done")
        vm.unmarkSafe(s1)
        vm.setDraft(ActionKey.comment("s1"), " Ask Sam ")
        vm.send(ActionKey.comment("s1"), s1)
        vm.send(ActionKey.MESSAGE)
        advanceUntilIdle()
        vm.deleteComment(s1, HeadsDownMessage("c1", "Ask Sam", createdAt = ""))
        advanceUntilIdle()

        assertEquals(
            listOf("stream:s1:paused=true", "stream:s1:done", "stream:s1:unmark", "send:Ask Sam:s1", "delete-message:c1"),
            api.calls,
        )
        assertFalse(ActionKey.comment("s1") in vm.state.value.drafts)
    }

    @Test
    fun `marking safe to ship asks about the head commit first, then marks exactly that one`() = runTest {
        val vm = loaded()
        vm.askToMarkSafe(stream("s1").copy(ship = shipOf("acme/api", 12)))
        advanceUntilIdle()

        val asked = vm.state.value.headToMark!!
        assertEquals("abc1234def", asked.sha)
        assertEquals(listOf("stream:s1:head"), api.calls)

        api.head = "def5678abc"
        vm.markSafe(asked)
        advanceUntilIdle()

        assertNull(vm.state.value.headToMark)
        assertEquals(listOf("stream:s1:head", "stream:s1:safe=abc1234def"), api.calls)
    }

    @Test
    fun `a refused mark closes the question and says why, and the next press reads the head again`() = runTest {
        val vm = loaded()
        val s1 = stream("s1").copy(ship = shipOf("acme/api", 12))
        vm.askToMarkSafe(s1)
        advanceUntilIdle()
        api.head = "def5678abc"
        api.actionError = IOException("The PR has a newer commit")
        vm.markSafe(vm.state.value.headToMark!!)
        advanceUntilIdle()

        assertNull(vm.state.value.headToMark)
        assertEquals("The PR has a newer commit", vm.state.value.actionErrors[ActionKey.stream("s1")])

        api.actionError = null
        vm.askToMarkSafe(s1)
        advanceUntilIdle()
        assertEquals("def5678abc", vm.state.value.headToMark!!.sha)
        assertEquals(listOf("stream:s1:head", "stream:s1:head"), api.calls)
    }

    @Test
    fun `a head commit that can't be read asks nothing`() = runTest {
        val vm = loaded()
        api.actionError = IOException("timeout")
        vm.askToMarkSafe(stream("s1").copy(ship = shipOf("acme/api", 12)))
        advanceUntilIdle()

        assertNull(vm.state.value.headToMark)
        assertEquals("timeout", vm.state.value.actionErrors[ActionKey.stream("s1")])
    }

    @Test
    fun `text typed while a message is sent stays`() = runTest {
        val vm = loaded()
        api.actionGate = CompletableDeferred()
        vm.setDraft(ActionKey.MESSAGE, "First")
        vm.send(ActionKey.MESSAGE)
        vm.setDraft(ActionKey.MESSAGE, "First and more")
        api.actionGate!!.complete(Unit)
        advanceUntilIdle()

        assertEquals(listOf("send:First:null"), api.calls)
        assertEquals("First and more", vm.state.value.drafts[ActionKey.MESSAGE])
    }

    @Test
    fun `a routine list read before a toggle doesn't undo it`() = runTest {
        api.routines = HeadsDownRoutines(listOf(routine("triage")), maxRoutinesPerPass = 2)
        val vm = loaded()
        api.routinesGate = CompletableDeferred()
        vm.refresh()

        vm.toggleRoutine(vm.state.value.routines!!.routines.single())
        assertFalse(vm.state.value.routines!!.routines.single().enabled)
        api.routinesGate!!.complete(Unit)
        advanceUntilIdle()

        assertEquals(listOf("routine:triage:false"), api.calls)
        assertFalse(vm.state.value.routines!!.routines.single().enabled)
    }

    @Test
    fun `the routine form closes once saved and stays with its error when refused`() = runTest {
        val vm = loaded()
        vm.setRoutineForm(RoutineForm(name = "check-release"))
        vm.saveRoutine()
        assertTrue(api.calls.isEmpty())

        val form = RoutineForm("check-release", "Checks it", body = "Look")
        vm.setRoutineForm(form)
        api.actionError = IOException("already exists")
        vm.saveRoutine()
        advanceUntilIdle()
        assertEquals(form, vm.state.value.routineForm)
        assertEquals("already exists", vm.state.value.actionErrors[ActionKey.ROUTINE_FORM])

        api.actionError = null
        vm.saveRoutine()
        advanceUntilIdle()
        assertNull(vm.state.value.routineForm)
        assertEquals(listOf("check-release"), vm.state.value.routines!!.routines.map { it.name })
    }

    @Test
    fun `the conversation loads only while its tab is open`() = runTest {
        val vm = loaded()
        assertEquals(0, api.conversationLoads)

        vm.selectTab(HeadsDownTab.Conversation)
        advanceUntilIdle()
        assertNotNull(vm.state.value.conversation)

        vm.selectTab(HeadsDownTab.Overview)
        assertNull(vm.state.value.conversation)
        loaded(vm)
        assertEquals(1, api.conversationLoads)
    }

    @Test
    fun `a transcript that failed loads when opened again, and one on screen survives a failed reload`() = runTest {
        val vm = loaded()
        api.transcriptError = IOException("timeout")
        vm.loadTranscript("p1")
        advanceUntilIdle()
        assertEquals(PassTranscript.Failed("timeout"), vm.state.value.transcripts["p1"])

        api.transcriptError = null
        api.transcript = listOf(PassMessage("m1", "assistant", "Done"))
        vm.loadTranscript("p1")
        advanceUntilIdle()
        val loaded = PassTranscript.Loaded(api.transcript)
        assertEquals(loaded, vm.state.value.transcripts["p1"])

        api.transcriptError = IOException("timeout")
        vm.loadTranscript("p1")
        advanceUntilIdle()
        assertEquals(loaded, vm.state.value.transcripts["p1"])
    }

    @Test
    fun `the stream shows the pass in flight and reloads the lists when it ends`() = runTest {
        val vm = viewModel()
        backgroundScope.launch(main.dispatcher) { vm.follow() }
        runCurrent()
        val stream = api.connections.single()
        val loads = api.statusLoads

        stream.send(HeadsDownStreamEvent("pass-started", "p1"))
        stream.send(HeadsDownStreamEvent("pass-event", "p1", ChatEvent("delta", text = "Looking")))
        runCurrent()
        assertEquals("Looking", vm.live.value!!.text)
        assertEquals(loads, api.statusLoads)

        stream.send(HeadsDownStreamEvent("pass-finished", "p1"))
        runCurrent()
        assertNull(vm.live.value)
        assertEquals(loads + 1, api.statusLoads)
    }

    @Test
    fun `a dropped stream reconnects, reloads, and clears a pass that ended meanwhile`() = runTest {
        val vm = viewModel()
        backgroundScope.launch(main.dispatcher) { vm.follow() }
        runCurrent()
        api.connections.single().send(HeadsDownStreamEvent("pass-started", "p1"))
        runCurrent()
        assertNotNull(vm.live.value)

        api.passes = listOf(pass("p1"))
        api.connections.single().close(IOException("dropped"))
        advanceTimeBy(1_100)
        runCurrent()

        assertEquals(2, api.connections.size)
        assertNull(vm.live.value)
    }

    @Test
    fun `a reconnect drops the live pass's text, which may have a gap`() = runTest {
        val vm = viewModel()
        backgroundScope.launch(main.dispatcher) { vm.follow() }
        runCurrent()
        api.connections.single().send(HeadsDownStreamEvent("pass-started", "p1"))
        api.connections.single().send(HeadsDownStreamEvent("pass-event", "p1", ChatEvent("delta", text = "Look")))
        api.connections.single().close(IOException("dropped"))
        advanceTimeBy(1_100)
        runCurrent()

        assertEquals(LivePass("p1"), vm.live.value)
    }

    @Test
    fun `a pass that started during a load isn't cleared by it`() = runTest {
        val vm = viewModel()
        api.status = HeadsDownStatus(run = null)
        api.statusGate = CompletableDeferred()
        backgroundScope.launch(main.dispatcher) { vm.follow() }
        runCurrent()
        api.connections.single().send(HeadsDownStreamEvent("pass-started", "p1"))
        runCurrent()

        api.statusGate!!.complete(Unit)
        runCurrent()

        assertEquals("p1", vm.live.value?.passId)
    }

    @Test
    fun `the stream stops when the sign-in ends`() = runTest {
        val vm = viewModel()
        val following = backgroundScope.launch(main.dispatcher) { vm.follow() }
        runCurrent()
        api.connections.single().close(UnauthorizedException())
        advanceTimeBy(60_000)

        assertTrue(following.isCompleted)
        assertEquals(1, api.connections.size)
    }

    @Test
    fun `the scorecard loads when opened, and one that fails to reload stays up`() = runTest {
        api.scorecard = Scorecard(listOf(WeekScore("2026-12-21", passes = 4)))
        val vm = loaded()
        assertNull(vm.state.value.scorecard)

        vm.loadScorecard()
        advanceUntilIdle()
        assertEquals(4, vm.state.value.scorecard!!.weeks.single().passes)

        api.sideError = IOException("timeout")
        vm.loadScorecard()
        advanceUntilIdle()
        assertEquals("Couldn't load the weekly scorecard: timeout", vm.state.value.scorecardError)
        assertEquals(4, vm.state.value.scorecard!!.weeks.single().passes)
    }
}
