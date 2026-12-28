package dev.yarvis.android.ui.tools

import dev.yarvis.android.api.McpToolsApi
import dev.yarvis.android.api.RatedTool
import dev.yarvis.android.api.ReauthCancelledException
import dev.yarvis.android.api.SeenTool
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

/** Every risk as the app shows it, least harm first. */
enum class ToolRisk(val value: String, val label: String) {
    Read("read", "Read"),
    Write("write", "Write"),
    High("high", "High risk"),
    ;

    companion object {
        fun of(value: String?): ToolRisk? = entries.firstOrNull { it.value == value }
    }
}

/** The suggested rating when it is riskier than the one the user confirmed. */
fun riskierSuggestion(tool: RatedTool): ToolRisk? {
    val confirmed = ToolRisk.of(tool.confirmedRisk) ?: return null
    return ToolRisk.of(tool.suggestedRisk)?.takeIf { it > confirmed }
}

/** What the tool's rating and its server's trust mean for its calls. */
fun ratingEffect(tool: RatedTool): String = when {
    tool.risk == ToolRisk.High.value -> "High risk: heads-down mode always asks, even if you allowed it there."
    tool.confirmedRisk == ToolRisk.Read.value && tool.server?.trusted == true ->
        "Later calls run without asking. This one still needs your answer."
    else -> "Asks each time, unless you allow it, or confirm it as read on a server you trust. This call still needs your answer."
}

/** Why something set from a prompt was refused. */
fun toolChangedMessage(name: String): String =
    "Nothing was saved: $name or its suggested risk changed after this prompt was shown. Check it and try again. " +
        "The call still waits for your answer."

/** The tool an approval prompt is about, as its server lists it now. */
data class PromptTool(
    /** Null until it is read, and when it is no longer listed. */
    val tool: RatedTool? = null,
    val loaded: Boolean = false,
    /** The listed tool is the one the prompt was raised for. */
    val current: Boolean = false,
    /** A change to its rating or its server's trust is being saved. */
    val busy: Boolean = false,
    val loadError: String? = null,
    val saveError: String? = null,
) {
    /** Whether its approval can offer to stop asking. Offered while the tool loads, since the server checks the hash. */
    val canRemember: Boolean get() = !loaded || current
}

/**
 * The ratings and server trust of the MCP tools whose approval prompts are on
 * screen, and changing them from there. A change decides about later calls and
 * never answers the one that waits.
 */
class PromptTools(
    private val api: McpToolsApi,
    private val scope: CoroutineScope,
    /** False once the user signs out, when nothing more may be sent. */
    private val mayAct: () -> Boolean = { true },
) {
    private val _state = MutableStateFlow<Map<SeenTool, PromptTool>>(emptyMap())
    val state: StateFlow<Map<SeenTool, PromptTool>> = _state.asStateFlow()

    private var reads = 0

    /** The last read shown for each tool, so an older answer can't replace a newer one. */
    private val shownRead = mutableMapOf<SeenTool, Int>()

    /** Reads the tools of the prompts now on screen, and drops the rest. */
    fun show(tools: Set<SeenTool>) {
        _state.update { old -> tools.associateWith { old[it] ?: PromptTool() } }
        shownRead.keys.retainAll(tools)
        reload()
    }

    fun reload() {
        scope.launch { readAll() }
    }

    /** Several prompts can be about one tool or server, so a change rereads them all. */
    private suspend fun readAll() = coroutineScope { for (seen in _state.value.keys) launch { read(seen) } }

    private suspend fun read(seen: SeenTool) {
        val number = ++reads
        val result = try {
            Result.success(api.mcpTool(seen.id))
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            Result.failure(e)
        }
        if (number < (shownRead[seen] ?: 0) || seen !in _state.value) return
        shownRead[seen] = number
        change(seen) { shown ->
            result.fold(
                { tool -> shown.copy(tool = tool, loaded = true, current = tool?.contentHash == seen.contentHash, loadError = null) },
                { shown.copy(loadError = "Couldn't read this tool's risk: ${it.message ?: "no answer from the server"}") },
            )
        }
    }

    fun setRisk(seen: SeenTool, risk: ToolRisk) {
        val tool = _state.value[seen]?.takeIf { it.current }?.tool ?: return
        save(seen) {
            if (api.rateTool(seen, tool.suggestedRisk, risk.value)) null else toolChangedMessage(tool.name.ifEmpty { seen.id })
        }
    }

    fun setTrusted(seen: SeenTool, trusted: Boolean) {
        val server = _state.value[seen]?.tool?.server ?: return
        save(seen) {
            api.trustMcpServer(server, trusted)
            null
        }
    }

    /** Runs one change at a time per tool. [change] answers why it was refused, or null. */
    private fun save(seen: SeenTool, change: suspend () -> String?) {
        if (!mayAct() || _state.value[seen]?.busy != false) return
        change(seen) { it.copy(busy = true, saveError = null) }
        scope.launch {
            val failure = try {
                change()
            } catch (e: CancellationException) {
                throw e
            } catch (_: ReauthCancelledException) {
                // The user closed the code prompt; nothing was sent.
                null
            } catch (e: Exception) {
                e.message ?: "Couldn't save that"
            }
            change(seen) { it.copy(saveError = failure) }
            readAll()
            change(seen) { it.copy(busy = false) }
        }
    }

    private fun change(seen: SeenTool, change: (PromptTool) -> PromptTool) =
        _state.update { all -> all[seen]?.let { all + (seen to change(it)) } ?: all }
}
