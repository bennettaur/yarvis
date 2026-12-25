package dev.yarvis.android.ui.factory

import dev.yarvis.android.api.FactoryLine
import dev.yarvis.android.api.NewFactoryRun
import dev.yarvis.android.api.Repo

enum class TicketKind(val label: String) {
    Issue("GitHub issue"),
    Description("Description"),
}

/**
 * The form that queues a ticket. Until the user picks, it queues on the first
 * line, for the first of that line's repos.
 */
data class QueueForm(
    val lineId: String = "",
    val repoId: String = "",
    val kind: TicketKind = TicketKind.Issue,
    val number: String = "",
    val title: String = "",
    val description: String = "",
) {
    fun withNumber(text: String) = copy(number = text.filter { it in '0'..'9' })

    fun withTitle(text: String) = copy(title = text.take(MAX_TITLE))

    fun withDescription(text: String) = copy(description = text.take(MAX_DESCRIPTION))

    fun line(lines: List<FactoryLine>): FactoryLine? = lines.find { it.id == lineId } ?: lines.firstOrNull()

    /** A line only builds in its own repos, so the repo list follows the line. */
    fun repoChoices(lines: List<FactoryLine>, repos: List<Repo>): List<Repo> {
        val line = line(lines) ?: return emptyList()
        return repos.filter { it.id in line.repos }
    }

    fun repo(lines: List<FactoryLine>, repos: List<Repo>): Repo? {
        val choices = repoChoices(lines, repos)
        return choices.find { it.id == repoId } ?: choices.firstOrNull()
    }

    /** What Queue sends, or null while there isn't enough to send. */
    fun toSend(lines: List<FactoryLine>, repos: List<Repo>): NewFactoryRun? {
        val line = line(lines) ?: return null
        val repo = repo(lines, repos) ?: return null
        return when (kind) {
            TicketKind.Issue -> number.toLongOrNull()?.let { NewFactoryRun(line.id, repo.id, number = it) }
            TicketKind.Description ->
                if (title.isBlank()) null else NewFactoryRun(line.id, repo.id, title = title, description = description)
        }
    }

    /** Empties what was queued and keeps the line, repo and kind for the next one. */
    fun cleared() = copy(number = "", title = "", description = "")

    companion object {
        /** The server's limits, which are GitHub's for an issue. */
        const val MAX_TITLE = 256
        const val MAX_DESCRIPTION = 65_536
    }
}
