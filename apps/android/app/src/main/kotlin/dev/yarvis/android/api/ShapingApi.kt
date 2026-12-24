package dev.yarvis.android.api

import kotlinx.serialization.Serializable

/** A pitch or feature being turned into requirements, in a session the user talks to. It names no line and no repo. */
@Serializable
data class ShapingRun(
    val id: String,
    /** `pitch` or `feature`. */
    val kind: String,
    val title: String,
    val pitch: String,
    /** `active` or `done`. */
    val status: String,
    val workspaceId: String? = null,
    /** `creating`, `active`, `archiving`, `archived` or `error`. */
    val workspaceStatus: String? = null,
    /** Why the workspace couldn't be set up or removed. */
    val workspaceError: String? = null,
    val createdAt: String,
    val finishedAt: String? = null,
)

@Serializable
data class ShapingDoc(
    /** Null until the session writes the file, or when [problem] is set. */
    val content: String? = null,
    /** Names the version read, so a save can't overwrite a newer one. Null once the run is finished. */
    val hash: String? = null,
    /** Why a doc that is there can't be shown. */
    val problem: String? = null,
)

/** One repo's build in a run started from a plan. [id] is the run's, so a plan's repos share it. */
@Serializable
data class PlanBuild(val id: String, val repo: String, val status: String)

@Serializable
data class ShapingDetail(val run: ShapingRun, val doc: ShapingDoc = ShapingDoc(), val builds: List<PlanBuild> = emptyList())

@Serializable
data class PlanRepo(
    val cloneUrl: String,
    val criteria: List<String> = emptyList(),
    /** Playbook text for a repo that isn't registered yet. */
    val buildAndTest: String = "",
    val tooling: String = "",
    /** The `owner/name` of a repo Yarvis already has. */
    val registered: String? = null,
)

/** A line the plan can build on. [repos] is null for the built-in line, which builds in any repo. */
@Serializable
data class PlanLine(val id: String, val name: String, val repos: List<String>? = null)

/** Everything the user reviews before accepting a plan. */
@Serializable
data class PlanReview(
    /** Names exactly this version. Null when there is no doc to build. */
    val hash: String? = null,
    val doc: String? = null,
    val title: String,
    val repos: List<PlanRepo> = emptyList(),
    val lines: List<PlanLine> = emptyList(),
    val problem: String? = null,
)

@Serializable
data class AcceptedRepo(val cloneUrl: String, val criteria: List<String>, val buildAndTest: String, val tooling: String)

/** The plan as the user accepted it. Refused when the session's plan is no longer version [hash]. */
@Serializable
data class AcceptedPlan(val hash: String, val title: String, val lineId: String, val repos: List<AcceptedRepo>)

@Serializable
data class NewShapingRun(val kind: String, val title: String, val pitch: String)

/** The server's shaping routes, under the factory's. */
interface ShapingApi {
    /** The live runs, then the latest finished ones. */
    suspend fun shapingRuns(): List<ShapingRun>
    suspend fun startShapingRun(new: NewShapingRun): ShapingRun
    suspend fun shapingRun(id: String): ShapingDetail

    /** Saves the doc over version [hash] and returns the new version's hash. Refused when the session wrote a newer one. */
    suspend fun saveShapingDoc(id: String, content: String, hash: String): String

    /** Ends the run and deletes its workspace. The server keeps the doc. */
    suspend fun finishShapingRun(id: String)
    suspend fun shapingPlan(id: String): PlanReview

    /** Starts one run with a ticket per repo. */
    suspend fun acceptShapingPlan(id: String, plan: AcceptedPlan)
}

@Serializable
internal class ShapingRunList(val runs: List<ShapingRun>)

@Serializable
internal class ShapingStarted(val run: ShapingRun)

@Serializable
internal class ShapingDocSave(val content: String, val hash: String)

@Serializable
internal class ShapingDocSaved(val hash: String)
