package dev.yarvis.android.api

/** The server's factory routes behind `/api/sidecar`, and the settings that hold its lines. */
interface FactoryApi {
    /** The live runs, then the latest finished ones. */
    suspend fun factoryRuns(): List<FactoryRun>
    suspend fun factoryRun(id: String): FactoryRunDetail
    suspend fun enqueueFactoryRun(new: NewFactoryRun)
    suspend fun cancelFactoryRun(id: String)

    /** Builds a failed or closed ticket of a run with several repos again. */
    suspend fun retryFactoryTicket(runId: String, ticketId: String)

    /** Queues a new run to fix a problem with what a merged ticket delivered. */
    suspend fun reportFactoryProblem(runId: String, ticketId: String, problem: FactoryProblem)

    /** Moves a queued run one place among runs of the same priority. */
    suspend fun moveFactoryRun(id: String, up: Boolean)
    suspend fun setFactoryRunPaused(id: String, paused: Boolean)

    /** Leaves the user's note for a run. True when a running step's session got it now; otherwise the next step reads it. */
    suspend fun tellFactoryRun(id: String, text: String): Boolean

    /** The open requests from every run: the one holding up the most first, then the oldest. */
    suspend fun factoryRequests(): List<FactoryRequest>
    suspend fun answerFactoryRequest(id: String, answer: FactoryAnswer)
    suspend fun factoryConfig(): FactoryConfig
    suspend fun saveFactoryConfig(config: FactoryConfig): FactoryConfig
    suspend fun factorySettings(): FactorySettings
    suspend fun factoryTiming(): FactoryTiming
    suspend fun factoryFeedSkips(): List<FactoryFeedSkip>
}
