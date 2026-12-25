package dev.yarvis.android.ui.factory

import dev.yarvis.android.api.NewFactoryRun
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class QueueFormTest {
    private val lines = listOf(line("main", repos = listOf("r2", "r3")), line("docs", repos = listOf("r1")))
    private val repos = listOf(repo("r1"), repo("r2"), repo("r3"))

    @Test
    fun `it starts on the first line and its first repo, and the repos follow the line`() {
        val form = QueueForm().withNumber("12")
        assertEquals(NewFactoryRun("main", "r2", number = 12), form.toSend(lines, repos))

        val picked = form.copy(repoId = "r3")
        assertEquals("r3", picked.repo(lines, repos)?.id)
        val docs = picked.copy(lineId = "docs")
        assertEquals(listOf("r1"), docs.repoChoices(lines, repos).map { it.id })
        assertEquals(NewFactoryRun("docs", "r1", number = 12), docs.toSend(lines, repos))
    }

    @Test
    fun `nothing is sent without a line, a repo, a number or a title`() {
        assertNull(QueueForm().withNumber("12").toSend(emptyList(), repos))
        assertNull(QueueForm().withNumber("12").toSend(lines, emptyList()))
        assertNull(QueueForm().toSend(lines, repos))
        assertNull(QueueForm(kind = TicketKind.Description, title = "  ", description = "x").toSend(lines, repos))
    }

    @Test
    fun `a description sends its title and text and no number`() {
        val form = QueueForm(kind = TicketKind.Description, number = "12", title = "Add dark mode")
        assertEquals(NewFactoryRun("main", "r2", title = "Add dark mode", description = ""), form.toSend(lines, repos))
    }

    @Test
    fun `the fields hold to the server's limits, and clearing keeps the choices`() {
        assertEquals("12", QueueForm().withNumber("#1a2").number)
        assertEquals(256, QueueForm().withTitle("x".repeat(300)).title.length)
        assertEquals(65_536, QueueForm().withDescription("x".repeat(70_000)).description.length)

        val form = QueueForm("docs", "r1", TicketKind.Description, "1", "t", "d")
        assertEquals(QueueForm("docs", "r1", TicketKind.Description), form.cleared())
    }
}
