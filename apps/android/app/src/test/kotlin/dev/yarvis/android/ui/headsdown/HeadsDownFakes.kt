package dev.yarvis.android.ui.headsdown

import dev.yarvis.android.api.AllowedTool
import dev.yarvis.android.api.HeadsDownAnswer
import dev.yarvis.android.api.HeadsDownApi
import dev.yarvis.android.api.HeadsDownConfig
import dev.yarvis.android.api.HeadsDownControl
import dev.yarvis.android.api.HeadsDownConversation
import dev.yarvis.android.api.HeadsDownMessage
import dev.yarvis.android.api.HeadsDownPass
import dev.yarvis.android.api.HeadsDownQuestion
import dev.yarvis.android.api.HeadsDownRoutine
import dev.yarvis.android.api.HeadsDownRoutines
import dev.yarvis.android.api.HeadsDownRun
import dev.yarvis.android.api.HeadsDownStatus
import dev.yarvis.android.api.HeadsDownStreamEvent
import dev.yarvis.android.api.KeepAwakeConfig
import dev.yarvis.android.api.McpServer
import dev.yarvis.android.api.McpToolsApi
import dev.yarvis.android.api.NewHeadsDownRoutine
import dev.yarvis.android.api.PassMessage
import dev.yarvis.android.api.RatedTool
import dev.yarvis.android.api.ReviewStream
import dev.yarvis.android.api.Scorecard
import dev.yarvis.android.api.SeenTool
import dev.yarvis.android.api.WorkStream
import dev.yarvis.android.api.WorkStreamShip
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.consumeAsFlow

fun run(pausedAt: String? = null, stopAt: String? = null) =
    HeadsDownRun("r1", status = "active", startedAt = "2026-12-20T10:00:00.000Z", pausedAt = pausedAt, stopAt = stopAt)

fun question(id: String, kind: String = "question", action: String? = null, status: String = "open", choice: String? = null, answer: String? = null) =
    HeadsDownQuestion(id, kind, "Question $id", action = action, status = status, choice = choice, answer = answer, createdAt = "")

/** An approval of an MCP tool's call, which the user could always allow. */
fun toolApproval(id: String) = question(id, kind = "approval", action = "mcp:slack:send").copy(toolHash = "h1")

fun pass(id: String, finishedAt: String? = "2026-12-20T11:00:00.000Z") = HeadsDownPass(id, "2026-12-20T10:30:00.000Z", finishedAt)

fun stream(id: String) = WorkStream(id, title = "Stream $id", status = "active", priority = "p1")

fun shipOf(repo: String, number: Int) = WorkStreamShip(repo, number, "https://github.com/$repo/pull/$number", stage = "ci")

fun routine(name: String, enabled: Boolean = true) =
    HeadsDownRoutine(name, "Does $name", everyMinutes = 180, enabled = enabled, source = "builtin")

fun config(alwaysOn: Boolean = false) = HeadsDownConfig(
    minSleepMinutes = 5, maxSleepMinutes = 60, idleSleepMinutes = 30, userAwayAfterMinutes = 15, passTimeoutMinutes = 30,
    maxRoutinesPerPass = 2, shipMonitorWindowMinutes = 60, shipCheckEveryMinutes = 15, alwaysOn = alwaysOn, nightShiftMinSleepMinutes = 60,
)

/** Records every change in [calls], in order, as `name:args`. */
class FakeHeadsDownApi : HeadsDownApi, McpToolsApi {
    val calls = mutableListOf<String>()

    /** Thrown by every change until cleared. */
    var actionError: Exception? = null

    /** Thrown when a question is answered, and by nothing else. */
    var answerError: Exception? = null

    /** Thrown when a tool is allowed, for a second step that fails alone. */
    var allowToolError: Exception? = null

    /** The tool changed since the user was asked, so allowing it allows nothing. */
    var toolChanged = false

    /** The MCP tools the server lists, by id. */
    var ratedTools = mapOf("mcp:slack:send" to RatedTool("h1", suggestedRisk = "write"))

    /** While set, changes wait on it before they answer. */
    var actionGate: CompletableDeferred<Unit>? = null

    /** While set, reading a tool's rating waits on it. */
    var ratingGate: CompletableDeferred<Unit>? = null

    /** While set, the status read waits on it. */
    var statusGate: CompletableDeferred<Unit>? = null

    /** While set, the routines read waits on it, after it has taken its answer. */
    var routinesGate: CompletableDeferred<Unit>? = null
    var statusLoads = 0

    var status = HeadsDownStatus(run = run())
    var questions = listOf<HeadsDownQuestion>()
    var streams = listOf<WorkStream>()
    var autoApprovals = listOf<HeadsDownQuestion>()

    /** The head commit of every stream's PR. */
    var head = "abc1234def"
    var passes = listOf<HeadsDownPass>()
    var sent = listOf<HeadsDownMessage>()
    var routines = HeadsDownRoutines(emptyList(), maxRoutinesPerPass = 2)
    var conversation = HeadsDownConversation()
    var conversationLoads = 0
    var scorecard = Scorecard(emptyList())
    var transcript = listOf<PassMessage>()
    var readError: Exception? = null
    var sideError: Exception? = null
    var transcriptError: Exception? = null
    var config = config()
    var configGate: CompletableDeferred<Unit>? = null
    var tools = listOf<AllowedTool>()
    var keepAwake = KeepAwakeConfig(keepDisplayOn = false, duringHeadsDown = true)

    /** One channel per connection, in order. Closing one drops that connection. */
    val connections = mutableListOf<Channel<HeadsDownStreamEvent>>()

    private suspend fun change(call: String) {
        actionGate?.await()
        actionError?.let { throw it }
        calls += call
    }

    private fun <T> read(value: T): T {
        readError?.let { throw it }
        return value
    }

    private fun <T> side(value: T): T {
        sideError?.let { throw it }
        return value
    }

    override suspend fun headsDownStatus(): HeadsDownStatus {
        statusLoads++
        val value = status
        statusGate?.await()
        return read(value)
    }
    override suspend fun startHeadsDown(focus: String, stopAt: String?) = change("start:$focus:$stopAt")
    override suspend fun controlHeadsDown(control: HeadsDownControl) = change(control.path)
    override suspend fun setHeadsDownStopAt(stopAt: String?) = change("stop-at:$stopAt")
    override fun headsDownStream(): Flow<HeadsDownStreamEvent> =
        Channel<HeadsDownStreamEvent>(Channel.UNLIMITED).also { connections += it }.consumeAsFlow()
    override suspend fun headsDownQuestions() = read(questions)
    override suspend fun headsDownAutoApprovals() = side(autoApprovals)
    override suspend fun answerHeadsDown(id: String, answer: HeadsDownAnswer) {
        answerError?.let { throw it }
        change("answer:$id:${answer.choice}:${answer.answer}")
    }
    override suspend fun dismissHeadsDown(id: String) = change("dismiss:$id")
    override suspend fun workStreams() = read(streams)
    override suspend fun setWorkStreamStatus(id: String, status: String) = change("stream:$id:$status")
    override suspend fun setWorkStreamPaused(id: String, paused: Boolean) = change("stream:$id:paused=$paused")
    override suspend fun safeToShipHead(id: String): String {
        change("stream:$id:head")
        return head
    }
    override suspend fun markSafeToShip(id: String, headSha: String) = change("stream:$id:safe=$headSha")
    override suspend fun unmarkSafeToShip(id: String) = change("stream:$id:unmark")
    override suspend fun headsDownPasses() = read(passes)
    override suspend fun headsDownPassMessages(passId: String): List<PassMessage> {
        transcriptError?.let { throw it }
        return transcript
    }
    override suspend fun headsDownScorecard() = side(scorecard)
    override suspend fun headsDownConversation(): HeadsDownConversation {
        conversationLoads++
        return side(conversation)
    }
    override suspend fun headsDownMessages() = read(sent)
    override suspend fun sendHeadsDownMessage(body: String, streamId: String?) = change("send:$body:$streamId")
    override suspend fun deleteHeadsDownMessage(id: String) = change("delete-message:$id")
    override suspend fun headsDownRoutines(): HeadsDownRoutines {
        val value = routines
        routinesGate?.await()
        return side(value)
    }
    override suspend fun reloadHeadsDownRoutines(): HeadsDownRoutines {
        change("reload-routines")
        return routines
    }
    override suspend fun createHeadsDownRoutine(routine: NewHeadsDownRoutine): HeadsDownRoutines {
        change("create-routine:${routine.name}")
        return routines.copy(routines = routines.routines + routine(routine.name)).also { routines = it }
    }
    override suspend fun setHeadsDownRoutineEnabled(name: String, enabled: Boolean): HeadsDownRoutines {
        change("routine:$name:$enabled")
        return routines.copy(routines = routines.routines.map { if (it.name == name) it.copy(enabled = enabled) else it }).also { routines = it }
    }
    override suspend fun deleteHeadsDownRoutine(name: String): HeadsDownRoutines {
        change("delete-routine:$name")
        return routines.copy(routines = routines.routines.filterNot { it.name == name }).also { routines = it }
    }
    override suspend fun reviewStream(): ReviewStream = side(ReviewStream(maxReady = 2))
    override suspend fun headsDownConfig(): HeadsDownConfig {
        val value = config
        configGate?.await()
        return read(value)
    }
    override suspend fun saveHeadsDownConfig(config: HeadsDownConfig, sendAlwaysOn: Boolean): HeadsDownConfig {
        change("save:alwaysOn=${if (sendAlwaysOn) config.alwaysOn else "kept"}")
        return (if (sendAlwaysOn) config else config.copy(alwaysOn = this.config.alwaysOn)).also { this.config = it }
    }
    override suspend fun headsDownAllowedTools() = side(tools)
    override suspend fun stopAllowingHeadsDownTool(id: String) {
        change("stop-allowing:$id")
        tools = tools.filterNot { it.id == id }
    }
    override suspend fun mcpTool(id: String): RatedTool? {
        ratingGate?.await()
        return side(ratedTools[id])
    }
    override suspend fun allowTool(tool: SeenTool, chat: Boolean, headsDown: Boolean): Boolean {
        allowToolError?.let { throw it }
        val places = listOfNotNull("chat".takeIf { chat }, "heads-down".takeIf { headsDown }).joinToString("+")
        change("allow:${tool.id}@${tool.contentHash}:$places")
        return !toolChanged
    }
    override suspend fun rateTool(tool: SeenTool, suggestedRisk: String?, risk: String): Boolean {
        change("rate:${tool.id}@${tool.contentHash}:$suggestedRisk->$risk")
        if (!toolChanged) ratedTools = ratedTools + (tool.id to ratedTools.getValue(tool.id).copy(confirmedRisk = risk))
        return !toolChanged
    }
    override suspend fun trustMcpServer(server: McpServer, trusted: Boolean) {
        change("trust:${server.id}@${server.endpointHash}:$trusted")
        ratedTools = ratedTools.mapValues { (_, tool) -> if (tool.server?.id == server.id) tool.copy(server = server.copy(trusted = trusted)) else tool }
    }
    override suspend fun keepAwakeConfig() = side(keepAwake)
    override suspend fun saveKeepAwakeConfig(config: KeepAwakeConfig): KeepAwakeConfig {
        change("keep-awake:${config.keepDisplayOn}:${config.duringHeadsDown}")
        return config.also { keepAwake = it }
    }
}
