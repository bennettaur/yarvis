package dev.yarvis.android.ui.headsdown

import dev.yarvis.android.api.AttentionItem
import dev.yarvis.android.api.AttentionNavTarget
import dev.yarvis.android.api.HeadsDownPassModel
import dev.yarvis.android.api.HeadsDownQuestion
import dev.yarvis.android.api.HeadsDownRun
import dev.yarvis.android.api.SeenTool
import dev.yarvis.android.api.WorkStream
import dev.yarvis.android.api.WorkStreamShip
import dev.yarvis.android.ui.tools.PromptTool
import java.time.Instant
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
    /** For a held merge, says which tool it would call, over the arguments. */
    val call: String?,
    /** The arguments of the call an approval lets run. Null for a question, which runs nothing, and for a call with none. */
    val arguments: JsonElement?,
    /** What the decision model made of the call. Null when it wasn't asked. */
    val decision: String?,
    /** Set for a held merge: its instruction, its PRs' feedback, or why that couldn't be checked. */
    val review: MergeReview?,
    /** False for a held merge that names neither its PR nor the tool it would call, which nobody could judge. */
    val canApprove: Boolean,
)

fun questionCardContent(question: HeadsDownQuestion, review: MergeReview?, workspaceNames: Map<String, String>): QuestionCardContent {
    val approval = question.kind == "approval"
    val arguments = question.toolArgs?.takeIf { it != JsonNull && (approval || review != null) }
    val workspaceId = ((arguments as? JsonObject)?.get("workspaceId") as? JsonPrimitive)?.contentOrNull
    val tool = question.action?.ifEmpty { null }
    return QuestionCardContent(
        label = review?.heading ?: if (approval) "Approval" else "Question",
        question = question.question,
        situation = question.situation?.ifEmpty { null },
        workspace = workspaceNames[workspaceId?.lowercase()],
        call = when {
            review == null -> null
            tool == null -> "It doesn't say which tool it would call."
            arguments == null -> "It would call $tool with no arguments."
            else -> "It would call $tool with:"
        },
        arguments = arguments,
        decision = question.decisionReview?.label,
        review = review,
        canApprove = review?.unchecked == null || tool != null,
    )
}

/**
 * Everything that decides what the cards say and where they sit. A tap counts
 * only once this has stayed the same for a moment. Text the user is typing is
 * left out, since that moves nothing under their finger.
 */
data class CardsShown(
    val questions: List<Pair<HeadsDownQuestion, MergeReview?>>,
    /** Each shows on its card, and decides whether it has its always allow buttons. */
    val promptTools: Map<SeenTool, PromptTool>,
    val merges: List<ShownMerge>,
    val statusLoaded: Boolean,
    /** Its focus, pause and stop time set the header's height. */
    val run: HeadsDownRun?,
    /** What the header says happens next, which can wrap to a second line. */
    val nextPass: String?,
    /** Grows with what the passes used. */
    val passesToday: String?,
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
    working: Boolean,
) = CardsShown(
    questions = questions.map { it to reviews[it.id] },
    promptTools = page.promptTools.mapValues { it.value.copy(busy = false) },
    merges = alerts.map { (item, merge) -> ShownMerge(item.id, merge, item.target) },
    statusLoaded = page.status != null,
    run = page.status?.run,
    nextPass = page.status?.let { status -> status.run?.let { nextPassLine(status, it, working) } },
    passesToday = page.status?.let(::passesTodayLine),
    model = page.status?.model,
    loadError = page.loadError,
    actionErrors = page.actionErrors,
    workspaceNames = page.workspaceNames,
)

/** The same for the work streams, which sit under the cards and the calls approved on their own. */
data class StreamsShown(
    val cards: CardsShown,
    val approvals: List<HeadsDownQuestion>,
    val streams: List<WorkStream>,
    /** The streams with a "Not before" line, which goes away as time passes. */
    val snoozed: Set<String>,
    /** The streams whose comment box is open. */
    val commenting: Set<String>,
)

fun streamsShown(cards: CardsShown, page: HeadsDownPage, now: Instant = Instant.now()): StreamsShown {
    val streams = page.streams.orEmpty()
    return StreamsShown(
        cards = cards,
        approvals = page.autoApprovals,
        streams = streams,
        snoozed = streams.filter { isSnoozed(it, now) }.map { it.id }.toSet(),
        commenting = streams.map { it.id }.filter { ActionKey.comment(it) in page.drafts }.toSet(),
    )
}

/** Asked before marking a PR safe to ship at [sha]. */
fun safeToShipQuestion(ship: WorkStreamShip, sha: String): String =
    "Mark ${ship.repo}#${ship.number} safe to ship at ${sha.take(7)}?\n\nLets heads-down mode merge this commit and tell its workspace's session to deploy it, without asking. A deploy through an MCP tool can still ask."

private val CommitHash = Regex("[0-9a-fA-F]+")
private val AzurePr = Regex("/pullrequest/\\d+$")

/** The commit's page on the PR. Null when [sha] isn't a commit's hash. */
fun prCommitUrl(ship: WorkStreamShip, sha: String): String? = when {
    !CommitHash.matches(sha) -> null
    // Azure DevOps shows a commit under its repo, not under the PR.
    AzurePr.containsMatchIn(ship.url) -> "${ship.url.replace(AzurePr, "/commit")}/$sha"
    else -> "${ship.url}/commits/$sha"
}
