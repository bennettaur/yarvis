package dev.yarvis.android.ui.factory

import dev.yarvis.android.api.AcceptedPlan
import dev.yarvis.android.api.AcceptedRepo
import dev.yarvis.android.api.NewShapingRun
import dev.yarvis.android.api.PlanLine
import dev.yarvis.android.api.PlanRepo
import dev.yarvis.android.api.PlanReview
import dev.yarvis.android.api.ShapingDetail
import dev.yarvis.android.api.ShapingRun

// The rules of shaping runs and their plans, as the web has them
// (`ShapingSection`, `ShapingRunPage` and `PlanReviewPanel` in `src/components/factory`).

enum class ShapingKind(val wire: String, val label: String, val hint: String) {
    Pitch("pitch", "Pitch an idea", "Researches first, then interviews you."),
    Feature("feature", "Talk through a feature", "Interviews you first, then checks the plan against what exists."),
}

/** The form that starts a shaping run. */
data class ShapingForm(val kind: ShapingKind = ShapingKind.Pitch, val title: String = "", val pitch: String = "") {
    fun withTitle(text: String) = copy(title = text.take(MAX_TITLE))

    fun withPitch(text: String) = copy(pitch = text.take(MAX_PITCH))

    /** What Start sends, or null while there isn't enough to send. */
    fun toSend(): NewShapingRun? =
        if (title.isBlank() || pitch.isBlank()) null else NewShapingRun(kind.wire, title.trim(), pitch.trim())

    companion object {
        /** The server's limits. */
        const val MAX_TITLE = 200
        const val MAX_PITCH = 20_000
    }
}

fun isActive(run: ShapingRun): Boolean = run.status == "active"

/** The run is ending: its workspace is being removed, and nothing has gone wrong with that. */
fun isFinishing(run: ShapingRun): Boolean = run.workspaceStatus == "archiving" && run.workspaceError == null

/** Whether the plan can be reviewed: the session wrote a doc and the run isn't ending. */
fun canBuild(detail: ShapingDetail): Boolean =
    isActive(detail.run) && detail.run.workspaceStatus != "archiving" && detail.doc.content != null

/** What stands in for a session that isn't running. */
fun noSession(run: ShapingRun): String = when (run.workspaceStatus) {
    "active" -> "No session is running. Open the workspace to start one."
    "creating" -> "Starting the session…"
    else -> "The session isn't running."
}

/** What stands in for a requirements doc that can't be shown. */
fun noDoc(detail: ShapingDetail): String = detail.doc.problem
    ?: if (isActive(detail.run)) {
        "The session writes the requirements here as you talk."
    } else {
        "The run finished without a requirements doc."
    }

fun finishWarning(detail: ShapingDetail): String =
    "This ends the session and deletes its workspace, with any repos it cloned and any other files in it. " +
        if (detail.doc.content == null) "There is no requirements doc to keep yet." else "The requirements doc stays here."

// ---- plan review ----

/** One repo's part of a plan as the user edits it, with one criterion a line. */
data class RepoDraft(
    /** Its place in the plan, which stays put when another repo is dropped. */
    val key: Int,
    val cloneUrl: String,
    val criteria: String,
    val buildAndTest: String,
    val tooling: String,
    val registered: String?,
) {
    val name: String get() = registered ?: cloneUrl

    fun toAccept() = AcceptedRepo(
        cloneUrl = cloneUrl,
        criteria = criteria.split("\n").filter { it.isNotBlank() },
        // The page doesn't show a registered repo's drafts, so they aren't sent.
        buildAndTest = if (registered == null) buildAndTest else "",
        tooling = if (registered == null) tooling else "",
    )
}

private fun RepoDraft(key: Int, repo: PlanRepo) = RepoDraft(
    key = key,
    cloneUrl = repo.cloneUrl,
    criteria = repo.criteria.filter { it.isNotBlank() }.joinToString("\n"),
    buildAndTest = repo.buildAndTest,
    tooling = repo.tooling,
    registered = repo.registered,
)

/** A plan as it was read, with the user's edits. */
data class PlanDraft(val plan: PlanReview, val title: String, val lineId: String, val repos: List<RepoDraft>) {
    /** A line builds only in its own repos, so it needs to have every repo of the plan. */
    val lines: List<PlanLine>
        get() = plan.lines.filter { line ->
            line.repos == null || repos.all { it.registered != null && it.registered in line.repos }
        }

    val line: PlanLine? get() = lines.find { it.id == lineId } ?: lines.firstOrNull()

    fun edit(repo: RepoDraft) = copy(repos = repos.map { if (it.key == repo.key) repo else it })

    fun drop(repo: RepoDraft) = copy(repos = repos.filter { it.key != repo.key })

    /** What accepting sends: the edits, under the hash of the plan that was shown. Null when there is nothing to build. */
    fun toAccept(): AcceptedPlan? {
        val hash = plan.hash ?: return null
        if (repos.isEmpty()) return null
        return AcceptedPlan(hash, title, line?.id.orEmpty(), repos.map { it.toAccept() })
    }
}

fun PlanDraft(plan: PlanReview) = PlanDraft(
    plan = plan,
    title = plan.title,
    lineId = plan.lines.firstOrNull()?.id.orEmpty(),
    repos = plan.repos.mapIndexed { key, repo -> RepoDraft(key, repo) },
)

/** The doc in pieces of at most [CHUNK_LINES] lines and [CHUNK_CHARS] characters, since a phone screen can't lay out a very tall text in one go. */
fun docChunks(doc: String): List<String> =
    doc.split("\n").chunked(CHUNK_LINES) { it.joinToString("\n") }.flatMap { if (it.length > CHUNK_CHARS) splitLong(it) else listOf(it) }

private fun splitLong(text: String): List<String> = buildList {
    var start = 0
    while (start < text.length) {
        var end = minOf(start + CHUNK_CHARS, text.length)
        // Not between the two halves of an emoji, which would show as two broken characters.
        if (end < text.length && text[end - 1].isHighSurrogate()) end--
        add(text.substring(start, end))
        start = end
    }
}

private const val CHUNK_LINES = 50

/** 50 lines of 200 characters, so only a doc with very long lines is split mid-line. */
private const val CHUNK_CHARS = 10_000
