package dev.yarvis.android

import dev.yarvis.android.api.AgentQuestion
import dev.yarvis.android.api.AttentionApi
import dev.yarvis.android.api.AttentionItem
import dev.yarvis.android.api.ChatApi
import dev.yarvis.android.api.ChatEvent
import dev.yarvis.android.api.ChatMessage
import dev.yarvis.android.api.ChatRequest
import dev.yarvis.android.api.ChatSession
import dev.yarvis.android.api.ModelInfo
import dev.yarvis.android.api.PermissionDecision
import dev.yarvis.android.api.PermissionRequest
import dev.yarvis.android.api.ProviderInfo
import dev.yarvis.android.api.QuestionAnswer
import dev.yarvis.android.api.ServerApproval
import dev.yarvis.android.data.ChatModelChoice
import dev.yarvis.android.data.ChatModelPrefs
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.flow.receiveAsFlow

fun item(id: String, seq: Long, status: String = "pending", kind: String = "info", sessionKey: String? = null, source: String = "system") =
    AttentionItem(
        id = id, seq = seq, source = source, sessionKey = sessionKey, kind = kind, title = "Item $id",
        status = status, createdAt = "2026-11-20T10:00:00.000Z", updatedAt = "2026-11-20T10:00:00.000Z",
    )

/** A signed-in session's scope for changes. Cancel it to sign out. */
fun testWrites() = CoroutineScope(SupervisorJob() + Dispatchers.Main)

fun approval(id: String) = ServerApproval(id, "git.sign", "Sign a commit ($id)", null, 1, 2)

/**
 * A scripted chat server. Each turn's events come from [turnEvents], a channel
 * the test feeds, so a test decides when the turn moves on.
 */
class FakeChatApi : ChatApi {
    val providerList = mutableListOf(
        ProviderInfo("off", "Offline", listOf(ModelInfo("x")), available = false),
        ProviderInfo("anthropic", "Anthropic", listOf(ModelInfo("claude-sonnet-5-5"), ModelInfo("claude-opus-5-5")), available = true),
    )
    val stored = mutableListOf<ChatMessage>()
    val requests = mutableListOf<ChatRequest>()
    val approvalAnswers = mutableListOf<Pair<String, Boolean>>()
    var turnEvents = Channel<ChatEvent>(Channel.UNLIMITED)
    var approvalError: Exception? = null
    var streamError: Exception? = null
    var created = 0

    override suspend fun providers() = providerList
    val sessionList = mutableListOf<ChatSession>()
    var deleteError: Exception? = null

    override suspend fun sessions() = sessionList.toList()
    override suspend fun deleteSession(sessionId: String) {
        deleteError?.let { throw it }
        sessionList.removeAll { it.id == sessionId }
    }
    override suspend fun createSession(): ChatSession {
        created++
        return ChatSession("new-$created", null, "", "")
    }
    /** While set, loading a thread waits on it, as a slow server would. */
    var messagesGate: CompletableDeferred<Unit>? = null

    override suspend fun messages(sessionId: String): List<ChatMessage> {
        messagesGate?.await()
        return stored.filter { it.sessionId == sessionId }
    }
    override fun streamChat(request: ChatRequest): Flow<ChatEvent> {
        streamError?.let { error -> return flow { throw error } }
        requests += request
        return turnEvents.receiveAsFlow()
    }
    /** While set, an answer waits on it before it is sent, as one waiting for a code does. */
    var approvalGate: CompletableDeferred<Unit>? = null

    /** False once the server has stopped waiting for the call. */
    var approvalDelivered = true

    override suspend fun answerToolApproval(id: String, approved: Boolean): Boolean {
        approvalGate?.await()
        approvalError?.let { throw it }
        approvalAnswers += id to approved
        return approvalDelivered
    }
}

class FakePrefs(var saved: ChatModelChoice? = null) : ChatModelPrefs {
    override suspend fun load() = saved
    override suspend fun save(provider: String, model: String) {
        saved = ChatModelChoice(provider, model)
    }
}

class FakeAttentionApi : AttentionApi {
    var pending = mutableListOf<AttentionItem>()
    var pendingApprovals = mutableListOf<ServerApproval>()
    var stream = Channel<AttentionItem>(Channel.UNLIMITED)
    var pendingError: Exception? = null
    var permissionList = mutableListOf<PermissionRequest>()
    var questionList = mutableListOf<AgentQuestion>()
    var detailError: Exception? = null
    var delivered = true
    var approvalError: Exception? = null
    val calls = mutableListOf<String>()
    var attentionLoads = 0
    var approvalLoads = 0

    override suspend fun pendingAttention(): List<AttentionItem> {
        attentionLoads++
        pendingError?.let { throw it }
        return pending.toList()
    }
    override fun attentionStream(): Flow<AttentionItem> = stream.receiveAsFlow()
    override suspend fun setAttentionStatus(id: String, status: String) {
        calls += "status:$id:$status"
    }
    override suspend fun clearAttention(workspaceId: String?, sessionKey: String?, status: String) {
        calls += "clear:${workspaceId ?: sessionKey}:$status"
    }
    override suspend fun permissions(sessionKey: String): List<PermissionRequest> {
        detailError?.let { throw it }
        return permissionList.filter { it.sessionKey == sessionKey }
    }
    override suspend fun decidePermission(id: String, decision: PermissionDecision): Boolean {
        calls += "permission:$id:$decision"
        permissionList.removeAll { it.id == id }
        return delivered
    }
    override suspend fun questionsFor(item: AttentionItem) =
        questionList.filter { it.status == "pending" && (item.sessionKey == null || it.sessionKey == item.sessionKey) }
    override suspend fun answerQuestion(id: String, answers: List<QuestionAnswer>) {
        calls += "answer:$id:${answers.map { it.selected + listOfNotNull(it.text) }}"
        questionList.replaceAll { if (it.id == id) it.copy(status = "answered") else it }
    }
    override suspend fun declineQuestion(id: String) {
        calls += "decline:$id"
    }
    override suspend fun approvals(): List<ServerApproval> {
        approvalLoads++
        return pendingApprovals.toList()
    }
    override suspend fun answerApproval(id: String, approve: Boolean, allowForSecs: Int?) {
        approvalError?.let { throw it }
        calls += "approval:$id:$approve" + (allowForSecs?.let { ":$it" } ?: "")
    }
}
