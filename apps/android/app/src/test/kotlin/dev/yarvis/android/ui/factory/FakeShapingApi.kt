package dev.yarvis.android.ui.factory

import dev.yarvis.android.api.AcceptedPlan
import dev.yarvis.android.api.NewShapingRun
import dev.yarvis.android.api.PlanReview
import dev.yarvis.android.api.ShapingApi
import dev.yarvis.android.api.ShapingDetail
import dev.yarvis.android.api.ShapingDoc
import dev.yarvis.android.api.ShapingRun
import kotlinx.coroutines.CompletableDeferred

/** Records every write in [writes] and counts the reads, by name. */
class FakeShapingApi : ShapingApi {
    val writes = mutableListOf<String>()
    val reads = mutableListOf<String>()
    val accepted = mutableListOf<AcceptedPlan>()

    var runs = listOf<ShapingRun>()
    var detail = ShapingDetail(shapingRun())
    private val started = shapingRun("started", status = "active")
    var plan = PlanReview(title = "Refunds")
    val failures = mutableMapOf<String, Exception>()

    /** The next call of a name waits for its gate, holding the answer it had when it started. */
    val gates = mutableMapOf<String, CompletableDeferred<Unit>>()

    private suspend fun <T> read(name: String, answer: T): T {
        reads += name
        settle(name)
        return answer
    }

    private suspend fun write(name: String, args: String) {
        writes += "$name:$args"
        settle(name)
    }

    private suspend fun settle(name: String) {
        gates.remove(name)?.await()
        failures[name]?.let { throw it }
    }

    override suspend fun shapingRuns() = read("runs", runs)
    override suspend fun shapingRun(id: String) = read("run", detail)
    override suspend fun shapingPlan(id: String) = read("plan", plan)
    override suspend fun finishShapingRun(id: String) = write("finish", id)

    override suspend fun startShapingRun(new: NewShapingRun): ShapingRun {
        write("start", "$new")
        return started
    }

    override suspend fun saveShapingDoc(id: String, content: String, hash: String): String {
        write("save", "$content/$hash")
        detail = detail.copy(doc = ShapingDoc(content, "saved"))
        return "saved"
    }

    override suspend fun acceptShapingPlan(id: String, plan: AcceptedPlan) {
        accepted += plan
        settle("accept")
    }
}

fun shapingRun(id: String = "s1", status: String = "active", workspaceStatus: String? = "active", workspaceId: String? = "w1") = ShapingRun(
    id = id,
    kind = "pitch",
    title = "Refunds",
    pitch = "Let people get money back",
    status = status,
    workspaceId = workspaceId,
    workspaceStatus = workspaceStatus,
    createdAt = "2026-12-13T10:00:00Z",
)
