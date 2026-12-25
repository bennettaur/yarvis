package dev.yarvis.android.ui.headsdown

import dev.yarvis.android.api.AttentionItem
import dev.yarvis.android.api.AttentionNavTarget
import dev.yarvis.android.api.HeadsDownPassModel
import dev.yarvis.android.api.HeadsDownQuestion
import dev.yarvis.android.api.HeadsDownRun
import dev.yarvis.android.api.WorkStream
import dev.yarvis.android.api.WorkStreamShip
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.contentOrNull

/** What a question's card says above its buttons, so nothing it asks for is left out. */
data class QuestionCardContent(
    val label: String,
    val question: String,
    val situation: String?,
    /** The workspace the call names, by its current name. */
    val workspace: String?,
    /** The exact call an approval lets run. Null for a question, which runs nothing. */
    val arguments: JsonElement?,
    /** Set for a held merge: its instruction, its PRs' feedback, or why that couldn't be checked. */
    val review: MergeReview?,
)

fun questionCardContent(question: HeadsDownQuestion, review: MergeReview?, workspaceNames: Map<String, String>): QuestionCardContent {
    val approval = question.kind == "approval"
    val arguments = question.toolArgs?.takeIf { it != JsonNull && (approval || review != null) }
    val workspaceId = ((arguments as? JsonObject)?.get("workspaceId") as? JsonPrimitive)?.contentOrNull
    return QuestionCardContent(
        label = review?.heading ?: if (approval) "Approval" else "Question",
        question = question.question,
        situation = question.situation?.ifEmpty { null },
        workspace = workspaceNames[workspaceId?.lowercase()],
        arguments = arguments,
        review = review,
    )
}

/**
 * Everything that decides what the cards say and where they sit. A tap counts
 * only once this has stayed the same for a moment. Text the user is typing is
 * left out, since that moves nothing under their finger.
 */
data class CardsShown(
    val questions: List<Pair<HeadsDownQuestion, MergeReview?>>,
    val merges: List<ShownMerge>,
    val statusLoaded: Boolean,
    /** Its focus, pause and stop time set the header's height. */
    val run: HeadsDownRun?,
    val model: HeadsDownPassModel?,
    val loadError: String?,
    val actionErrors: Map<String, String>,
    val workspaceNames: Map<String, String>,
)

data class ShownMerge(val itemId: String, val merge: MergeAnnouncement, val target: AttentionNavTarget?)

fun cardsShown(
    page: HeadsDownPage,
    questions: List<HeadsDownQuestion>,
    reviews: Map<String, MergeReview>,
    alerts: List<Pair<AttentionItem, MergeAnnouncement>>,
) = CardsShown(
    questions = questions.map { it to reviews[it.id] },
    merges = alerts.map { (item, merge) -> ShownMerge(item.id, merge, item.target) },
    statusLoaded = page.status != null,
    run = page.status?.run,
    model = page.status?.model,
    loadError = page.loadError,
    actionErrors = page.actionErrors,
    workspaceNames = page.workspaceNames,
)

/** The same for the work streams, which sit under the cards and the calls approved on their own. */
data class StreamsShown(val cards: CardsShown, val approvedIds: List<String>, val streams: List<WorkStream>)

fun streamsShown(cards: CardsShown, page: HeadsDownPage) =
    StreamsShown(cards, page.autoApprovals.map { it.id }, page.streams.orEmpty())

/** Asked before marking a PR safe to ship at [sha]. */
fun safeToShipQuestion(ship: WorkStreamShip, sha: String): String =
    "Mark ${ship.repo}#${ship.number} safe to ship at ${sha.take(7)}?\n\nLets heads-down mode merge and deploy this commit without asking."

private val CommitHash = Regex("[0-9a-fA-F]+")

/** The commit's page on the PR. Null when [sha] isn't a commit's hash. */
fun prCommitUrl(ship: WorkStreamShip, sha: String): String? = if (CommitHash.matches(sha)) "${ship.url}/commits/$sha" else null
