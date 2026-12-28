package dev.yarvis.android.ui.headsdown

import dev.yarvis.android.MainDispatcherRule
import dev.yarvis.android.api.AllowedTool
import dev.yarvis.android.api.KeepAwakeConfig
import dev.yarvis.android.api.ModelInfo
import dev.yarvis.android.api.ProviderInfo
import dev.yarvis.android.api.WorkingHours
import dev.yarvis.android.testWrites
import java.io.IOException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class HeadsDownSettingsViewModelTest {
    @get:Rule
    val main = MainDispatcherRule()

    private val api = FakeHeadsDownApi()
    private val catalog = listOf(
        ProviderInfo("anthropic", "Anthropic", listOf(ModelInfo("sonnet"), ModelInfo("opus")), available = true),
        ProviderInfo("off", "Offline", listOf(ModelInfo("x")), available = false),
        ProviderInfo("speech", "Speech", emptyList(), available = true),
    )
    private var saved = 0
    private val signingOut = MutableStateFlow(false)
    private val vm = HeadsDownSettingsViewModel(api, signingOut, testWrites(), { catalog }) { saved++ }

    @Test
    fun `nothing saves once the user signs out`() = runTest {
        vm.refresh()
        advanceUntilIdle()
        signingOut.value = true
        vm.save()
        vm.removeTool(AllowedTool("mcp:slack:send", "slack__send"))
        vm.saveKeepAwake(KeepAwakeConfig(keepDisplayOn = true, duringHeadsDown = true))
        advanceUntilIdle()

        assertTrue(api.calls.isEmpty())
    }

    @Test
    fun `the form loads, and leaves out providers with no chat model`() = runTest {
        vm.refresh()
        advanceUntilIdle()

        assertEquals(api.config, vm.state.value.draft)
        assertEquals(listOf("anthropic", "off"), vm.state.value.providers!!.map { it.id })
        assertEquals(api.keepAwake, vm.state.value.keepAwake)
    }

    @Test
    fun `a failed load says so, apart from the tools'`() = runTest {
        api.readError = IOException("timeout")
        api.sideError = IOException("no tools")
        vm.refresh()
        advanceUntilIdle()

        assertEquals("timeout", vm.state.value.loadError)
        assertEquals("no tools", vm.state.value.actionError)
        assertNull(vm.state.value.draft)
    }

    @Test
    fun `a reload keeps edits, and always-on is sent only when it was changed here`() = runTest {
        vm.refresh()
        vm.edit { it.copy(minSleepMinutes = 9) }
        // Another client turned it on.
        api.config = config(alwaysOn = true)
        vm.refresh()
        assertEquals(9, vm.state.value.draft!!.minSleepMinutes)

        vm.save()
        advanceUntilIdle()

        assertEquals(listOf("save:alwaysOn=kept"), api.calls)
        assertTrue(vm.state.value.draft!!.alwaysOn)
        assertEquals(1, saved)

        vm.edit { it.copy(alwaysOn = false) }
        vm.save()
        advanceUntilIdle()
        assertEquals("save:alwaysOn=false", api.calls.last())
    }

    @Test
    fun `edits made during a save stay, and a failed save keeps the form`() = runTest {
        vm.refresh()
        api.actionGate = CompletableDeferred()
        vm.edit { it.copy(minSleepMinutes = 9) }
        vm.save()
        vm.edit { it.copy(minSleepMinutes = 12) }
        api.actionGate!!.complete(Unit)
        advanceUntilIdle()
        assertEquals(12, vm.state.value.draft!!.minSleepMinutes)
        assertEquals(9, vm.state.value.saved!!.minSleepMinutes)

        api.actionError = IOException("too long")
        vm.save()
        advanceUntilIdle()
        assertEquals("too long", vm.state.value.actionError)
        assertEquals(12, vm.state.value.draft!!.minSleepMinutes)
        assertFalse(vm.state.value.saving)
    }

    @Test
    fun `settings read before a save don't replace what it stored`() = runTest {
        vm.refresh()
        api.configGate = CompletableDeferred()
        vm.refresh()
        vm.edit { it.copy(minSleepMinutes = 9) }
        vm.save()
        api.configGate!!.complete(Unit)
        advanceUntilIdle()

        assertEquals(9, vm.state.value.draft!!.minSleepMinutes)
    }

    @Test
    fun `nothing is saved while a field shows a number that isn't allowed`() = runTest {
        assertEquals(240, parseInRange("240", 1..240))
        for (text in listOf("241", "0", "", "5m")) assertNull(text, parseInRange(text, 1..240))

        vm.refresh()
        vm.edit { it.copy(minSleepMinutes = 9) }
        vm.setFieldInvalid("Longest sleep (min)", true)
        assertFalse(vm.state.value.canSave)
        vm.save()
        advanceUntilIdle()
        assertTrue(api.calls.isEmpty())

        vm.setFieldInvalid("Longest sleep (min)", false)
        assertTrue(vm.state.value.canSave)
        vm.save()
        advanceUntilIdle()
        assertEquals(1, api.calls.size)
    }

    @Test
    fun `turning any time off brings the last hours back`() = runTest {
        vm.refresh()
        vm.setAnyTime(false)
        assertEquals(DEFAULT_WORKING_HOURS, vm.state.value.draft!!.workingHours)

        vm.edit { it.copy(workingHours = it.workingHours!!.toggling(5).toggling(0)) }
        vm.setAnyTime(true)
        assertNull(vm.state.value.draft!!.workingHours)
        vm.setAnyTime(false)

        assertEquals(WorkingHours(listOf(0, 1, 2, 3, 4), "09:00", "17:00"), vm.state.value.draft!!.workingHours)
    }

    @Test
    fun `a tool can be taken off the list, and keep awake saves at once`() = runTest {
        api.tools = listOf(AllowedTool("mcp:slack:send", "slack/send"))
        vm.refresh()
        vm.removeTool(vm.state.value.allowedTools.single())
        vm.saveKeepAwake(KeepAwakeConfig(keepDisplayOn = true, duringHeadsDown = true))
        advanceUntilIdle()

        assertEquals(listOf("stop-allowing:mcp:slack:send", "keep-awake:true:true"), api.calls)
        assertTrue(vm.state.value.allowedTools.isEmpty())
        assertTrue(vm.state.value.keepAwake!!.keepDisplayOn)
    }

    @Test
    fun `picking a provider picks its first model, and a model no pass can use is stale`() {
        val picked = ModelChoice(config(), catalog).pickProvider("anthropic")
        assertEquals("sonnet", picked.model)
        assertFalse(ModelChoice(picked, catalog).stale)
        assertNull(ModelChoice(picked, catalog).pickProvider(null).model)

        assertTrue(ModelChoice(picked.copy(model = "gone"), catalog).stale)
        assertTrue(ModelChoice(picked.copy(provider = "gone"), catalog).stale)
        assertTrue(ModelChoice(picked.copy(provider = "off", model = "x"), catalog).stale)
        assertFalse(ModelChoice(picked.copy(model = "gone"), null).stale)
        assertFalse(ModelChoice(config(), catalog).stale)
    }
}
