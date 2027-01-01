package dev.yarvis.android.api

import kotlinx.serialization.ExperimentalSerializationApi
import kotlinx.serialization.SerialName
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.JsonClassDiscriminator
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonPrimitive

// Shapes match the server's Rust structs (server/crates/yarvis-server/src) and
// the server's rows as the web types in src/lib describe them. Core times are
// ms since the epoch; feature times are ISO-8601 strings.

@Serializable
data class ErrorBody(val error: JsonElement? = null, val detail: String? = null) {
    /** `error` is a string, except a server validation failure, which sends an error object. */
    val message: String?
        get() = (error as? JsonPrimitive)?.contentOrNull ?: error?.toString()
}

// ---- auth ----

@Serializable
data class Device(
    val deviceId: String,
    val name: String,
    val scopes: List<String> = emptyList(),
    val verifiedAt: Long? = null,
)

@Serializable
data class AuthStatus(val setupRequired: Boolean, val vault: String? = null)

/** Exactly one of [code] and [backupCode] is set. */
@Serializable
data class LoginRequest(
    val passphrase: String,
    val code: String? = null,
    val backupCode: String? = null,
    val deviceName: String,
)

@Serializable
data class SignedIn(val token: String, val device: Device)

@Serializable
data class ReverifyRequest(val code: String)

@Serializable
data class Verified(val verifiedAt: Long)

// ---- chat (server /api/chat) ----

@Serializable
data class ModelInfo(val id: String, val capabilities: List<String> = emptyList())

@Serializable
data class ProviderInfo(
    val id: String,
    val label: String,
    val models: List<ModelInfo> = emptyList(),
    val available: Boolean = false,
)

@Serializable
data class ChatSession(
    val id: String,
    val title: String? = null,
    val createdAt: String,
    val updatedAt: String,
)

@Serializable
data class CreateSession(val title: String? = null)

@Serializable
data class ToolActivity(
    val id: String,
    val name: String,
    val server: String? = null,
    val args: JsonElement? = null,
    /** "pending", "ok", "error" or "denied". */
    val status: String = "pending",
    val result: String? = null,
    val durationMs: Long? = null,
)

@Serializable
data class ChatMessage(
    val id: String,
    val sessionId: String,
    val role: String,
    val content: String,
    val toolCalls: List<ToolActivity>? = null,
    val createdAt: String,
    val metadata: ChatMessageMetadata? = null,
)

/** Where a message came from: `voice` for one the user spoke, or another surface's name. */
@Serializable
data class ChatMessageMetadata(val source: String? = null) {
    /** The assistant's own note to itself, though its role is the user's. */
    val isScheduledTask: Boolean get() = source == "scheduled-task"
}

/** How the user composed a turn, when they didn't type it. */
@Serializable
enum class TurnSource {
    /** The server asks before destructive and MCP tools, since nobody proofread the transcript. */
    @SerialName("voice")
    Voice,
}

@Serializable
data class ChatRequest(
    val sessionId: String,
    val message: String,
    val provider: String,
    val model: String,
    /** Left out for a typed turn. */
    val source: TurnSource? = null,
)

/** One frame of a turn's SSE stream. Which fields are set depends on [type]. */
@Serializable
data class ChatEvent(
    val type: String,
    val text: String? = null,
    val message: String? = null,
    val detail: String? = null,
    val finishReason: String? = null,
    val steps: Int? = null,
    val reason: String? = null,
    val id: String? = null,
    val toolId: String? = null,
    /** The definition of the MCP tool an approval is for. */
    val contentHash: String? = null,
    val name: String? = null,
    val server: String? = null,
    val args: JsonElement? = null,
    val status: String? = null,
    val result: String? = null,
    val durationMs: Long? = null,
    val decisionReview: DecisionReview? = null,
    /** The title of the workspace a send goes to, or the id when the server finds no title. */
    val workspace: String? = null,
)

/** The decision model's verdict on a call waiting for the user. */
@Serializable
data class DecisionReview(
    /** "approve", "ask" or "no-answer". */
    val decision: String,
    /** The model's reason, or why it gave no answer. */
    val reason: String = "",
) {
    val label: String
        get() {
            val verdict = when (decision) {
                "approve" -> "would approve this"
                "ask" -> "would leave this to you"
                else -> "gave no answer"
            }
            return "The decision model $verdict" + if (reason.isEmpty()) "" else ": $reason"
        }
}

@Serializable
data class ToolApprovalAnswer(val approved: Boolean)

@Serializable
data class ToolApprovalDelivery(val delivered: Boolean)

// ---- attention (server /api/attention) ----

/**
 * Where an attention item leads, from the server's `AttentionNavTarget` union.
 * Only the targets this app can open are named; the rest are [Other].
 */
sealed interface AttentionNavTarget {
    data class Workspace(val workspaceId: String) : AttentionNavTarget

    /** The workspace's own agent session. */
    data class WorkspaceAgent(val workspaceId: String) : AttentionNavTarget

    /** A terminal session by its PTY id, with its workspace when it has one. */
    data class Terminal(val sessionKey: String, val workspaceId: String?) : AttentionNavTarget

    /** A chat thread, or the assistant overlay when [sessionId] is null. */
    data class Chat(val sessionId: String?) : AttentionNavTarget

    data class Artifact(val id: String) : AttentionNavTarget

    data class Factory(val runId: String) : AttentionNavTarget

    /** The Heads down page. */
    data object HeadsDown : AttentionNavTarget

    /** A PR, issue, task or review target, which only the web opens. */
    data class Other(val type: String?) : AttentionNavTarget

    companion object {
        fun from(raw: JsonElement?): AttentionNavTarget? {
            val obj = raw as? JsonObject ?: return null
            fun field(name: String) = (obj[name] as? JsonPrimitive)?.takeIf { it.isString }?.contentOrNull?.takeIf { it.isNotEmpty() }
            val type = field("type")
            return when (type) {
                "workspace" -> field("workspaceId")?.let(::Workspace)
                "workspace-claude" -> field("workspaceId")?.let(::WorkspaceAgent)
                "terminal" -> field("sessionKey")?.let { Terminal(it, field("workspaceId")) }
                "chat" -> Chat(field("sessionId"))
                "artifact" -> field("id")?.let(::Artifact)
                "factory" -> field("runId")?.let(::Factory)
                "heads-down" -> HeadsDown
                else -> null
            } ?: Other(type)
        }
    }
}

@Serializable
data class AttentionItem(
    val id: String,
    val seq: Long,
    /** "claude-hook", "chat-agent" or "system". */
    val source: String,
    val sessionKey: String? = null,
    val workspaceId: String? = null,
    /** "permission", "question", "idle", "error", "action", "info", "completed" or "message". */
    val kind: String,
    /** "review", "build", "slack" or "general". */
    val category: String = "general",
    val title: String,
    val body: String? = null,
    /** "pending", "read", "resolved" or "dismissed". */
    val status: String,
    /** Where tapping the item leads. Kept raw and read through [target], so a target this build doesn't know still loads. */
    val navTarget: JsonElement? = null,
    /** A prepared PR's verification risk: "low", "medium" or "high". */
    val risk: String? = null,
    val payload: JsonElement? = null,
    val createdAt: String,
    val updatedAt: String,
    /** The decision model judged it not worth a notification. */
    val quiet: Boolean = false,
    /** The decision model is still being asked, so the next copy says whether to notify. */
    val deciding: Boolean = false,
) {
    val target: AttentionNavTarget? get() = AttentionNavTarget.from(navTarget)

    /**
     * Answered in a sheet over the list rather than by going to it: a coding
     * agent's question, or a Claude Code permission prompt for a known session.
     */
    val hasAnswerDialog: Boolean get() = kind == "question" || isClaudePermission

    /**
     * The heads-down question this item stands for. A coding agent's `ask_user`
     * can pick its own session key, so `question` items never count.
     */
    val headsDownQuestionId: String?
        get() {
            if (source != "system" || kind == "question") return null
            val key = sessionKey ?: return null
            if (!key.startsWith(HEADS_DOWN_PREFIX)) return null
            return key.removePrefix(HEADS_DOWN_PREFIX).ifEmpty { null }
        }

    val isClaudePermission: Boolean
        get() = kind == "permission" && source == "claude-hook" && sessionKey != null

    val questionId: String?
        get() = ((payload as? JsonObject)?.get("questionId"))?.jsonPrimitive?.contentOrNull

    companion object {
        const val HEADS_DOWN_PREFIX = "heads-down:"
    }
}

@Serializable
data class AttentionStreamEvent(val type: String, val item: AttentionItem? = null)

@Serializable
data class AttentionPatch(val status: String)

/** `POST /api/attention/clear`. The server wants exactly one scope field; a null one is left out. */
@Serializable
data class AttentionClear(val workspaceId: String? = null, val sessionKey: String? = null, val status: String)

/** A Claude Code permission prompt held by the server while its hook waits. */
@Serializable
data class PermissionRequest(
    val id: String,
    val sessionKey: String,
    val workspaceId: String? = null,
    val workspaceName: String? = null,
    val toolName: String,
    val toolInput: JsonObject = JsonObject(emptyMap()),
    val cwd: String? = null,
    val lastPrompt: String? = null,
    /** Why the agent says it is calling one of Yarvis's own MCP tools: its claim, not the user's. */
    val purpose: String? = null,
    val createdAt: String,
)

/** Body of `POST /api/attention/permissions/{id}`, tagged by `behavior`. */
@OptIn(ExperimentalSerializationApi::class)
@Serializable
@JsonClassDiscriminator("behavior")
sealed interface PermissionDecision {
    @Serializable
    @SerialName("allow")
    data object Allow : PermissionDecision

    @Serializable
    @SerialName("deny")
    data class Deny(val message: String? = null) : PermissionDecision

    /** For AskUserQuestion prompts: one answer per question, keyed by the question's text. */
    @Serializable
    @SerialName("answer")
    data class Answer(val answers: Map<String, String>) : PermissionDecision
}

@Serializable
data class QuestionOption(val label: String, val description: String? = null)

@Serializable
data class QuestionItem(
    val question: String,
    val header: String? = null,
    val options: List<QuestionOption>? = null,
    val multiSelect: Boolean = false,
)

@Serializable
data class QuestionContext(val task: String, val reason: String? = null)

/** An `ask_user` question from the assistant or a coding agent. */
@Serializable
data class AgentQuestion(
    val id: String,
    val sessionKey: String? = null,
    val context: QuestionContext,
    val questions: List<QuestionItem>,
    /** "pending", "answered" or "declined". */
    val status: String,
    val createdAt: String,
)

@Serializable
data class QuestionAnswer(val selected: List<String>, val text: String? = null)

@Serializable
data class AnswerQuestions(val answers: List<QuestionAnswer>)

@Serializable
data class HeadsDownQuestion(
    val id: String,
    /** "question" or "approval"; an approval's options are "approve" and "deny". */
    val kind: String,
    val question: String,
    val situation: String? = null,
    val options: List<String> = emptyList(),
    val action: String? = null,
    val toolArgs: JsonElement? = null,
    /** Null when the decision model wasn't asked. */
    val decisionReview: DecisionReview? = null,
    /** The MCP tool's content hash when the approval was raised, sent back to allow only that definition. */
    val toolHash: String? = null,
    /** "open", "answered" or "dismissed". */
    val status: String,
    val choice: String? = null,
    val answer: String? = null,
    val createdAt: String,
    val answeredAt: String? = null,
)

@Serializable
data class HeadsDownAnswer(val choice: String? = null, val answer: String? = null)

// ---- server approvals and events ----

/** A server approval (`GET /api/approvals`), such as a git signature. */
@Serializable
data class ServerApproval(
    val id: String,
    /** Names the requester, such as `git.sign`. Open-ended: show [summary]. */
    val kind: String,
    val summary: String,
    val data: JsonElement? = null,
    val createdAt: Long,
    val expiresAt: Long,
    /** The longest this approval may also cover later requests for, in seconds. Null when it covers only itself. */
    val maxAllowForSecs: Int? = null,
)

/** [allowForSecs] lets an approval cover later requests for that long; left out when null. */
@Serializable
data class ApprovalAnswer(val approve: Boolean, val allowForSecs: Int? = null)

@Serializable
data class ServerEvent(
    val seq: Long,
    val at: Long,
    val deviceId: String? = null,
    val kind: String,
    val data: JsonElement? = null,
)
