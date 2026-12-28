package dev.yarvis.android.api

import kotlinx.coroutines.flow.Flow
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.JsonElement

// Heads-down mode (server /api/heads-down) and the work streams it pushes
// (/api/work-streams). src/lib/headsDown.ts describes the same rows for the web.

/** The controls that take no input, by the route each one posts to. */
enum class HeadsDownControl(val path: String) {
    Stop("stop"),
    Pause("pause"),
    Resume("resume"),

    /** Runs a pass now. The server refuses it when no pass could start. */
    Wake("wake"),

    /** Drops open work streams, messages and questions. The server refuses it while a run is going and not paused. */
    Clear("clear"),
}

interface HeadsDownApi {
    suspend fun headsDownStatus(): HeadsDownStatus

    /** A null [stopAt] keeps the stop time of a run already going. */
    suspend fun startHeadsDown(focus: String, stopAt: String?)
    suspend fun controlHeadsDown(control: HeadsDownControl)

    /** Sets when the run stops on its own, as an ISO timestamp, or clears it with null. */
    suspend fun setHeadsDownStopAt(stopAt: String?)

    /** Live updates. Forward-only: after a drop, reload the lists. */
    fun headsDownStream(): Flow<HeadsDownStreamEvent>

    suspend fun headsDownQuestions(): List<HeadsDownQuestion>

    /** Calls the decision model approved on the user's behalf, newest first. */
    suspend fun headsDownAutoApprovals(): List<HeadsDownQuestion>
    suspend fun answerHeadsDown(id: String, answer: HeadsDownAnswer)
    suspend fun dismissHeadsDown(id: String)

    suspend fun workStreams(): List<WorkStream>
    suspend fun setWorkStreamStatus(id: String, status: String)
    suspend fun setWorkStreamPaused(id: String, paused: Boolean)

    /** The head commit GitHub shows for a ship stream's PR now, to show before marking it. */
    suspend fun safeToShipHead(id: String): String

    /** Marks a ship stream's PR safe to ship at [headSha]. The server refuses it when the PR has a newer commit. */
    suspend fun markSafeToShip(id: String, headSha: String)
    suspend fun unmarkSafeToShip(id: String)

    suspend fun headsDownPasses(): List<HeadsDownPass>
    suspend fun headsDownPassMessages(passId: String): List<PassMessage>

    /** How the mode has done over the last few weeks. */
    suspend fun headsDownScorecard(): Scorecard
    suspend fun headsDownConversation(): HeadsDownConversation

    suspend fun headsDownMessages(): List<HeadsDownMessage>

    /** A message for the next pass, or a comment on one work stream when [streamId] is set. */
    suspend fun sendHeadsDownMessage(body: String, streamId: String? = null)

    /** The server refuses it once a pass has read the comment. */
    suspend fun deleteHeadsDownMessage(id: String)

    suspend fun headsDownRoutines(): HeadsDownRoutines
    suspend fun reloadHeadsDownRoutines(): HeadsDownRoutines
    suspend fun createHeadsDownRoutine(routine: NewHeadsDownRoutine): HeadsDownRoutines
    suspend fun setHeadsDownRoutineEnabled(name: String, enabled: Boolean): HeadsDownRoutines
    suspend fun deleteHeadsDownRoutine(name: String): HeadsDownRoutines

    suspend fun reviewStream(): ReviewStream

    suspend fun headsDownConfig(): HeadsDownConfig

    /** [sendAlwaysOn] false keeps the server's always-on switch as it is. */
    suspend fun saveHeadsDownConfig(config: HeadsDownConfig, sendAlwaysOn: Boolean): HeadsDownConfig

    /** The MCP tools heads-down mode may call without asking. */
    suspend fun headsDownAllowedTools(): List<AllowedTool>
    suspend fun stopAllowingHeadsDownTool(id: String)

    suspend fun keepAwakeConfig(): KeepAwakeConfig
    suspend fun saveKeepAwakeConfig(config: KeepAwakeConfig): KeepAwakeConfig
}

@Serializable
data class HeadsDownRun(
    val id: String,
    val focus: String? = null,
    /** "active" or "stopped". */
    val status: String,
    val startedAt: String,
    /** Set while the user has paused it: no passes run until they resume. */
    val pausedAt: String? = null,
    val stopAt: String? = null,
)

/** The model passes run on. [source] is "saved" for the one in settings, or "default" for the default chat model. */
@Serializable
data class HeadsDownPassModel(val provider: String, val model: String, val source: String)

@Serializable
data class HeadsDownStatus(
    val run: HeadsDownRun? = null,
    /** This run's last finished pass. */
    val lastPass: HeadsDownPass? = null,
    val nextPassAt: String? = null,
    /** Passes started since the server's local midnight, in any run. */
    val passesToday: Int = 0,
    /** What those passes used. Null when nothing was recorded. */
    val usageToday: TokenUsage? = null,
    val maxPassesPerDay: Int? = null,
    /** Null when no model is usable. */
    val model: HeadsDownPassModel? = null,
)

/** A call that failed, or with [noResult] one whose result never came back. */
@Serializable
data class FailedCall(
    val name: String? = null,
    val server: String? = null,
    val error: String? = null,
    val noResult: Boolean = false,
)

/** [callCount], [failedCalls] and [usage] are only on the pass list. */
@Serializable
data class HeadsDownPass(
    val id: String,
    val startedAt: String,
    val finishedAt: String? = null,
    val notes: String? = null,
    val sleepMinutes: Int? = null,
    val sleepReason: String? = null,
    val error: String? = null,
    val callCount: Int = 0,
    val failedCalls: List<FailedCall> = emptyList(),
    /** Null when nothing was recorded. */
    val usage: TokenUsage? = null,
)

/** What model calls used. Shown for information only: nothing acts on it. */
@Serializable
data class TokenUsage(
    /** Includes [cacheReadTokens]. */
    val inputTokens: Long,
    val outputTokens: Long,
    val cacheReadTokens: Long = 0,
    /** An estimate from list prices. Null when a model has no price in Yarvis. */
    val costUsd: Double? = null,
    val models: List<String> = emptyList(),
    val steps: Int = 0,
    /** The slowest turn's. Null when no turn got an answer. */
    val firstTokenMs: Long? = null,
    /** The most on any one step. */
    val toolsOffered: Int = 0,
)

/** One week of heads-down mode. */
@Serializable
data class WeekScore(
    /** The week's Monday where the server is, as YYYY-MM-DD. */
    val start: String,
    val passes: Int = 0,
    val failedPasses: Int = 0,
    /** Passes that ran to their end and changed nothing. */
    val idlePasses: Int = 0,
    val calls: Int = 0,
    val invalidCalls: Int = 0,
    val questions: Int = 0,
    val repeatQuestions: Int = 0,
    val answers: Int = 0,
    val medianAnswerSeconds: Double? = null,
    /** The decision model's verdicts on calls that asked the user: approve, or with [modelAsked] leave it to them. */
    val modelApproved: Int = 0,
    val modelAsked: Int = 0,
    /** Of the calls it approved, those the user has answered, and those they denied. */
    val modelApprovedAnswered: Int = 0,
    val modelApprovedDenied: Int = 0,
    val streamsClosed: Int = 0,
    /** Null when it isn't known for every pass of the week. */
    val tokens: Long? = null,
)

@Serializable
data class WeekOfAnswers(val answered: Int, val denied: Int)

/** The user's answers to one tool's approvals, one entry per week. */
@Serializable
data class ToolDenials(val tool: String, val weeks: List<WeekOfAnswers>)

@Serializable
data class Scorecard(
    /** Oldest first; the last is the week so far. */
    val weeks: List<WeekScore>,
    /** Most denied first. */
    val tools: List<ToolDenials> = emptyList(),
)

/** A pass's transcript row. The first is the prompt it started from; the "assistant" ones are what it did and said. */
@Serializable
data class PassMessage(
    val id: String,
    val role: String,
    val content: String,
    val toolCalls: List<ToolActivity>? = null,
)

@Serializable
internal data class PassDetail(val messages: List<PassMessage>)

@Serializable
data class HeadsDownMessage(
    val id: String,
    val body: String,
    val createdAt: String,
    /** When a pass read it. */
    val seenAt: String? = null,
)

/** One row of the conversation. [type] says which of the other fields is set. */
@Serializable
data class ConversationEntry(
    /** "user-message", "yarvis-message", "question" or "pass-end". */
    val type: String,
    val message: ConversationMessage? = null,
    val question: HeadsDownQuestion? = null,
    val pass: HeadsDownPass? = null,
)

/** Something the user said ([body], [seenAt], [streamTitle]) or Yarvis did in a pass (the rest). */
@Serializable
data class ConversationMessage(
    val id: String,
    val createdAt: String,
    val body: String? = null,
    val seenAt: String? = null,
    val streamTitle: String? = null,
    val passId: String? = null,
    /** Empty when the pass only called tools. */
    val content: String? = null,
    val callCount: Int = 0,
    val failedCallCount: Int = 0,
    val noResultCallCount: Int = 0,
)

@Serializable
data class HeadsDownConversation(
    /** The run going now, or the last one. Null before the first run. */
    val run: HeadsDownRun? = null,
    /** Oldest first. */
    val entries: List<ConversationEntry> = emptyList(),
    /** The run has more passes than are listed, so its start is left out. */
    val truncated: Boolean = false,
)

/** What a stream points at. Which fields are set depends on [kind]. */
@Serializable
data class WorkStreamLinkRef(
    /** "ticket", "workspace", "pr", "message" or "review-request". */
    val kind: String,
    val key: String? = null,
    val url: String? = null,
    val workspaceId: String? = null,
    val conversation: String? = null,
    val sentAt: String? = null,
)

@Serializable
data class WorkStreamLink(
    val id: String,
    val ref: WorkStreamLinkRef,
    val title: String? = null,
    val state: String? = null,
)

/** [status] is "done", "skipped" or "failed". */
@Serializable
data class ShipStageResult(val status: String)

@Serializable
data class ShipLogEntry(val stage: String, val text: String)

/** The last review check before the merge, for one head commit. [result] is "met" or "overridden". */
@Serializable
data class ShipReviewGate(val result: String, val headSha: String, val note: String = "")

/** The user's go-ahead to ship the PR at this head commit; a push ends it. */
@Serializable
data class SafeToShip(val headSha: String)

@Serializable
data class WorkStreamShip(
    val repo: String,
    val number: Int,
    val url: String,
    val stage: String,
    val stages: Map<String, ShipStageResult> = emptyMap(),
    val monitorUntil: String? = null,
    val log: List<ShipLogEntry> = emptyList(),
    val reviewGate: ShipReviewGate? = null,
    val safeToShip: SafeToShip? = null,
)

/** One thread of work heads-down mode pushes, or with [kind] "watch" a condition it checks for the user. */
@Serializable
data class WorkStream(
    val id: String,
    val kind: String = "work",
    val title: String,
    /** "active", "waiting-on-user", "waiting-on-others", "done" or "dropped". */
    val status: String,
    val priority: String,
    val nextAction: String? = null,
    val waitingOn: String? = null,
    val wakeAt: String? = null,
    /** Set while the user has paused it: heads-down mode leaves it alone. */
    val pausedAt: String? = null,
    val watchCondition: String? = null,
    val watchEveryMinutes: Int? = null,
    val expiresAt: String? = null,
    val createdAt: String = "",
    /** Set when the stream ships one PR. */
    val ship: WorkStreamShip? = null,
    val links: List<WorkStreamLink> = emptyList(),
    /** What the user said about it, newest first. */
    val comments: List<HeadsDownMessage> = emptyList(),
)

/** A recurring or one-off job a pass takes on beside the work streams, read from a markdown file. */
@Serializable
data class HeadsDownRoutine(
    val name: String,
    val description: String,
    val everyMinutes: Int = 0,
    val workingHoursOnly: Boolean = false,
    /** What it does during night shift: "run", "slow" or "skip". */
    val nightShift: String = "run",
    val enabled: Boolean,
    /** Whether the file itself turns it on. */
    val enabledByDefault: Boolean = false,
    /** The user's switch for it; null when the file's default decides. */
    val switchedTo: Boolean? = null,
    val once: Boolean = false,
    /** "builtin", or "user" for a file in the user's own folder. */
    val source: String,
    /** The user's file. Null for a shipped routine. */
    val path: String? = null,
    val tools: List<String> = emptyList(),
    /** The file's `config:` settings: a string or a list of strings each. */
    val config: Map<String, JsonElement> = emptyMap(),
    val body: String = "",
    val lastDoneAt: String? = null,
    /** The next pass would be given it, if it started now. */
    val nextPass: Boolean = false,
    /** Due, but more are due than a pass takes. */
    val queued: Boolean = false,
    val dueAt: String? = null,
    /** Why it can't be given to a pass right now: "off", "working-hours", "night-shift" or "retry". */
    val heldBy: String? = null,
)

/** A file that couldn't be read as a routine, with why. */
@Serializable
data class RoutineProblem(val path: String, val message: String)

@Serializable
data class HeadsDownRoutines(
    val routines: List<HeadsDownRoutine>,
    val problems: List<RoutineProblem> = emptyList(),
    /** Where the user's own routine files go. */
    val userDir: String = "",
    /** 0 turns every routine off. */
    val maxRoutinesPerPass: Int,
)

/** [every] is required unless [once] is set. Fields left null keep the file's defaults. */
@Serializable
data class NewHeadsDownRoutine(
    val name: String,
    val description: String,
    val every: String? = null,
    val once: Boolean? = null,
    val workingHours: Boolean? = null,
    val nightShift: String? = null,
    val tools: List<String>? = null,
    val body: String,
)

@Serializable
data class ReviewSlot(
    val pr: String,
    /** "queued", "verifying", "ready" or "needs-go-ahead". */
    val state: String,
    val risk: String? = null,
)

@Serializable
data class ReviewBacklogItem(val pr: String, val backloggedAt: String? = null)

/** Review prep's stream of PRs for the user to review (server /api/review-prep/stream). */
@Serializable
data class ReviewStream(
    /** How many PRs may be prepared at once. A stack can take more. */
    val maxReady: Int,
    val slots: List<ReviewSlot> = emptyList(),
    /** Oldest first, which is the order they start in. */
    val backlog: List<ReviewBacklogItem> = emptyList(),
)

/** [days] run from 0 for Sunday to 6; [start] and [end] are "HH:MM". */
@Serializable
data class WorkingHours(val days: List<Int>, val start: String, val end: String)

@Serializable
data class NightShift(val start: String, val end: String)

@Serializable
data class HeadsDownConfig(
    val minSleepMinutes: Int,
    val maxSleepMinutes: Int,
    val idleSleepMinutes: Int,
    /** Null when any time is fine. */
    val workingHours: WorkingHours? = null,
    val userAwayAfterMinutes: Int,
    val passTimeoutMinutes: Int,
    val provider: String? = null,
    val model: String? = null,
    val guidance: String? = null,
    val maxRoutinesPerPass: Int,
    val shipMonitorWindowMinutes: Int,
    val shipCheckEveryMinutes: Int,
    val alwaysOn: Boolean,
    val nightShift: NightShift? = null,
    val nightShiftMinSleepMinutes: Int,
    /** Null for no limit. */
    val maxPassesPerDay: Int? = null,
)

/** [id] is the tool's registry id, `mcp:<server>:<tool>`. */
@Serializable
data class AllowedTool(val id: String, val name: String)

/** How the server keeps its Mac awake (server /api/keep-awake/config). */
@Serializable
data class KeepAwakeConfig(val keepDisplayOn: Boolean, val duringHeadsDown: Boolean)

/** One frame of the page's stream. [event] is a chat event from the pass in flight. */
@Serializable
data class HeadsDownStreamEvent(
    /** "pass-started", "pass-event", "pass-retrying", "pass-finished", "changed" or "ping". */
    val type: String,
    val passId: String? = null,
    val event: ChatEvent? = null,
)
