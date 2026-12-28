package dev.yarvis.android.ui.factory

import dev.yarvis.android.api.FactoryAnswer
import dev.yarvis.android.api.FactoryApi
import dev.yarvis.android.api.FactoryConfig
import dev.yarvis.android.api.FactoryFeedSkip
import dev.yarvis.android.api.FactoryProblem
import dev.yarvis.android.api.FactoryRequest
import dev.yarvis.android.api.FactoryRun
import dev.yarvis.android.api.FactoryRunDetail
import dev.yarvis.android.api.FactorySettings
import dev.yarvis.android.api.FactoryTiming
import dev.yarvis.android.api.NewFactoryRun
import kotlinx.coroutines.CompletableDeferred

/** Records every write in [writes] and counts the reads, by name. */
class FakeFactoryApi : FactoryApi {
    val writes = mutableListOf<String>()
    val reads = mutableListOf<String>()

    var runs = listOf<FactoryRun>()
    var details = mapOf<String, FactoryRunDetail>()
    var requests = listOf<FactoryRequest>()
    var config = FactoryConfig(paused = false, buildTimeoutMinutes = 60)
    var settings = FactorySettings()
    var skips = listOf<FactoryFeedSkip>()
    var timing = FactoryTiming()
    var noteDelivered = true

    /** Reads and writes that throw, by name. */
    val failures = mutableMapOf<String, Exception>()

    /** The next call of a name waits for its gate, holding the answer it had when it started. */
    val gates = mutableMapOf<String, CompletableDeferred<Unit>>()

    private suspend fun <T> read(name: String, answer: T): T {
        reads += name
        gates.remove(name)?.await()
        failures[name]?.let { throw it }
        return answer
    }

    private suspend fun write(name: String, args: String) {
        writes += "$name:$args"
        gates.remove(name)?.await()
        failures[name]?.let { throw it }
    }

    override suspend fun factoryRuns() = read("runs", runs)
    override suspend fun factoryRun(id: String) = read("run:$id", details.getValue(id))
    override suspend fun factoryRequests() = read("requests", requests)
    override suspend fun factoryConfig() = read("config", config)
    override suspend fun factorySettings() = read("settings", settings)
    override suspend fun factoryTiming() = read("timing", timing)
    override suspend fun factoryFeedSkips() = read("skips", skips)

    override suspend fun enqueueFactoryRun(new: NewFactoryRun) = write("queue", "$new")
    override suspend fun cancelFactoryRun(id: String) = write("cancel", id)
    override suspend fun retryFactoryTicket(runId: String, ticketId: String) = write("retry", "$runId/$ticketId")
    override suspend fun reportFactoryProblem(runId: String, ticketId: String, problem: FactoryProblem) =
        write("problem", "$runId/$ticketId/${problem.title}/${problem.details}")
    override suspend fun moveFactoryRun(id: String, up: Boolean) = write("move", "$id/$up")
    override suspend fun setFactoryRunPaused(id: String, paused: Boolean) = write("pause", "$id/$paused")
    override suspend fun answerFactoryRequest(id: String, answer: FactoryAnswer) = write("answer", "$id/${answer.choice}/${answer.answer}")

    override suspend fun tellFactoryRun(id: String, text: String): Boolean {
        write("note", "$id/$text")
        return noteDelivered
    }

    override suspend fun saveFactoryConfig(config: FactoryConfig): FactoryConfig {
        write("config", "$config")
        this.config = config
        return config
    }
}
