package dev.yarvis.android.ui.headsdown

import dev.yarvis.android.api.AttentionItem
import dev.yarvis.android.api.YarvisJson
import kotlinx.serialization.DeserializationStrategy
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.JsonObject
import okhttp3.HttpUrl

private const val MERGE_PREFIX = "heads-down-merge:"

/** A merge a pass announced, carried on its attention item's payload. */
@Serializable
data class MergeAnnouncement(
    /** "owner/repo", or empty when the merge call didn't name one. */
    val repo: String = "",
    /** Null for an instruction to a workspace's session that mentions merging, where the PR isn't known. */
    val number: Int? = null,
    val title: String? = null,
    /** The pass's own judgment: "low", "medium", "high", or "unknown" when it merged without announcing it first. */
    val risk: String,
    val why: String = "",
) {
    val label: String
        get() = when {
            number == null -> "A workspace's session"
            repo.isEmpty() -> "#$number"
            else -> "$repo#$number"
        }

    /** What the alert says heads-down mode is doing. An instruction that mentions merging may not ask for a merge. */
    val heading: String
        get() = if (number == null) "Heads down is sending an instruction that mentions merging" else "Heads down is merging a PR"

    val url: String? get() = number?.let { pullRequestUrl(repo, it) }
}

/** An unresolved review thread on a PR heads-down mode wants to merge. Author and body are third-party text. */
@Serializable
data class FeedbackThread(
    val path: String? = null,
    val line: Int? = null,
    /** True when the code the thread was left on has since changed. */
    val outdated: Boolean = false,
    val author: String = "",
    val body: String = "",
    val replies: Int = 0,
) {
    val heading: String
        get() = buildString {
            append("Reviewer comment from $author")
            if (path != null) append(" on $path" + (line?.let { ":$it" } ?: ""))
            if (outdated) append(" (outdated)")
            if (replies > 0) append(" · $replies repl${if (replies == 1) "y" else "ies"}")
        }
}

@Serializable
data class PrFeedback(
    val repo: String,
    val number: Int,
    val title: String? = null,
    val workspaceId: String? = null,
    /** True once heads-down mode told the workspace's session to address the feedback. */
    val handedOff: Boolean = false,
    /** The first few unresolved threads; [threadCount] counts them all. */
    val threads: List<FeedbackThread>,
    val threadCount: Int = 0,
    val threadsTruncated: Boolean = false,
    val changesRequestedBy: List<String>,
    val fromOutsiders: Boolean = false,
) {
    /** Why the PR's workspace did or didn't act on the feedback. */
    val handoffNote: String
        get() = when {
            handedOff -> "Its workspace was asked to address this feedback, and some is still open."
            workspaceId.isNullOrEmpty() -> "No workspace has this PR, so nobody was asked to address it."
            fromOutsiders -> "Some of it may be from people outside the repo, so its workspace wasn't asked to act on it."
            else -> "Its workspace couldn't be asked to address this."
        }

    val moreThreadsNote: String?
        get() {
            val hidden = threadCount - threads.size
            return when {
                hidden > 0 -> "$hidden more unresolved thread${if (hidden > 1) "s" else ""} on the PR."
                threadsTruncated -> "The PR may have more threads that couldn't be loaded."
                else -> null
            }
        }
}

/** A merge held back for open review feedback, waiting on the user's approval of [questionId]. */
@Serializable
data class MergeReview(
    val questionId: String,
    val prs: List<PrFeedback>,
    /** Why the feedback couldn't be checked, when it couldn't. */
    val unchecked: String? = null,
    /** The text the call would type into a workspace's session, when it types any. */
    val instruction: String? = null,
) {
    val heading: String
        get() {
            val whichPr = if (unchecked != null) "a PR it couldn't check for feedback" else "a PR with open feedback"
            return if (instruction != null) {
                "Heads down wants to send an instruction that mentions merging $whichPr"
            } else {
                "Heads down wants to merge $whichPr"
            }
        }

    val approveLabel: String get() = if (instruction != null) "Approve sending it" else "Approve merge"
    val denyLabel: String get() = if (instruction != null) "Review, don't send" else "Review, don't merge"

    /** The PR that denying opens, or null when it can't name one. */
    val reviewUrl: String? get() = prs.firstOrNull()?.let { pullRequestUrl(it.repo, it.number) }
}

private val MERGE_RISKS = setOf("low", "medium", "high", "unknown")

fun mergeRiskLabel(risk: String): String = if (risk == "unknown") "Risk not assessed" else "Heads down rates it $risk risk"

/** The merge an attention item announces, if it is a heads-down merge alert. */
fun mergeAnnouncementOf(item: AttentionItem): MergeAnnouncement? {
    if (item.source != "system" || item.sessionKey?.startsWith(MERGE_PREFIX) != true) return null
    return item.payloadField("headsDownMerge", MergeAnnouncement.serializer())?.takeIf { it.risk in MERGE_RISKS }
}

/** The held merge an attention item asks about. Only one whose question is the item's own counts. */
fun mergeReviewOf(item: AttentionItem): MergeReview? {
    if (item.kind != "permission") return null
    val questionId = item.headsDownQuestionId ?: return null
    return item.payloadField("headsDownMergeReview", MergeReview.serializer())?.takeIf { it.questionId == questionId }
}

private fun <T> AttentionItem.payloadField(name: String, serializer: DeserializationStrategy<T>): T? {
    val raw = (payload as? JsonObject)?.get(name) ?: return null
    return runCatching { YarvisJson.decodeFromJsonElement(serializer, raw) }.getOrNull()
}

/** A GitHub PR's page, or null when [repo] isn't "owner/name". Heads-down mode only names GitHub PRs. */
internal fun pullRequestUrl(repo: String, number: Int): String? {
    val parts = repo.split('/')
    if (parts.size != 2 || parts.any { it.isEmpty() || it == "." || it == ".." }) return null
    return HttpUrl.Builder().scheme("https").host("github.com")
        .addPathSegment(parts[0]).addPathSegment(parts[1]).addPathSegment("pull").addPathSegment("$number")
        .build().toString()
}
