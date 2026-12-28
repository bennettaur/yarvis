package dev.yarvis.android.ui.factory

import dev.yarvis.android.api.FactoryRequest
import dev.yarvis.android.api.FactoryRun
import dev.yarvis.android.api.Repo

// The wording and rules of the requests waiting on the user, as the web has
// them (`src/components/factory/FactoryRequests.tsx`).

private const val APPROVE = "Approve"

/** The options that end a run, or one ticket of a run with several. */
private val ENDING_OPTIONS = setOf("Fail the run", "Stop the run", "Leave the PR to me")

const val ENDS_ONE_TICKET =
    "Ending it here ends only this ticket. The run's other tickets carry on, unless they build on it."

const val NEEDS_SIGNATURE =
    "This repo's factory PRs are approved with a security key. Security keys work in a browser, not in this app. " +
        "Open Yarvis in your browser to approve it."

const val REQUEST_GONE = "That request was already answered or withdrawn, so nothing was sent."
const val REQUEST_CHANGED = "That request changed after it was shown here, so nothing was sent. Read it again before you answer."

/** A request as its card showed it when the user answered, with the PR commit the card named. */
data class ShownRequest(val request: FactoryRequest, val commit: String? = null)

/** [request] with the commit its card names, read from its [run] when that is loaded. */
fun shownRequest(request: FactoryRequest, run: FactoryRun?) = ShownRequest(request, commitToApprove(request, run))

/**
 * Changes whenever something that can move a page's answer buttons does: a
 * request coming, going or changing (the server can add to an open one's
 * body), an error above the list, or a message on a card.
 */
fun armingKey(shown: List<ShownRequest>, pageErrors: List<String>, inputs: Map<String, RequestInput>): String {
    val messages = shown.map { inputs[it.request.id] }.map { it?.error to (it?.needsSignature == true) }
    return listOf(shown, pageErrors, messages).joinToString("\n")
}

/** [armingKey] for a run's page. The run's own rows sit above its cards, so any change to it may move them. */
fun runPageArmingKey(shown: List<ShownRequest>, pageErrors: List<String>, inputs: Map<String, RequestInput>, run: FactoryRun?): Any =
    armingKey(shown, pageErrors, inputs) to run

/** Whether a card's button for [choice], or its own-words Send when that is null, takes a tap. [armed] is false just after the page moved. */
fun takesTap(request: FactoryRequest, choice: String?, input: RequestInput, armed: Boolean): Boolean =
    armed && !input.busy && canSend(request, choice, input.text)

fun isQuestion(request: FactoryRequest): Boolean = request.kind == "question"

/** Whether it is gate A or B, where the user approves what the planner wrote. */
private fun isPlanGate(request: FactoryRequest): Boolean = request.purpose == "gate" || request.purpose == "gate_b"

/**
 * Whether [current] still asks what the user read in [shown]. How many tickets
 * it holds up drops as others finish, and doesn't change what is asked.
 */
fun asksTheSame(shown: FactoryRequest, current: FactoryRequest): Boolean = shown == current.copy(holdsUp = shown.holdsUp)

/**
 * Whether the server refuses [option] without the user's own words. It goes by
 * the app's purpose for the request, since a session's question may offer a
 * button of any name.
 */
fun needsText(request: FactoryRequest, option: String): Boolean = when (request.purpose) {
    "gate", "gate_b" -> option == "Send back"
    "vague_refine" -> option == "Answer and refine again"
    "pr_review_unresolved" -> option == "Fix again"
    else -> false
}

/** Whether [choice] and [text] make an answer the server takes. Only a question can go without a choice. */
fun canSend(request: FactoryRequest, choice: String?, text: String): Boolean = when {
    choice == null -> isQuestion(request) && text.isNotBlank()
    request.options.none { it.label == choice } -> false
    else -> !needsText(request, choice) || text.isNotBlank()
}

/** Whose words the request's notes are. */
fun notesSpeaker(request: FactoryRequest): String? = when (request.purpose) {
    "gate", "gate_b", "vague_refine", "review_failed" -> "The criteria checker says:"
    "gate_c" -> "The final check says:"
    "pr_review_unresolved", "pr_review_failed" -> "The PR reviewer says:"
    else -> null
}

/** Who wrote the body. The title is always the app's. */
fun bodyLabel(request: FactoryRequest): String? {
    val speaker = when (request.bodySource) {
        "builder" -> "The builder"
        "planner" -> "The planner"
        else -> return null
    }
    return when {
        isQuestion(request) -> "$speaker asks:"
        isPlanGate(request) -> "$speaker wrote:"
        else -> "$speaker says:"
    }
}

fun notePlaceholder(request: FactoryRequest): String = when (request.purpose) {
    "question" -> "Write your own answer"
    "gate", "gate_b" -> "What the planner should change (needed to send back)"
    "gate_c" -> "Optional note, sent to whoever builds a fix"
    "vague_refine" -> "What the ticket is missing (needed to refine again)"
    "pr_review_unresolved" -> "What the builder should fix (needed to fix again)"
    else -> "Optional note, sent with your choice"
}

/** The ending options speak of the run, so with several tickets the card says what else they leave alone. */
fun endsOneTicket(request: FactoryRequest): Boolean =
    request.ticketId != null && request.runTickets > 1 && request.options.any { it.label in ENDING_OPTIONS }

/** Whether [choice] approves the PR the factory's bot opened, which merges it once CI passes. */
fun approvesPr(request: FactoryRequest, choice: String?): Boolean = request.purpose == "approve_pr" && choice == APPROVE

/** Whether the request's repo takes an approval only with a security key's signature. */
fun needsSignature(request: FactoryRequest, repos: List<Repo>): Boolean = repos.any {
    it.requireSignedApproval && it.owner.equals(request.repoOwner, ignoreCase = true) && it.repo.equals(request.repoName, ignoreCase = true)
}

/** The PR commit an approval request is about, which its card names. Null for any other request. */
fun commitToApprove(request: FactoryRequest, run: FactoryRun?): String? {
    if (request.purpose != "approve_pr" || run == null) return null
    val ticket = run.tickets.find { it.id == request.ticketId }
    // The run's own PR is its first ticket's.
    return if (ticket != null) ticket.shippedHeadSha else run.shippedHeadSha
}

fun reviewedAt(sha: String): String = "Reviewed at ${sha.take(7)}"

const val COMMIT_UNKNOWN = "This card doesn't show which commit it approves yet, so nothing was sent. Reload and try again."

/** Going through the open requests one at a time: the one on screen, and those passed over. */
data class RequestWalk(val current: String, val skipped: Set<String> = emptySet()) {
    fun skip(requests: List<FactoryRequest>): RequestWalk? = walkThrough(requests, skipped + current)

    /**
     * The walk after a re-read. It stays on its request while that is open, so
     * another coming first doesn't swap it out while the user is answering.
     */
    fun after(requests: List<FactoryRequest>): RequestWalk? =
        if (requests.any { it.id == current }) this else walkThrough(requests, skipped)
}

/** A walk on the first request not in [skipped]. Null when none is left, which brings the whole list back. */
fun walkThrough(requests: List<FactoryRequest>, skipped: Set<String> = emptySet()): RequestWalk? =
    requests.firstOrNull { it.id !in skipped }?.let { RequestWalk(it.id, skipped) }
