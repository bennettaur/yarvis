package dev.yarvis.android.api

import kotlin.time.Duration
import kotlin.time.Duration.Companion.seconds
import kotlin.time.toJavaDuration
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.mapNotNull
import kotlinx.coroutines.withContext
import kotlinx.serialization.DeserializationStrategy
import kotlinx.serialization.Serializable
import kotlinx.serialization.SerializationStrategy
import kotlinx.serialization.builtins.ListSerializer
import kotlinx.serialization.builtins.serializer
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.put
import okhttp3.Dispatcher
import okhttp3.HttpUrl
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody
import okhttp3.RequestBody.Companion.toRequestBody

/** Asks the user for a code from their authenticator app, or null if they cancel. */
fun interface CodePrompt {
    suspend fun requestCode(): String?
}

/** Sign-in routes. They need no token. */
class AuthClient(private val baseUrl: HttpUrl, private val http: OkHttpClient) {
    suspend fun status(): AuthStatus = Rest(baseUrl, http, token = null).get("api/auth/status", AuthStatus.serializer())

    suspend fun login(request: LoginRequest): SignedIn =
        Rest(baseUrl, http, token = null).post("api/auth/login", request, LoginRequest.serializer(), SignedIn.serializer())
}

interface ChatApi {
    suspend fun providers(): List<ProviderInfo>
    suspend fun sessions(): List<ChatSession>
    suspend fun createSession(): ChatSession

    /** Deletes a chat for good. One already deleted from another client counts as done. */
    suspend fun deleteSession(sessionId: String)
    suspend fun messages(sessionId: String): List<ChatMessage>

    /** The turn's events. Cancelling the collector stops the turn. */
    fun streamChat(request: ChatRequest): Flow<ChatEvent>
    /** Answers a tool approval from a chat turn. False when the call was no longer waiting. */
    suspend fun answerToolApproval(id: String, approved: Boolean): Boolean
}

interface AttentionApi {
    suspend fun pendingAttention(): List<AttentionItem>

    /** Live item changes. Forward-only: after a drop, reload with [pendingAttention]. */
    fun attentionStream(): Flow<AttentionItem>
    suspend fun setAttentionStatus(id: String, status: String)

    /** Moves every pending item of one workspace or one session at once. Give exactly one of the two. */
    suspend fun clearAttention(workspaceId: String?, sessionKey: String?, status: String)
    suspend fun permissions(sessionKey: String): List<PermissionRequest>

    /** False when the prompt was already settled elsewhere, such as in the terminal. */
    suspend fun decidePermission(id: String, decision: PermissionDecision): Boolean
    suspend fun questionsFor(item: AttentionItem): List<AgentQuestion>
    suspend fun answerQuestion(id: String, answers: List<QuestionAnswer>)
    suspend fun declineQuestion(id: String)
    suspend fun approvals(): List<ServerApproval>
    suspend fun answerApproval(id: String, approve: Boolean, allowForSecs: Int? = null)
}

/**
 * The signed-in API: the server's core routes, and its feature routes behind
 * `/api/sidecar`. Answers that act on the user's behalf go through
 * [withFreshAuth], so a server that wants a recent code gets one and the
 * request is retried once.
 */
class YarvisClient(
    private val baseUrl: HttpUrl,
    private val token: String,
    http: OkHttpClient,
    /** For the SSE streams, terminal sockets and job runs, which can stay quiet for minutes. */
    private val streamHttp: OkHttpClient = http,
    /** For speech calls, which are slow and shouldn't hold up an approval's answer. */
    voiceHttp: OkHttpClient = http,
    private val detectorTimeout: Duration = 10.seconds,
    private val codePrompt: CodePrompt,
) : ChatApi, AttentionApi, WorkspacesApi, PtyApi, TasksApi, ArtifactsApi, HeadsDownApi, AutomationsApi, McpToolsApi, VoiceApi, FactoryApi, ShapingApi {
    private val rest = Rest(baseUrl, http, token)
    private val speech = Rest(baseUrl, voiceHttp, token)

    /** Runs last for minutes and a dispatcher allows only a few calls to one host, so they don't share one with approvals. */
    private val jobRuns = Rest(
        baseUrl,
        streamHttp.newBuilder().dispatcher(Dispatcher().apply { maxRequestsPerHost = maxRequests }).build(),
        token,
    )

    /**
     * Revokes this device on the server, so the token stops working everywhere.
     * Any valid token may revoke itself with no code, so this deliberately skips
     * [withFreshAuth]. A 401, or a 404 when another device revoked it a moment
     * earlier, means the token is already gone, which is the outcome sign-out wants.
     */
    suspend fun revokeSelf() {
        try {
            rest.delete("api/devices/me")
        } catch (e: ApiException) {
            if (e.status != 401 && e.status != 404) throw e
        }
    }

    suspend fun reverify(code: String): Verified =
        rest.post("api/auth/reverify", ReverifyRequest(code), ReverifyRequest.serializer(), Verified.serializer())

    internal suspend fun <T> withFreshAuth(block: suspend () -> T): T {
        try {
            return block()
        } catch (e: ApiException) {
            if (!e.isReauthRequired) throw e
        }
        var attempt = 0
        while (true) {
            val code = codePrompt.requestCode() ?: throw ReauthCancelledException()
            try {
                reverify(code)
                break
            } catch (e: ApiException) {
                // A mistyped or expired code is a 403; let the user try again a few times.
                if (e.status != 403 || ++attempt >= MAX_CODE_ATTEMPTS) throw e
            }
        }
        return block()
    }

    // ---- chat ----

    override suspend fun providers(): List<ProviderInfo> =
        rest.get("$SIDECAR/chat/providers?capability=chat", ListSerializer(ProviderInfo.serializer()))

    override suspend fun sessions(): List<ChatSession> =
        rest.get("$SIDECAR/chat/sessions", ListSerializer(ChatSession.serializer()))

    override suspend fun createSession(): ChatSession =
        rest.post("$SIDECAR/chat/sessions", CreateSession(), CreateSession.serializer(), ChatSession.serializer())

    override suspend fun deleteSession(sessionId: String) {
        try {
            rest.delete("$SIDECAR/chat/sessions/${encode(sessionId)}")
        } catch (e: ApiException) {
            if (e.status != 404) throw e
        }
    }

    override suspend fun messages(sessionId: String): List<ChatMessage> =
        rest.get("$SIDECAR/chat/sessions/${encode(sessionId)}/messages", ListSerializer(ChatMessage.serializer()))

    override fun streamChat(request: ChatRequest): Flow<ChatEvent> {
        val call = streamHttp.newCall(
            rest.request("$SIDECAR/chat")
                .header("Accept", "text/event-stream")
                .post(rest.json(request, ChatRequest.serializer()))
                .build(),
        )
        return sseFlow(call).mapNotNull { runCatching { YarvisJson.decodeFromString(ChatEvent.serializer(), it) }.getOrNull() }
    }

    override suspend fun answerToolApproval(id: String, approved: Boolean): Boolean =
        withFreshAuth {
            rest.post(
                "$SIDECAR/chat/approvals/${encode(id)}",
                ToolApprovalAnswer(approved),
                ToolApprovalAnswer.serializer(),
                ToolApprovalDelivery.serializer(),
            ).delivered
        }

    // ---- attention ----

    override suspend fun pendingAttention(): List<AttentionItem> =
        rest.get("$SIDECAR/attention?status=pending", ListSerializer(AttentionItem.serializer()))

    override fun attentionStream(): Flow<AttentionItem> {
        val call = streamHttp.newCall(rest.request("$SIDECAR/attention/stream").header("Accept", "text/event-stream").build())
        return sseFlow(call).mapNotNull {
            runCatching { YarvisJson.decodeFromString(AttentionStreamEvent.serializer(), it) }.getOrNull()?.item
        }
    }

    override suspend fun setAttentionStatus(id: String, status: String) {
        rest.patch("$SIDECAR/attention/${encode(id)}", AttentionPatch(status), AttentionPatch.serializer())
    }

    override suspend fun clearAttention(workspaceId: String?, sessionKey: String?, status: String) {
        rest.post(
            "$SIDECAR/attention/clear",
            AttentionClear(workspaceId, sessionKey, status),
            AttentionClear.serializer(),
            ListSerializer(AttentionItem.serializer()),
        )
    }

    override suspend fun permissions(sessionKey: String): List<PermissionRequest> = rest.get(
        "$SIDECAR/attention/permissions?sessionKey=${encode(sessionKey)}",
        ListSerializer(PermissionRequest.serializer()),
    )

    override suspend fun decidePermission(id: String, decision: PermissionDecision): Boolean = try {
        withFreshAuth {
            rest.post("$SIDECAR/attention/permissions/${encode(id)}", decision, PermissionDecision.serializer(), Unit.serializer())
        }
        true
    } catch (e: ApiException) {
        // 410: the hook stopped waiting (answered in the terminal, or the session moved on).
        if (e.status == 410) false else throw e
    }

    override suspend fun questionsFor(item: AttentionItem): List<AgentQuestion> {
        // A session's questions coalesce into one item, so a keyed item lists them all.
        val key = item.sessionKey
        if (key != null) {
            return rest.get("$SIDECAR/questions?sessionKey=${encode(key)}", ListSerializer(AgentQuestion.serializer()))
        }
        val id = item.questionId ?: return emptyList()
        val question = rest.get("$SIDECAR/questions/${encode(id)}", AgentQuestion.serializer())
        return if (question.status == "pending") listOf(question) else emptyList()
    }

    override suspend fun answerQuestion(id: String, answers: List<QuestionAnswer>) {
        withFreshAuth {
            rest.post("$SIDECAR/questions/${encode(id)}/answer", AnswerQuestions(answers), AnswerQuestions.serializer(), Unit.serializer())
        }
    }

    override suspend fun declineQuestion(id: String) {
        withFreshAuth { rest.postEmpty("$SIDECAR/questions/${encode(id)}/decline") }
    }

    override suspend fun approvals(): List<ServerApproval> =
        rest.get("api/approvals", ListSerializer(ServerApproval.serializer()))

    override suspend fun answerApproval(id: String, approve: Boolean, allowForSecs: Int?) {
        withFreshAuth {
            rest.post("api/approvals/${encode(id)}", ApprovalAnswer(approve, allowForSecs), ApprovalAnswer.serializer(), Unit.serializer())
        }
    }

    // ---- workspaces ----
    // No route here is fresh-only on the server, so none goes through withFreshAuth.

    override suspend fun workspaces(badges: Boolean): List<WorkspaceSummary> = rest.get(
        "$SIDECAR/workspaces${if (badges) "?badges=1" else ""}",
        ListSerializer(WorkspaceSummary.serializer()),
    )

    override suspend fun workspace(id: String, viewing: Boolean): WorkspaceDetail = rest.get(
        "$SIDECAR/workspaces/${encode(id)}${if (viewing) "?viewing=1" else ""}",
        WorkspaceDetail.serializer(),
    )

    override suspend fun teammates(workspaceId: String): Teammates =
        rest.get("$SIDECAR/workspaces/${encode(workspaceId)}/teammates", Teammates.serializer())

    override suspend fun repoFiles(workspaceId: String, workspaceRepoId: String): List<String> =
        rest.get("${workspaceRepoPath(workspaceId, workspaceRepoId)}/files?untracked=1", ListSerializer(String.serializer()))

    override suspend fun repoFile(workspaceId: String, workspaceRepoId: String, path: String): WorktreeFile =
        rest.get("${workspaceRepoPath(workspaceId, workspaceRepoId)}/file?path=${encode(path)}", WorktreeFile.serializer())

    override suspend fun saveRepoFile(
        workspaceId: String,
        workspaceRepoId: String,
        path: String,
        content: String,
        expectedHash: String,
    ): SavedFile = rest.put(
        "${workspaceRepoPath(workspaceId, workspaceRepoId)}/file",
        FileSave(path, content, expectedHash),
        FileSave.serializer(),
        SavedFile.serializer(),
    )

    private fun workspaceRepoPath(workspaceId: String, workspaceRepoId: String) =
        "$SIDECAR/workspaces/${encode(workspaceId)}/repos/${encode(workspaceRepoId)}"

    override suspend fun createWorkspace(new: NewWorkspace): WorkspaceSummary {
        // The server wants a task id to be a uuid, so a blank one is a 400.
        val body = new.copy(
            existingBranches = new.existingBranches?.filterValues { it.isNotEmpty() }?.takeIf { it.isNotEmpty() },
            taskId = new.taskId?.takeIf { it.isNotEmpty() },
        )
        return rest.post("$SIDECAR/workspaces", body, NewWorkspace.serializer(), WorkspaceSummary.serializer())
    }

    override fun provision(id: String): Flow<ProvisionEvent> {
        val call = streamHttp.newCall(
            rest.request("$SIDECAR/workspaces/${encode(id)}/provision")
                .header("Accept", "text/event-stream")
                .post(ByteArray(0).toRequestBody(null))
                .build(),
        )
        return sseFlow(call).mapNotNull(::decodeProvisionEvent)
    }

    override suspend fun ignoreWorkspaceError(id: String) {
        rest.postEmpty("$SIDECAR/workspaces/${encode(id)}/ignore-error")
    }

    override suspend fun archiveWorkspace(id: String, request: ArchiveRequest) {
        rest.post("$SIDECAR/workspaces/${encode(id)}/archive", request, ArchiveRequest.serializer(), Unit.serializer())
    }

    override suspend fun repos(): List<Repo> = rest.get("$SIDECAR/repos", ListSerializer(Repo.serializer()))

    override suspend fun repoBranches(repoId: String): List<String> =
        rest.get("$SIDECAR/repos/${encode(repoId)}/branches", ListSerializer(String.serializer()))

    override suspend fun openTasks(): List<WorkspaceTask> =
        rest.get("$SIDECAR/tasks?status=open", ListSerializer(WorkspaceTask.serializer()))

    override suspend fun agentConfig(): AgentConfig = core("get_agent_config", AgentConfig.serializer())

    override suspend fun startAgent(workspace: WorkspaceDetail, harness: String?) {
        core(
            "pty_start_claude",
            Unit.serializer(),
            buildJsonObject {
                put("workspaceId", workspace.id)
                put("cwd", workspace.rootPath)
                put("name", workspace.name)
                put("remoteControl", false)
                if (harness != null) put("harness", harness)
            },
        )
    }

    override suspend fun stopAgent(workspaceId: String) {
        rest.postEmpty("$SIDECAR/workspaces/${encode(workspaceId)}/agent/stop")
    }

    // ---- tasks ----

    override suspend fun openUserTasks(owner: TaskOwner): List<UserTask> =
        rest.get("$SIDECAR/tasks?status=open&owner=${ownerParam(owner)}", ListSerializer(UserTask.serializer()))

    override suspend fun doneUserTasks(owner: TaskOwner, limit: Int): List<UserTask> =
        rest.get("$SIDECAR/tasks?status=done&owner=${ownerParam(owner)}&limit=$limit", ListSerializer(UserTask.serializer()))

    override suspend fun createTask(new: NewTask) {
        rest.post("$SIDECAR/tasks", new, NewTask.serializer(), Unit.serializer())
    }

    override suspend fun completeTask(id: String) {
        rest.postEmpty("$SIDECAR/tasks/${encode(id)}/complete")
    }

    override suspend fun reopenTask(id: String) {
        rest.patch("$SIDECAR/tasks/${encode(id)}", TaskStatusPatch("open"), TaskStatusPatch.serializer())
    }

    override suspend fun deleteTask(id: String) {
        rest.delete("$SIDECAR/tasks/${encode(id)}")
    }

    private fun ownerParam(owner: TaskOwner): String = when (owner) {
        TaskOwner.User -> "user"
        TaskOwner.Yarvis -> "yarvis"
    }

    // ---- heads down ----

    override suspend fun headsDownStatus(): HeadsDownStatus = rest.get(HEADS_DOWN, HeadsDownStatus.serializer())

    override suspend fun startHeadsDown(focus: String, stopAt: String?) {
        val body = buildJsonObject {
            put("focus", focus)
            if (stopAt != null) put("stopAt", stopAt)
        }
        rest.post("$HEADS_DOWN/start", body, JsonObject.serializer(), Unit.serializer())
    }

    override suspend fun controlHeadsDown(control: HeadsDownControl) {
        rest.postEmpty("$HEADS_DOWN/${control.path}")
    }

    override suspend fun setHeadsDownStopAt(stopAt: String?) {
        val body = buildJsonObject { put("stopAt", stopAt) }
        rest.put("$HEADS_DOWN/stop-at", body, JsonObject.serializer(), Unit.serializer())
    }

    override fun headsDownStream(): Flow<HeadsDownStreamEvent> {
        val call = streamHttp.newCall(rest.request("$HEADS_DOWN/stream").header("Accept", "text/event-stream").build())
        return sseFlow(call).mapNotNull {
            runCatching { YarvisJson.decodeFromString(HeadsDownStreamEvent.serializer(), it) }.getOrNull()
        }
    }

    override suspend fun headsDownQuestions(): List<HeadsDownQuestion> =
        rest.get("$HEADS_DOWN/questions", ListSerializer(HeadsDownQuestion.serializer()))

    override suspend fun headsDownAutoApprovals(): List<HeadsDownQuestion> =
        rest.get("$HEADS_DOWN/auto-approvals", ListSerializer(HeadsDownQuestion.serializer()))

    override suspend fun answerHeadsDown(id: String, answer: HeadsDownAnswer) {
        withFreshAuth {
            rest.post("$HEADS_DOWN/questions/${encode(id)}/answer", answer, HeadsDownAnswer.serializer(), Unit.serializer())
        }
    }

    override suspend fun dismissHeadsDown(id: String) {
        withFreshAuth { rest.postEmpty("$HEADS_DOWN/questions/${encode(id)}/dismiss") }
    }

    override suspend fun workStreams(): List<WorkStream> =
        rest.get("$SIDECAR/work-streams", ListSerializer(WorkStream.serializer()))

    override suspend fun setWorkStreamStatus(id: String, status: String) {
        rest.patch("$SIDECAR/work-streams/${encode(id)}", buildJsonObject { put("status", status) }, JsonObject.serializer())
    }

    override suspend fun setWorkStreamPaused(id: String, paused: Boolean) {
        rest.patch("$SIDECAR/work-streams/${encode(id)}", buildJsonObject { put("paused", paused) }, JsonObject.serializer())
    }

    override suspend fun safeToShipHead(id: String): String = rest.get(safeToShipPath(id), SafeToShip.serializer()).headSha

    override suspend fun markSafeToShip(id: String, headSha: String) {
        withFreshAuth { rest.post(safeToShipPath(id), SafeToShip(headSha), SafeToShip.serializer(), Unit.serializer()) }
    }

    override suspend fun unmarkSafeToShip(id: String) {
        withFreshAuth { rest.delete(safeToShipPath(id)) }
    }

    private fun safeToShipPath(id: String) = "$SIDECAR/work-streams/${encode(id)}/safe-to-ship"

    override suspend fun headsDownPasses(): List<HeadsDownPass> =
        rest.get("$HEADS_DOWN/passes", ListSerializer(HeadsDownPass.serializer()))

    override suspend fun headsDownPassMessages(passId: String): List<PassMessage> =
        rest.get("$HEADS_DOWN/passes/${encode(passId)}", PassDetail.serializer()).messages

    override suspend fun headsDownScorecard(): Scorecard = rest.get("$HEADS_DOWN/scorecard", Scorecard.serializer())

    override suspend fun headsDownConversation(): HeadsDownConversation =
        rest.get("$HEADS_DOWN/conversation", HeadsDownConversation.serializer())

    override suspend fun headsDownMessages(): List<HeadsDownMessage> =
        rest.get("$HEADS_DOWN/messages", ListSerializer(HeadsDownMessage.serializer()))

    override suspend fun sendHeadsDownMessage(body: String, streamId: String?) {
        val message = buildJsonObject {
            put("body", body)
            if (streamId != null) put("streamId", streamId)
        }
        rest.post("$HEADS_DOWN/messages", message, JsonObject.serializer(), Unit.serializer())
    }

    override suspend fun deleteHeadsDownMessage(id: String) {
        rest.delete("$HEADS_DOWN/messages/${encode(id)}")
    }

    override suspend fun headsDownRoutines(): HeadsDownRoutines =
        rest.get("$HEADS_DOWN/routines", HeadsDownRoutines.serializer())

    override suspend fun reloadHeadsDownRoutines(): HeadsDownRoutines =
        rest.post("$HEADS_DOWN/routines/reload", JsonObject(emptyMap()), JsonObject.serializer(), HeadsDownRoutines.serializer())

    override suspend fun createHeadsDownRoutine(routine: NewHeadsDownRoutine): HeadsDownRoutines =
        rest.post("$HEADS_DOWN/routines", routine, NewHeadsDownRoutine.serializer(), HeadsDownRoutines.serializer())

    override suspend fun setHeadsDownRoutineEnabled(name: String, enabled: Boolean): HeadsDownRoutines = rest.put(
        "$HEADS_DOWN/routines/${encode(name)}/enabled",
        buildJsonObject { put("enabled", enabled) },
        JsonObject.serializer(),
        HeadsDownRoutines.serializer(),
    )

    override suspend fun deleteHeadsDownRoutine(name: String): HeadsDownRoutines =
        rest.delete("$HEADS_DOWN/routines/${encode(name)}", HeadsDownRoutines.serializer())

    // ---- automations ----

    override suspend fun scheduledJobs(): List<ScheduledJobStatus> = rest.get(AGENT_JOBS, ScheduledJobList.serializer()).jobs

    override suspend fun createScheduledJob(job: ScheduledJobInput): ScheduledJob =
        rest.post(AGENT_JOBS, job, ScheduledJobInput.serializer(), SavedJob.serializer()).job

    override suspend fun updateScheduledJob(id: String, job: ScheduledJobInput): ScheduledJob =
        rest.put("$AGENT_JOBS/${encode(id)}", job, ScheduledJobInput.serializer(), SavedJob.serializer()).job

    override suspend fun setScheduledJobEnabled(id: String, enabled: Boolean) = rest.put(
        "$AGENT_JOBS/${encode(id)}/enabled",
        buildJsonObject { put("enabled", enabled) },
        JsonObject.serializer(),
        Unit.serializer(),
    )

    override suspend fun deleteScheduledJob(id: String) = rest.delete("$AGENT_JOBS/${encode(id)}")

    override suspend fun scheduledJobRuns(id: String): List<ScheduledJobRun> =
        rest.get("$AGENT_JOBS/${encode(id)}/runs", ScheduledJobRunList.serializer()).runs

    override suspend fun runScheduledJob(id: String): JobRunOutcome = runJob("$AGENT_JOBS/${encode(id)}/run")

    override suspend fun builtInJobs(): List<BuiltInJob> = rest.get("$SIDECAR/jobs", BuiltInJobList.serializer()).jobs

    override suspend fun runBuiltInJob(name: String): JobRunOutcome = runJob("$SIDECAR/jobs/${encode(name)}/run")

    private suspend fun runJob(path: String): JobRunOutcome = try {
        jobRuns.post(path, JsonObject(emptyMap()), JsonObject.serializer(), JobRunOutcome.serializer())
    } catch (e: ApiException) {
        // How the server says the job is already running.
        if (e.status == 409) JobRunOutcome("busy") else throw e
    }

    override suspend fun jobSpecialists(): List<Specialist> =
        rest.get("$SIDECAR/specialists", SpecialistList.serializer()).specialists.filter { it.enabled && it.kind != "decision" }

    override suspend fun chatTasks(): List<ChatTask> = rest.get("$SIDECAR/scheduled-tasks", ChatTaskList.serializer()).tasks

    override suspend fun cancelChatTask(id: String) = rest.delete("$SIDECAR/scheduled-tasks/${encode(id)}")

    override suspend fun createWatch(title: String, condition: String) {
        val watch = buildJsonObject {
            put("kind", "watch")
            put("title", title)
            put("focus", condition)
            put("priority", "medium")
            put("links", JsonArray(emptyList()))
        }
        rest.post("$SIDECAR/work-streams/quick-task", watch, JsonObject.serializer(), Unit.serializer())
    }

    // ---- the review stream and heads-down settings ----

    override suspend fun reviewStream(): ReviewStream = rest.get("$SIDECAR/review-prep/stream", ReviewStream.serializer())

    override suspend fun headsDownConfig(): HeadsDownConfig = rest.get("$HEADS_DOWN/config", HeadsDownConfig.serializer())

    override suspend fun saveHeadsDownConfig(config: HeadsDownConfig, sendAlwaysOn: Boolean): HeadsDownConfig {
        val fields = ExplicitNullJson.encodeToJsonElement(HeadsDownConfig.serializer(), config).jsonObject
        val body = if (sendAlwaysOn) fields else JsonObject(fields - "alwaysOn")
        return rest.put("$HEADS_DOWN/config", body, JsonObject.serializer(), HeadsDownConfig.serializer())
    }

    override suspend fun headsDownAllowedTools(): List<AllowedTool> =
        rest.get("$HEADS_DOWN/allowed-tools", ListSerializer(AllowedTool.serializer()))

    override suspend fun stopAllowingHeadsDownTool(id: String) {
        val body = buildJsonObject { put("allowed", false) }
        withFreshAuth {
            rest.put("$HEADS_DOWN/allowed-tools/${encode(id)}", body, JsonObject.serializer(), Unit.serializer())
        }
    }

    override suspend fun mcpTool(id: String): RatedTool? = try {
        rest.get("$SIDECAR/mcp/tools/${encode(id)}", RatedTool.serializer())
    } catch (e: ApiException) {
        if (e.status == 404) null else throw e
    }

    override suspend fun rateTool(tool: SeenTool, suggestedRisk: String?, risk: String): Boolean = withFreshAuth {
        val body = ToolRatings(listOf(ToolRating(tool.id, tool.contentHash, suggestedRisk, risk)))
        rest.put("$SIDECAR/mcp/tools/risk", body, ToolRatings.serializer(), ToolChangeOutcome.serializer()).updated.isNotEmpty()
    }

    override suspend fun trustMcpServer(server: McpServer, trusted: Boolean) {
        val body = ServerTrust(trusted, server.endpointHash)
        withFreshAuth {
            rest.put("$SIDECAR/mcp/servers/${encode(server.id)}/trust", body, ServerTrust.serializer(), Unit.serializer())
        }
    }

    override suspend fun allowTool(tool: SeenTool, chat: Boolean, headsDown: Boolean): Boolean = withFreshAuth {
        val body = ToolConsent(listOf(tool), chat = if (chat) "auto" else null, headsDown = if (headsDown) true else null)
        rest.put("$SIDECAR/mcp/tools/consent", body, ToolConsent.serializer(), ToolChangeOutcome.serializer()).updated.isNotEmpty()
    }

    override suspend fun keepAwakeConfig(): KeepAwakeConfig = rest.get("$SIDECAR/keep-awake/config", KeepAwakeConfig.serializer())

    override suspend fun saveKeepAwakeConfig(config: KeepAwakeConfig): KeepAwakeConfig =
        rest.put("$SIDECAR/keep-awake/config", config, KeepAwakeConfig.serializer(), KeepAwakeConfig.serializer())

    // ---- artifacts ----

    override suspend fun artifacts(): List<ArtifactSummary> =
        rest.get("$SIDECAR/artifacts", ListSerializer(ArtifactSummary.serializer()))

    override suspend fun artifact(id: String): Artifact? = try {
        rest.get("$SIDECAR/artifacts/${encode(id)}", Artifact.serializer())
    } catch (e: ApiException) {
        if (e.status == 404) null else throw e
    }

    override fun artifactStream(id: String): Flow<String> {
        val call = streamHttp.newCall(
            rest.request("$SIDECAR/artifacts/${encode(id)}/stream").header("Accept", "text/event-stream").build(),
        )
        return sseFlow(call).mapNotNull { runCatching { YarvisJson.decodeFromString(ArtifactFrame.serializer(), it) }.getOrNull()?.type }
    }

    override suspend fun deleteArtifact(id: String) {
        rest.delete("$SIDECAR/artifacts/${encode(id)}")
    }

    override suspend fun deleteArtifacts(ids: List<String>) {
        rest.post("$SIDECAR/artifacts/delete", ArtifactIds(ids), ArtifactIds.serializer(), Unit.serializer())
    }

    // ---- factory ----

    override suspend fun factoryRuns(): List<FactoryRun> = rest.get("$FACTORY/runs", FactoryRunList.serializer()).runs

    override suspend fun factoryRun(id: String): FactoryRunDetail = rest.get(factoryRunPath(id), FactoryRunDetail.serializer())

    override suspend fun enqueueFactoryRun(new: NewFactoryRun) {
        rest.post("$FACTORY/runs", new, NewFactoryRun.serializer(), Unit.serializer())
    }

    override suspend fun cancelFactoryRun(id: String) {
        rest.postEmpty("${factoryRunPath(id)}/cancel")
    }

    override suspend fun retryFactoryTicket(runId: String, ticketId: String) {
        rest.postEmpty("${factoryRunPath(runId)}/tickets/${encode(ticketId)}/retry")
    }

    override suspend fun reportFactoryProblem(runId: String, ticketId: String, problem: FactoryProblem) {
        rest.post(
            "${factoryRunPath(runId)}/tickets/${encode(ticketId)}/problem",
            problem,
            FactoryProblem.serializer(),
            Unit.serializer(),
        )
    }

    override suspend fun moveFactoryRun(id: String, up: Boolean) {
        rest.post("${factoryRunPath(id)}/move", FactoryMove(if (up) "up" else "down"), FactoryMove.serializer(), Unit.serializer())
    }

    override suspend fun setFactoryRunPaused(id: String, paused: Boolean) {
        rest.postEmpty("${factoryRunPath(id)}/${if (paused) "pause" else "resume"}")
    }

    override suspend fun tellFactoryRun(id: String, text: String): Boolean = rest.post(
        "${factoryRunPath(id)}/notes",
        FactoryNoteText(text),
        FactoryNoteText.serializer(),
        FactoryNoteSent.serializer(),
    ).delivered

    override suspend fun factoryRequests(): List<FactoryRequest> =
        rest.get("$FACTORY/requests", FactoryRequestList.serializer()).requests

    override suspend fun answerFactoryRequest(id: String, answer: FactoryAnswer) {
        withFreshAuth {
            rest.post("$FACTORY/requests/${encode(id)}/answer", answer, FactoryAnswer.serializer(), Unit.serializer())
        }
    }

    override suspend fun factoryConfig(): FactoryConfig = rest.get("$FACTORY/config", FactoryConfig.serializer())

    override suspend fun saveFactoryConfig(config: FactoryConfig): FactoryConfig =
        rest.put("$FACTORY/config", config, FactoryConfig.serializer(), FactoryConfig.serializer())

    override suspend fun factorySettings(): FactorySettings = core("get_settings", FactorySettings.serializer())

    override suspend fun factoryTiming(): FactoryTiming = rest.get("$FACTORY/timing", FactoryTiming.serializer())

    override suspend fun factoryFeedSkips(): List<FactoryFeedSkip> =
        rest.get("$FACTORY/feed-skips", FactoryFeedSkipList.serializer()).skips

    override suspend fun shapingRuns(): List<ShapingRun> = rest.get(SHAPING, ShapingRunList.serializer()).runs

    override suspend fun startShapingRun(new: NewShapingRun): ShapingRun =
        rest.post(SHAPING, new, NewShapingRun.serializer(), ShapingStarted.serializer()).run

    override suspend fun shapingRun(id: String): ShapingDetail = rest.get(shapingPath(id), ShapingDetail.serializer())

    override suspend fun saveShapingDoc(id: String, content: String, hash: String): String =
        rest.put("${shapingPath(id)}/doc", ShapingDocSave(content, hash), ShapingDocSave.serializer(), ShapingDocSaved.serializer()).hash

    override suspend fun finishShapingRun(id: String) {
        rest.postEmpty("${shapingPath(id)}/finish")
    }

    override suspend fun shapingPlan(id: String): PlanReview = rest.get("${shapingPath(id)}/plan", PlanReview.serializer())

    override suspend fun acceptShapingPlan(id: String, plan: AcceptedPlan) {
        withFreshAuth { rest.post("${shapingPath(id)}/accept", plan, AcceptedPlan.serializer(), Unit.serializer()) }
    }

    private fun shapingPath(id: String) = "$SHAPING/${encode(id)}"

    private fun factoryRunPath(id: String) = "$FACTORY/runs/${encode(id)}"

    // ---- voice ----

    override suspend fun voiceConfig(): VoiceConfig = rest.get("$SIDECAR/voice/config", VoiceConfig.serializer())

    override suspend fun saveVoiceConfig(patch: VoiceConfigPatch): VoiceConfig =
        rest.patch("$SIDECAR/voice/config", patch, VoiceConfigPatch.serializer(), VoiceConfig.serializer())

    override suspend fun transcribe(config: VoiceConfig, wav: ByteArray): String {
        val language = if (config.sttLanguage.isEmpty()) "" else "&language=${encode(config.sttLanguage)}"
        val path = "$SIDECAR/voice/transcribe?provider=${encode(config.sttProvider)}&model=${encode(config.sttModel)}$language"
        return speech.post(path, wav.toRequestBody(WAV), Transcript.serializer()).text
    }

    override suspend fun speak(config: VoiceConfig, text: String): ByteArray {
        if (config.activeVoiceId.isNotEmpty()) {
            val body = rest.json(SavedVoiceSpeech(text), SavedVoiceSpeech.serializer())
            return speech.postForBytes("$SIDECAR/voice/voices/${encode(config.activeVoiceId)}/speak", body)
        }
        val body = DirectSpeech(
            provider = config.ttsProvider,
            model = config.ttsModel,
            text = text,
            voice = config.ttsVoice.ifEmpty { null },
            refAudio = config.ttsRefAudio.ifEmpty { null },
            extras = config.ttsExtras.takeIf { it.isNotEmpty() },
        )
        return speech.postForBytes("$SIDECAR/voice/speak", rest.json(body, DirectSpeech.serializer()))
    }

    override suspend fun turnDetector(): TurnDetectorStatus =
        rest.get("$SIDECAR/voice/turn-detector", TurnDetectorStatus.serializer())

    override suspend fun startTurnDetector(): TurnDetectorStatus =
        rest.post("$SIDECAR/voice/turn-detector/start", ByteArray(0).toRequestBody(null), TurnDetectorStatus.serializer())

    // The read timeout covers only the handshake: OkHttp lifts it once the socket is open.
    override suspend fun openTurnDetector(): TurnDetectorSocket =
        OkHttpTurnDetectorSocket.open(baseUrl, token, streamHttp.newBuilder().readTimeout(detectorTimeout.toJavaDuration()).build())

    // ---- terminals ----

    override suspend fun ptySessions(): List<PtySession> = rest.get("api/pty", PtySessionList.serializer()).sessions

    override suspend fun ptyKill(id: String) {
        core("pty_kill", Unit.serializer(), buildJsonObject { put("id", id) })
    }

    override suspend fun ptyExists(id: String): Boolean =
        core("pty_exists", Boolean.serializer(), buildJsonObject { put("id", id) })

    override fun attachPty(
        sessionId: String,
        cols: Int,
        rows: Int,
        cwd: String?,
        offset: Long?,
        mayReconnect: (suspend () -> Boolean)?,
    ): PtyConnection = OkHttpPtyConnection(baseUrl, token, streamHttp, sessionId, cols, rows, cwd, offset, mayReconnect)

    /** A server core command: `POST api/core/<command>` with its arguments as one JSON object. */
    private suspend fun <T> core(command: String, response: DeserializationStrategy<T>, args: JsonObject = JsonObject(emptyMap())): T =
        rest.post("api/core/${encode(command)}", args, JsonObject.serializer(), response)

    private companion object {
        const val SIDECAR = "api/sidecar/api"
        const val HEADS_DOWN = "$SIDECAR/heads-down"
        const val AGENT_JOBS = "$SIDECAR/jobs/agent-jobs"
        const val FACTORY = "$SIDECAR/factory"
        const val SHAPING = "$FACTORY/shaping"
        const val MAX_CODE_ATTEMPTS = 3
        val WAV = "audio/wav".toMediaType()

        /** The heads-down settings route reads a missing field as "keep what's stored", so clearing one needs an explicit null. */
        val ExplicitNullJson = Json {
            encodeDefaults = true
            explicitNulls = true
        }

        /**
         * Percent-encodes one path segment or query value. A `.` or `..` id is
         * refused, since URL resolution would turn it into a different route.
         */
        fun encode(value: String): String {
            require(value != "." && value != "..") { "not an id: $value" }
            return java.net.URLEncoder.encode(value, "UTF-8").replace("+", "%20")
        }
    }
}

/** JSON over HTTP against one server, with or without a device token. */
internal class Rest(private val baseUrl: HttpUrl, private val http: OkHttpClient, private val token: String?) {
    fun request(path: String): Request.Builder {
        val url = baseUrl.resolve(path) ?: throw IllegalArgumentException("bad path: $path")
        val builder = Request.Builder().url(url)
        if (token != null) builder.header("Authorization", "Bearer $token")
        return builder
    }

    fun <T> json(body: T, serializer: SerializationStrategy<T>): RequestBody =
        YarvisJson.encodeToString(serializer, body).toRequestBody(JSON)

    suspend fun <T> get(path: String, responseSerializer: DeserializationStrategy<T>): T = send(request(path).get().build(), responseSerializer)

    suspend fun <B, T> post(path: String, body: B, bodySerializer: SerializationStrategy<B>, responseSerializer: DeserializationStrategy<T>): T =
        post(path, json(body, bodySerializer), responseSerializer)

    suspend fun <T> post(path: String, body: RequestBody, responseSerializer: DeserializationStrategy<T>): T =
        send(request(path).post(body).build(), responseSerializer)

    suspend fun postForBytes(path: String, body: RequestBody): ByteArray =
        http.newCall(request(path).post(body).build()).await().use {
            if (!it.isSuccessful) throw it.toApiException()
            withContext(Dispatchers.IO) { it.body.bytes() }
        }

    suspend fun postEmpty(path: String) {
        send(request(path).post(ByteArray(0).toRequestBody(null)).build(), Unit.serializer())
    }

    suspend fun <B> patch(path: String, body: B, bodySerializer: SerializationStrategy<B>) =
        patch(path, body, bodySerializer, Unit.serializer())

    suspend fun <B, T> patch(path: String, body: B, bodySerializer: SerializationStrategy<B>, responseSerializer: DeserializationStrategy<T>): T =
        send(request(path).patch(json(body, bodySerializer)).build(), responseSerializer)

    suspend fun <B, T> put(path: String, body: B, bodySerializer: SerializationStrategy<B>, responseSerializer: DeserializationStrategy<T>): T =
        send(request(path).put(json(body, bodySerializer)).build(), responseSerializer)

    suspend fun delete(path: String) = delete(path, Unit.serializer())

    suspend fun <T> delete(path: String, responseSerializer: DeserializationStrategy<T>): T =
        send(request(path).delete().build(), responseSerializer)

    private suspend fun <T> send(request: Request, responseSerializer: DeserializationStrategy<T>): T {
        val response = http.newCall(request).await()
        return response.use {
            if (!it.isSuccessful) throw it.toApiException()
            @Suppress("UNCHECKED_CAST")
            if (responseSerializer == Unit.serializer()) return Unit as T
            // Callers are on the main thread, and a page's lists can be long.
            withContext(Dispatchers.IO) { YarvisJson.decodeFromString(responseSerializer, it.body.string()) }
        }
    }

    private companion object {
        val JSON = "application/json".toMediaType()
    }
}

@Serializable
private class ScheduledJobList(val jobs: List<ScheduledJobStatus>)

@Serializable
private class SavedJob(val job: ScheduledJob)

@Serializable
private class ScheduledJobRunList(val runs: List<ScheduledJobRun>)

@Serializable
private class BuiltInJobList(val jobs: List<BuiltInJob>)

@Serializable
private class SpecialistList(val specialists: List<Specialist>)

@Serializable
private class ChatTaskList(val tasks: List<ChatTask>)

@Serializable
private class PtySessionList(val sessions: List<PtySession>)

/** One provision message, or null for one this build doesn't know or can't read. Missing fields read as "". */
internal fun decodeProvisionEvent(data: String): ProvisionEvent? {
    val message = runCatching { YarvisJson.parseToJsonElement(data).jsonObject }.getOrNull() ?: return null
    fun field(key: String) = (message[key] as? JsonPrimitive)?.contentOrNull.orEmpty()
    val repoId = field("workspaceRepoId")
    return when (field("type")) {
        "repo-start" -> ProvisionEvent.RepoStart(repoId, field("repo"))
        "log" -> ProvisionEvent.Log(repoId, field("text"))
        "repo-done" -> ProvisionEvent.RepoDone(repoId, field("status"))
        "repo-error" -> ProvisionEvent.RepoError(repoId, field("message"))
        "done" -> ProvisionEvent.Done(field("status"))
        "error" -> ProvisionEvent.Error(field("message"))
        else -> null
    }
}
