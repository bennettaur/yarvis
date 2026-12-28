package dev.yarvis.android.ui.headsdown

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.yarvis.android.api.AllowedTool
import dev.yarvis.android.api.HeadsDownApi
import dev.yarvis.android.api.HeadsDownConfig
import dev.yarvis.android.api.KeepAwakeConfig
import dev.yarvis.android.api.ModelInfo
import dev.yarvis.android.api.NightShift
import dev.yarvis.android.api.ProviderInfo
import dev.yarvis.android.api.ReauthCancelledException
import dev.yarvis.android.api.WorkingHours
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

val DEFAULT_WORKING_HOURS = WorkingHours(days = listOf(1, 2, 3, 4, 5), start = "09:00", end = "17:00")
val DEFAULT_NIGHT_SHIFT = NightShift(start = "23:00", end = "07:00")
const val DEFAULT_DAILY_PASSES = 100

/** The server's limit on the standing guidance. */
const val MAX_GUIDANCE_CHARS = 4000

/** By the numbers [WorkingHours.days] uses. */
val DAY_NAMES = listOf("Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat")

fun WorkingHours.toggling(day: Int): WorkingHours = copy(days = if (day in days) days - day else (days + day).sorted())

/** The model a config names, checked against the chat catalogue. [providers] is null until that loads. */
class ModelChoice(private val config: HeadsDownConfig, private val providers: List<ProviderInfo>?) {
    val models: List<ModelInfo> get() = modelsOf(config.provider)

    /** The saved provider has left the catalogue. It stays in the picker, so that doesn't name another one. */
    val providerMissing: Boolean get() = config.provider != null && providers.orEmpty().none { it.id == config.provider }

    val modelMissing: Boolean get() = config.model != null && models.none { it.id == config.model }

    /** Passes will fail: a model they can't resolve isn't replaced by the default. */
    val stale: Boolean
        get() = providers != null &&
            (providerMissing || modelMissing || providers.any { it.id == config.provider && !it.available })

    /** Picking a provider picks its first model. Null, or one with no models, means the default chat model. */
    fun pickProvider(id: String?): HeadsDownConfig {
        val model = modelsOf(id).firstOrNull()?.id
        return config.copy(provider = id.takeIf { model != null }, model = model)
    }

    private fun modelsOf(provider: String?) = providers?.firstOrNull { it.id == provider }?.models.orEmpty()
}

data class HeadsDownSettingsState(
    /** What the server has stored, as the form last read it. */
    val saved: HeadsDownConfig? = null,
    /** What the form shows. */
    val draft: HeadsDownConfig? = null,
    /** The hours to go back to when "Any time" is turned off. */
    val lastHours: WorkingHours = DEFAULT_WORKING_HOURS,
    val allowedTools: List<AllowedTool> = emptyList(),
    /** Providers with a chat model. Null until the catalogue loads. */
    val providers: List<ProviderInfo>? = null,
    val loadError: String? = null,
    val saving: Boolean = false,
    /** Number fields showing something that isn't in their range, by label. The draft holds their last good value. */
    val invalidFields: Set<String> = emptySet(),
    /** Why a save, or loading or changing the lists beside the form, failed. */
    val actionError: String? = null,
    val keepAwake: KeepAwakeConfig? = null,
    val savingKeepAwake: Boolean = false,
    val keepAwakeError: String? = null,
) {
    val canSave: Boolean get() = draft != null && !saving && invalidFields.isEmpty()
}

/** The number typed into a settings field, or null when it isn't one the server takes. */
fun parseInRange(text: String, range: IntRange): Int? = text.toIntOrNull()?.takeIf { it in range }

/** The Heads down page's Settings tab: pace, working hours, model, allowed tools, and keeping the server's Mac awake. */
class HeadsDownSettingsViewModel(
    private val api: HeadsDownApi,
    /** True once the user taps Sign out. The form stays up until the server answers, but must not save. */
    private val signingOut: StateFlow<Boolean>,
    private val writes: CoroutineScope,
    private val providers: suspend () -> List<ProviderInfo>,
    /** The page's header and routine line depend on these settings. */
    private val onSaved: () -> Unit,
) : ViewModel() {
    private val _state = MutableStateFlow(HeadsDownSettingsState())
    val state: StateFlow<HeadsDownSettingsState> = _state.asStateFlow()

    private var load: Job? = null

    /** Counts saves, so a read that began before one doesn't bring the old settings back. */
    private var saves = 0

    fun refresh() {
        if (_state.value.saving) return
        load?.cancel()
        val savesAtStart = saves
        load = viewModelScope.launch {
            launch {
                val error = failureOf {
                    val config = api.headsDownConfig()
                    // Both or neither: an edited form is compared with the config it started from.
                    _state.update { if (it.draft == it.saved && saves == savesAtStart) it.showing(config) else it }
                }
                _state.update { it.copy(loadError = error) }
            }
            _state.update { it.copy(actionError = null) }
            launch { reportFailure { loadTools() } }
            launch {
                reportFailure {
                    val catalog = providers().filter { it.models.isNotEmpty() }
                    _state.update { it.copy(providers = catalog) }
                }
            }
            launch {
                val error = failureOf {
                    val config = api.keepAwakeConfig()
                    _state.update { if (it.savingKeepAwake) it else it.copy(keepAwake = config) }
                }
                _state.update { it.copy(keepAwakeError = error) }
            }
        }
    }

    private suspend fun loadTools() {
        val tools = api.headsDownAllowedTools()
        _state.update { it.copy(allowedTools = tools) }
    }

    fun edit(change: (HeadsDownConfig) -> HeadsDownConfig) = _state.update {
        val draft = it.draft?.let(change)
        it.copy(draft = draft, lastHours = draft?.workingHours ?: it.lastHours)
    }

    fun setFieldInvalid(label: String, invalid: Boolean) = _state.update {
        it.copy(invalidFields = if (invalid) it.invalidFields + label else it.invalidFields - label)
    }

    fun setAnyTime(anyTime: Boolean) = _state.update {
        it.copy(draft = it.draft?.copy(workingHours = if (anyTime) null else it.lastHours))
    }

    fun save() {
        val sent = _state.value.draft ?: return
        val started = _state.value.saved ?: return
        if (signingOut.value || !_state.value.canSave) return
        saves++
        _state.update { it.copy(saving = true, actionError = null) }
        writes.launch {
            // Stop turns always-on off on the server while this form may still hold
            // it on, so it is only sent when the user changed it here.
            val error = failureOf {
                val saved = api.saveHeadsDownConfig(sent, sendAlwaysOn = sent.alwaysOn != started.alwaysOn)
                _state.update { if (it.draft == sent) it.showing(saved) else it.copy(saved = saved, draft = it.draft?.keepingEdits(sent, saved)) }
                onSaved()
            }
            _state.update { it.copy(saving = false, actionError = error) }
        }
    }

    fun removeTool(tool: AllowedTool) {
        if (signingOut.value) return
        _state.update { it.copy(actionError = null) }
        writes.launch {
            reportFailure {
                api.stopAllowingHeadsDownTool(tool.id)
                loadTools()
            }
        }
    }

    /** Each switch saves at once. */
    fun saveKeepAwake(config: KeepAwakeConfig) {
        if (signingOut.value || _state.value.savingKeepAwake) return
        _state.update { it.copy(savingKeepAwake = true, keepAwakeError = null) }
        writes.launch {
            val error = failureOf {
                val saved = api.saveKeepAwakeConfig(config)
                _state.update { it.copy(keepAwake = saved) }
            }
            _state.update { it.copy(savingKeepAwake = false, keepAwakeError = error) }
        }
    }

    private fun HeadsDownSettingsState.showing(config: HeadsDownConfig) =
        copy(saved = config, draft = config, lastHours = config.workingHours ?: lastHours)

    /** Edits made while a save ran stay, but an untouched always-on follows the server. */
    private fun HeadsDownConfig.keepingEdits(sent: HeadsDownConfig, saved: HeadsDownConfig) =
        if (alwaysOn == sent.alwaysOn) copy(alwaysOn = saved.alwaysOn) else this

    private suspend fun reportFailure(block: suspend () -> Unit) {
        val error = failureOf(block) ?: return
        _state.update { it.copy(actionError = error) }
    }

    /** Runs [block] and returns why it failed, or null. */
    private suspend fun failureOf(block: suspend () -> Unit): String? = try {
        block()
        null
    } catch (e: CancellationException) {
        throw e
    } catch (_: ReauthCancelledException) {
        null
    } catch (e: Exception) {
        e.message ?: "no answer from the server"
    }
}
