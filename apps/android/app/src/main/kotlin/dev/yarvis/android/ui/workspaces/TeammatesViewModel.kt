package dev.yarvis.android.ui.workspaces

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.yarvis.android.api.Teammate
import dev.yarvis.android.api.Teammates
import dev.yarvis.android.api.WorkspacesApi
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

data class TeammatesState(
    /** Null until the first answer. */
    val team: Teammates? = null,
    val error: String? = null,
)

/** The workspace's agent team, read again every few seconds while a page shows it. */
class TeammatesViewModel(private val api: WorkspacesApi, private val workspaceId: String) : ViewModel() {
    private val _state = MutableStateFlow(TeammatesState())
    val state: StateFlow<TeammatesState> = _state.asStateFlow()

    private var poll: Job? = null

    fun resume() {
        poll?.cancel()
        poll = viewModelScope.launch {
            while (true) {
                load()
                delay(POLL_MS)
            }
        }
    }

    fun pause() {
        poll?.cancel()
        poll = null
    }

    private suspend fun load() {
        try {
            val team = api.teammates(workspaceId)
            _state.value = TeammatesState(team)
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            _state.update { it.copy(error = "Couldn't load teammates: ${e.message}") }
        }
    }

    private companion object {
        /** The web's. */
        const val POLL_MS = 3_000L
    }
}

private val WORK_ICONS = mapOf(
    "research" to "🔎",
    "coding" to "📝",
    "testing" to "🧪",
    "shell" to "💻",
    "planning" to "📋",
    "reviewing" to "👀",
    "delegating" to "🤝",
    "thinking" to "💭",
    "idle" to "💤",
)

internal fun teammateName(teammate: Teammate): String = teammate.name ?: "Teammate"

/** What it is doing, its last action and its model, as the web's card shows them. */
internal fun teammateStatus(teammate: Teammate): String {
    val work = teammate.work?.let { listOfNotNull(WORK_ICONS[it], it).joinToString(" ") } ?: "No activity reported yet"
    return listOf(work, teammate.lastAction, teammate.model).filterNot { it.isNullOrEmpty() }.joinToString(" · ")
}

/** Why the list is empty, or null when it isn't. */
internal fun noTeammatesText(team: Teammates): String? = when {
    team.teammates.isNotEmpty() -> null
    team.tmuxMissing ->
        "An agent team is running, but the Yarvis server can't find tmux to show it with. Install tmux on the server's machine."
    else ->
        "No agent team found in this workspace. Teammates that Claude Code starts in split panes show up here. " +
            "That takes \"teammateMode\": \"tmux\" in its settings."
}

internal const val SCROLLED_IN_TMUX =
    "Scrolled back in a tmux window. Typing here does nothing until that window leaves scrollback (press q there)."
