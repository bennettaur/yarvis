package dev.yarvis.android.api

import kotlinx.serialization.Serializable

// The rating, trust and standing consent of MCP tools (server /api/mcp).
// src/lib/mcp.ts describes the same rows for the web.

interface McpToolsApi {
    /** An MCP tool as its server has it now. Null when it is gone. */
    suspend fun mcpTool(id: String): RatedTool?

    /**
     * Confirms [risk] for [tool]. [suggestedRisk] is the suggestion the user was
     * shown. False when either changed since, or the tool is gone, so nothing was saved.
     */
    suspend fun rateTool(tool: SeenTool, suggestedRisk: String?, risk: String): Boolean

    /** The server refuses it when the address or command isn't the one [server] shows. */
    suspend fun trustMcpServer(server: McpServer, trusted: Boolean)

    /** Lets [tool] run without asking in the places given. False when it changed since, or is gone, so nothing was allowed. */
    suspend fun allowTool(tool: SeenTool, chat: Boolean, headsDown: Boolean): Boolean
}

/** One definition of a tool. [contentHash] changes when the tool does, so a tool that changed isn't allowed unseen. */
@Serializable
data class SeenTool(val id: String, val contentHash: String)

/** A tool's rating. The user's confirmed one outranks the suggested one. */
@Serializable
data class RatedTool(
    val contentHash: String,
    /** "read", "write" or "high", as is [confirmedRisk]. */
    val suggestedRisk: String? = null,
    val confirmedRisk: String? = null,
    val name: String = "",
    /** Written by the tool's server. */
    val description: String = "",
    val server: McpServer? = null,
) {
    val risk: String? get() = confirmedRisk ?: suggestedRisk
}

@Serializable
data class McpServer(
    val id: String,
    val name: String,
    val url: String? = null,
    val command: String? = null,
    val args: List<String> = emptyList(),
    val trusted: Boolean = false,
    /** Changes with the address or command, which takes the trust away. */
    val endpointHash: String,
) {
    val address: String get() = url ?: (listOfNotNull(command) + args).joinToString(" ")
}

/** [chat] is "auto" to stop asking there. A field left null keeps what is saved. */
@Serializable
internal data class ToolConsent(val tools: List<SeenTool>, val chat: String? = null, val headsDown: Boolean? = null)

@Serializable
internal data class ToolRating(val id: String, val contentHash: String, val suggestedRisk: String?, val risk: String)

@Serializable
internal data class ToolRatings(val tools: List<ToolRating>)

/** [updated] holds the ids that changed. A tool that no longer matches its hash is left out. */
@Serializable
internal data class ToolChangeOutcome(val updated: List<String>)

@Serializable
internal data class ServerTrust(val trusted: Boolean, val endpointHash: String)
