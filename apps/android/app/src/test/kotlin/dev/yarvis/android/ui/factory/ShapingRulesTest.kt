package dev.yarvis.android.ui.factory

import dev.yarvis.android.api.AcceptedPlan
import dev.yarvis.android.api.AcceptedRepo
import dev.yarvis.android.api.NewShapingRun
import dev.yarvis.android.api.PlanLine
import dev.yarvis.android.api.PlanRepo
import dev.yarvis.android.api.PlanReview
import dev.yarvis.android.api.ShapingDetail
import dev.yarvis.android.api.ShapingDoc
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ShapingRulesTest {
    private val plan = PlanReview(
        hash = "h1",
        doc = "# Refunds",
        title = "Refunds",
        repos = listOf(
            PlanRepo("https://github.com/acme/api", listOf("It refunds", " "), "ignored", "ignored", registered = "acme/api"),
            PlanRepo("https://github.com/acme/new", listOf("It shows"), "bun test", "bun"),
        ),
        lines = listOf(PlanLine("main", "Main", listOf("acme/api")), PlanLine("default", "Default", null)),
    )

    @Test
    fun `starting needs a title and a pitch, trimmed and held to the server's limits`() {
        assertNull(ShapingForm(title = "Refunds").toSend())
        assertNull(ShapingForm(title = " ", pitch = "x").toSend())
        assertEquals(
            NewShapingRun("feature", "Refunds", "Money back"),
            ShapingForm(ShapingKind.Feature, " Refunds ", "Money back\n").toSend(),
        )
        assertEquals(200, ShapingForm().withTitle("x".repeat(300)).title.length)
        assertEquals(20_000, ShapingForm().withPitch("x".repeat(30_000)).pitch.length)
    }

    @Test
    fun `a line needs every repo of the plan, and the pick follows`() {
        val draft = PlanDraft(plan)
        assertEquals(listOf("default"), draft.lines.map { it.id })
        assertEquals("default", draft.line?.id)

        val dropped = draft.drop(draft.repos[1])
        assertEquals(listOf("main", "default"), dropped.lines.map { it.id })
        assertEquals("main", dropped.line?.id)
    }

    @Test
    fun `accepting sends the edits under the shown hash, without a registered repo's drafts`() {
        val draft = PlanDraft(plan)
        assertEquals("It refunds", draft.repos[0].criteria)
        val edited = draft.edit(draft.repos[1].copy(criteria = "It shows\n\nIt hides\n")).copy(title = "Money back")

        assertEquals(
            AcceptedPlan(
                "h1",
                "Money back",
                "default",
                listOf(
                    AcceptedRepo("https://github.com/acme/api", listOf("It refunds"), "", ""),
                    AcceptedRepo("https://github.com/acme/new", listOf("It shows", "It hides"), "bun test", "bun"),
                ),
            ),
            edited.toAccept(),
        )
    }

    @Test
    fun `there is nothing to accept without a doc or a repo`() {
        assertNull(PlanDraft(plan.copy(hash = null)).toAccept())
        assertNull(PlanDraft(plan.copy(repos = emptyList())).toAccept())
    }

    @Test
    fun `the plan can be reviewed once there is a doc and the run isn't ending`() {
        val written = ShapingDoc("# Refunds", "h1")
        assertTrue(canBuild(ShapingDetail(shapingRun(), written)))
        assertFalse(canBuild(ShapingDetail(shapingRun())))
        assertFalse(canBuild(ShapingDetail(shapingRun(workspaceStatus = "archiving"), written)))
        assertFalse(canBuild(ShapingDetail(shapingRun(status = "done"), written)))
        assertTrue(isFinishing(shapingRun(workspaceStatus = "archiving")))
        assertFalse(isFinishing(shapingRun(workspaceStatus = "archiving").copy(workspaceError = "busy")))
    }

    @Test
    fun `a missing doc says why`() {
        assertEquals("The session writes the requirements here as you talk.", noDoc(ShapingDetail(shapingRun())))
        assertEquals("The run finished without a requirements doc.", noDoc(ShapingDetail(shapingRun(status = "done"))))
        assertEquals("too big", noDoc(ShapingDetail(shapingRun(), ShapingDoc(problem = "too big"))))
    }

    @Test
    fun `a long doc is shown in pieces that lose nothing`() {
        val doc = (1..120).joinToString("\n") { "line $it" } + "\n\n"
        assertEquals(3, docChunks(doc).size)
        assertEquals(doc, docChunks(doc).joinToString("\n"))

        val longLine = "x".repeat(25_000)
        assertEquals(listOf(10_000, 10_000, 5_000), docChunks(longLine).map { it.length })
        assertEquals(longLine, docChunks(longLine).joinToString(""))
        assertEquals("an emoji isn't cut in two", listOf(9_999, 3), docChunks("x".repeat(9_999) + "🎉x").map { it.length })
    }
}
