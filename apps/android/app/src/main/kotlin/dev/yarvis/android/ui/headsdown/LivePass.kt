package dev.yarvis.android.ui.headsdown

import dev.yarvis.android.api.ChatEvent
import dev.yarvis.android.api.HeadsDownPass
import dev.yarvis.android.api.HeadsDownStatus
import dev.yarvis.android.api.HeadsDownStreamEvent
import dev.yarvis.android.api.ToolActivity

/** What the pass in flight has done so far, built from its streamed events. */
data class LivePass(
    val passId: String,
    val activity: List<ToolActivity> = emptyList(),
    /** The latest stretch of reasoning: what it thought before its last call or reply. */
    val thought: String = "",
    /** Reasoning is still streaming into [thought]; the next stretch replaces it. */
    val isThinking: Boolean = false,
    val text: String = "",
    /** The error the turn just ended on. */
    val error: String? = null,
    /** The server said it will try the pass again after [error]. */
    val retrying: Boolean = false,
) {
    /** The error, and whether it tries again. */
    val errorLine: String? get() = error?.let { if (retrying) "$it Trying again shortly." else it }

    /** The latest thought's first line, for when it is folded. */
    val thoughtLine: String get() = thought.trimStart().lineSequence().first()

    fun apply(event: ChatEvent): LivePass = when (event.type) {
        "delta" -> working().copy(text = text + event.text.orEmpty(), isThinking = false)
        "reasoning" -> working().copy(
            thought = if (isThinking) thought + event.text.orEmpty() else event.text.orEmpty(),
            isThinking = true,
        )
        // Whether it tries again is the server's call; it says so with pass-retrying.
        "error" -> copy(isThinking = false, error = event.message ?: "The pass failed.", retrying = false)
        "tool_call" -> {
            val id = event.id
            if (id == null) {
                this
            } else {
                working().copy(
                    isThinking = false,
                    activity = activity + ToolActivity(id, event.name ?: id, event.server, event.args),
                )
            }
        }
        "tool_result" -> copy(
            activity = activity.map {
                if (it.id != event.id) it else it.copy(status = event.status ?: "ok", result = event.result, durationMs = event.durationMs)
            },
        )
        else -> this
    }

    /** Work has carried on, so the last error and its retry are behind it. */
    private fun working() = copy(error = null, retrying = false)
}

/** The pass in flight after [event]. */
fun followPass(live: LivePass?, event: HeadsDownStreamEvent): LivePass? = when (event.type) {
    "pass-started" -> event.passId?.let(::LivePass)
    "pass-event" -> if (live != null && live.passId == event.passId && event.event != null) live.apply(event.event) else live
    "pass-retrying" -> if (live != null && live.passId == event.passId) live.copy(retrying = true) else live
    "pass-finished" -> null
    else -> live
}

/** Whether [event] means something the page lists may have changed. */
fun changesLists(event: HeadsDownStreamEvent): Boolean = event.type == "changed" || event.type == "pass-finished"

/**
 * Whether [passId] is over, going by lists read after it started. A pass that
 * finished while the stream was down sent its pass-finished to nobody.
 */
fun passIsOver(passId: String, status: HeadsDownStatus?, passes: List<HeadsDownPass>?): Boolean =
    (status != null && status.run == null) || passes?.firstOrNull { it.id == passId }?.finishedAt != null
