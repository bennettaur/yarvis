package dev.yarvis.android.ui.factory

import dev.yarvis.android.api.FactoryInFlight
import dev.yarvis.android.api.FactoryLine
import dev.yarvis.android.api.FactoryPrReview
import dev.yarvis.android.api.FactoryRequest
import dev.yarvis.android.api.FactoryRequestOption
import dev.yarvis.android.api.FactoryRun
import dev.yarvis.android.api.FactoryTicket
import dev.yarvis.android.api.Repo

fun run(
    id: String = "f1",
    status: String = "building",
    stage: String? = null,
    lineId: String? = "main",
    lineName: String? = "Main",
) = FactoryRun(
    id = id,
    repoOwner = "acme",
    repoName = "widget",
    sourceKind = "github_issue",
    sourceNumber = 7,
    sourceTitle = "Ship it",
    lineId = lineId,
    lineName = lineName,
    status = status,
    stage = stage,
)

fun ticket(id: String, repo: String = id, status: String = "build", criteria: List<String> = emptyList()) =
    FactoryTicket(id = id, repoId = "repo-$repo", repoOwner = "acme", repoName = repo, status = status, criteria = criteria)

fun prReview(round: Int, ticketId: String? = null) = FactoryPrReview("r$round", ticketId, round, prNumber = 4, verdict = "fix")

fun request(
    id: String = "q1",
    purpose: String = "question",
    kind: String = "question",
    options: List<String> = emptyList(),
    runId: String = "f1",
    ticketId: String? = null,
) = FactoryRequest(
    id = id,
    runId = runId,
    ticketId = ticketId,
    kind = kind,
    status = "open",
    title = "Title $id",
    purpose = purpose,
    options = options.map { FactoryRequestOption(it) },
    createdAt = "2026-12-13T10:00:00Z",
    repoOwner = "acme",
    repoName = "widget",
    sourceTitle = "Ship it",
)

fun line(id: String, repos: List<String> = emptyList(), limit: Int = 1, mode: String = "hold") =
    FactoryLine(id, id.replaceFirstChar { it.uppercase() }, repos, FactoryInFlight(limit, mode))

fun repo(id: String, name: String = id) = Repo(id, name, "acme", name)
