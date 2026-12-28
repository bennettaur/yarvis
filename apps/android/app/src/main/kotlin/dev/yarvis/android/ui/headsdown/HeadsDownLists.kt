package dev.yarvis.android.ui.headsdown

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedCard
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.State
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import dev.yarvis.android.api.ConversationEntry
import dev.yarvis.android.api.ConversationMessage
import dev.yarvis.android.api.HeadsDownMessage
import dev.yarvis.android.api.HeadsDownPass
import dev.yarvis.android.api.HeadsDownQuestion
import dev.yarvis.android.api.PassMessage
import dev.yarvis.android.api.ReviewStream
import dev.yarvis.android.api.WorkStream
import dev.yarvis.android.api.WorkStreamLink
import dev.yarvis.android.api.WorkStreamShip
import dev.yarvis.android.ui.Amber
import dev.yarvis.android.ui.chat.ToolActivityList
import dev.yarvis.android.ui.tasks.Chip
import dev.yarvis.android.ui.workspaces.openUrl
import kotlinx.serialization.json.JsonNull

// ---- work streams ----

@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun StreamCard(stream: WorkStream, page: HeadsDownPage, armed: Boolean, links: WorkspaceLinks, viewModel: HeadsDownViewModel) {
    val key = ActionKey.stream(stream.id)
    val enabled = armed && key !in page.busy
    val paused = stream.pausedAt != null
    val small = MaterialTheme.typography.bodySmall
    Card(Modifier.fillMaxWidth()) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            FlowRow(horizontalArrangement = Arrangement.spacedBy(6.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                Chip(
                    streamStatusLabel(stream.status),
                    when (stream.status) {
                        "active" -> Emerald
                        "waiting-on-user" -> Amber
                        else -> muted
                    },
                )
                if (paused) Chip("Paused", Sky)
                if (stream.kind == "watch") Chip("Watch", Violet)
                Chip(stream.priority.uppercase(), muted)
            }
            Text(stream.title, style = MaterialTheme.typography.titleSmall)
            watchLine(stream)?.let { Note(it, color = Violet) }
            stream.ship?.let { ShipStages(it) }
            if (isShipping(stream)) SafeToShipRow(stream, enabled, viewModel)
            stream.waitingOn?.takeIf { it.isNotEmpty() }?.let { MentionText("Waiting on: $it", links, style = small, color = Amber) }
            stream.nextAction?.takeIf { it.isNotEmpty() }?.let { MentionText("Next: $it", links, style = small, color = muted) }
            if (stream.wakeAt != null && isSnoozed(stream)) Note("Not before ${dateAndTime(stream.wakeAt)}")
            stream.links.forEach { StreamLink(it, links) }
            ErrorText(page.actionErrors[key])
            Row {
                TextButton(enabled = enabled, onClick = { viewModel.setStreamPaused(stream, !paused) }) { Text(if (paused) "Resume" else "Pause") }
                TextButton(enabled = enabled, onClick = { viewModel.setStreamStatus(stream, "done") }) { Text("Done") }
                TextButton(enabled = enabled, onClick = { viewModel.setStreamStatus(stream, "dropped") }) { Text("Drop") }
            }
            StreamComments(stream, page, armed, viewModel)
        }
    }
}

/** A ship stream's stages in order: where it is, and how each finished one went. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun ShipStages(ship: WorkStreamShip) {
    FlowRow(
        Modifier.semantics { contentDescription = "Ship stages" },
        horizontalArrangement = Arrangement.spacedBy(4.dp),
        verticalArrangement = Arrangement.spacedBy(4.dp),
    ) {
        for (stage in shipStageChips(ship)) {
            Chip(
                stage.label,
                when (stage.tone) {
                    ShipTone.Failed -> MaterialTheme.colorScheme.error
                    ShipTone.Current -> Sky
                    ShipTone.Done -> Emerald
                    ShipTone.Skipped, ShipTone.Pending -> muted
                },
            )
        }
    }
    shipNotes(ship).forEach { Note(it) }
}

@Composable
private fun SafeToShipRow(stream: WorkStream, enabled: Boolean, viewModel: HeadsDownViewModel) {
    val ship = stream.ship ?: return
    val safe = ship.safeToShip
    Note("${ship.repo}#${ship.number}")
    Row(verticalAlignment = Alignment.CenterVertically) {
        if (safe != null) {
            Chip("Safe to ship at ${safe.headSha.take(7)}", Emerald)
            TextButton(enabled = enabled, onClick = { viewModel.unmarkSafe(stream) }) { Text("Unmark") }
        } else {
            TextButton(enabled = enabled, onClick = { viewModel.askToMarkSafe(stream) }) { Text("Mark safe to ship") }
        }
    }
}

/** Asks before marking the PR safe to ship, naming the commit the mark is for. */
@Composable
internal fun SafeToShipDialog(head: HeadToMark, viewModel: HeadsDownViewModel) {
    val context = LocalContext.current
    ConfirmDialog(
        safeToShipQuestion(head.ship, head.sha),
        "Mark safe to ship",
        onConfirm = { viewModel.markSafe(head) },
        onDismiss = viewModel::dropHeadToMark,
        // It opens after a read, so a tap already on its way mustn't confirm it.
        armed = rememberArmed(head, MERGE_ARMING_MS),
        link = prCommitUrl(head.ship, head.sha)?.let { DialogLink("View commit ${head.sha.take(7)}") { openUrl(context, it) } },
    )
}

/** A PR or ticket opens in the browser, and a workspace the user has on its tab. The rest are only named. */
@Composable
internal fun StreamLink(link: WorkStreamLink, links: WorkspaceLinks) {
    val context = LocalContext.current
    val workspaceId = link.ref.workspaceId?.lowercase()
    val workspaceName = links.names[workspaceId]
    val url = link.ref.url
    val open: (() -> Unit)? = when {
        link.ref.kind == "workspace" && workspaceId != null && workspaceName != null -> {
            { links.open(workspaceId, workspaceName) }
        }
        link.ref.kind in setOf("pr", "ticket") && url != null -> {
            { openUrl(context, url) }
        }
        else -> null
    }
    Text(
        linkLabel(link, links.names),
        style = MaterialTheme.typography.bodySmall,
        color = if (open != null) MaterialTheme.colorScheme.primary else muted,
        modifier = if (open != null) Modifier.clickable(onClick = open).padding(vertical = 6.dp) else Modifier,
    )
}

/** What the user told heads-down mode about one work stream, and a box to add to it. */
@Composable
private fun StreamComments(stream: WorkStream, page: HeadsDownPage, armed: Boolean, viewModel: HeadsDownViewModel) {
    val key = ActionKey.comment(stream.id)
    val enabled = armed && key !in page.busy
    for (comment in stream.comments) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Note("${dateAndTime(comment.createdAt)} · ${commentReadState(comment, stream.pausedAt != null)}", Modifier.weight(1f))
            if (comment.seenAt == null) {
                TextButton(enabled = enabled, onClick = { viewModel.deleteComment(stream, comment) }) { Text("Delete") }
            }
        }
        Text(comment.body, style = MaterialTheme.typography.bodySmall)
    }
    val draft = page.drafts[key]
    if (draft == null) {
        TextButton(onClick = { viewModel.setDraft(key, "") }) { Text("Add a comment") }
    } else {
        OutlinedTextField(
            value = draft,
            onValueChange = { viewModel.setDraft(key, it) },
            placeholder = { Text("e.g. Ask Sam to review this one") },
            modifier = Modifier.fillMaxWidth(),
        )
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Button(enabled = enabled && draft.isNotBlank(), onClick = { viewModel.send(key, stream) }) { Text("Send comment") }
            TextButton(enabled = enabled, onClick = { viewModel.dropDraft(key) }) { Text("Cancel") }
        }
    }
    ErrorText(page.actionErrors[key])
}

// ---- passes ----

/** The pass in flight, live, and the finished ones before it: the latest [limit], or all of them. */
internal fun LazyListScope.passes(
    page: HeadsDownPage,
    live: State<LivePass?>,
    links: WorkspaceLinks,
    viewModel: HeadsDownViewModel,
    limit: Int?,
) {
    sectionItem("passes", "What it has been doing")
    if (limit == null) {
        pageItem("scorecard") { WeeklyScorecard(page.scorecard, page.scorecardError, viewModel::loadScorecard) }
    }
    val finished = finishedPasses(page.passes.orEmpty())
    val shown = if (limit == null) finished else finished.take(limit)
    item(key = "live") {
        val pass = live.value
        when {
            pass != null -> PageBox { LivePassCard(pass, links) }
            finished.isEmpty() -> PageBox { Note(if (page.passes == null && page.loadError == null) "Loading…" else "No passes yet.") }
        }
    }
    items(shown, key = { "pass:${it.id}" }) { PageBox { PassCard(it, page.transcripts[it.id], links, viewModel) } }
    val hidden = finished.size - shown.size
    if (hidden > 0) {
        pageItem("earlier-passes") {
            TextButton(onClick = { viewModel.selectTab(HeadsDownTab.History) }) { Text(earlierPassesLabel(hidden)) }
        }
    }
}

@Composable
private fun LivePassCard(live: LivePass, links: WorkspaceLinks) {
    OutlinedCard(Modifier.fillMaxWidth()) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Text(
                "Working now" + if (live.activity.isNotEmpty()) " · ${toolCallCount(live.activity.size)}" else "",
                style = MaterialTheme.typography.labelLarge,
                color = MaterialTheme.colorScheme.primary,
            )
            live.errorLine?.let { Note(it, color = Amber) }
            if (live.thought.isNotBlank()) {
                Foldable("${if (live.isThinking) "Thinking:" else "Last thought:"} ${live.thoughtLine}", key = "thought:${live.passId}") {
                    Note(live.thought)
                }
            }
            if (live.activity.isNotEmpty()) ToolActivityList(live.activity, links.openArtifact)
            if (live.text.isNotEmpty()) PassMarkdown(live.text, links)
        }
    }
}

/** One finished pass: what it left, how it ended, and its transcript when opened. */
@Composable
private fun PassCard(pass: HeadsDownPass, transcript: PassTranscript?, links: WorkspaceLinks, viewModel: HeadsDownViewModel) {
    Card(Modifier.fillMaxWidth()) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Text(dateAndTime(pass.startedAt), style = MaterialTheme.typography.titleSmall)
            if (pass.error != null) Note("failed", color = MaterialTheme.colorScheme.error)
            listOfNotNull(describeCalls(pass), pass.usage?.let(::describeUsage)).takeIf { it.isNotEmpty() }?.let { Note(it.joinToString(" · ")) }
            describeSleep(pass)?.let { Note(it) }
            pass.notes?.takeIf { it.isNotEmpty() }?.let { PassMarkdown(it, links) }
            ErrorText(pass.error)
            for (call in pass.failedCalls) {
                Note((if (call.noResult) "? " else "✕ ") + describeFailedCall(call), color = if (call.noResult) Amber else muted)
            }
            pass.usage?.let { usage ->
                Foldable("What it used", key = "usage:${pass.id}") { Column { usageDetail(usage).forEach { Note(it) } } }
            }
            Foldable("What it did", key = "transcript:${pass.id}", onOpen = { viewModel.loadTranscript(pass.id) }) {
                TranscriptView(transcript) { messages ->
                    // The first message is the prompt the pass started from; the rest is what it did.
                    val replies = messages.filter { it.role == "assistant" }
                    if (replies.isEmpty()) Note("Nothing recorded for this pass.")
                    for (reply in replies) {
                        reply.toolCalls?.takeIf { it.isNotEmpty() }?.let { ToolActivityList(it, links.openArtifact) }
                        if (reply.content.isNotEmpty()) PassMarkdown(reply.content, links)
                    }
                }
            }
        }
    }
}

@Composable
private fun TranscriptView(transcript: PassTranscript?, content: @Composable (List<PassMessage>) -> Unit) {
    when (transcript) {
        null, PassTranscript.Loading -> Note("Loading…")
        is PassTranscript.Failed -> ErrorText(transcript.message)
        is PassTranscript.Loaded -> Column(verticalArrangement = Arrangement.spacedBy(6.dp)) { content(transcript.messages) }
    }
}

// ---- the conversation ----

internal fun LazyListScope.conversation(
    page: HeadsDownPage,
    live: State<LivePass?>,
    links: WorkspaceLinks,
    viewModel: HeadsDownViewModel,
) {
    sectionItem("conversation", "Conversation")
    val conversation = page.conversation
    pageItem("conversation-notes") {
        ErrorText(page.conversationError)
        if (conversation?.truncated == true) Note("Only the run's latest passes are shown. Its start is left out.")
        if (conversation?.entries.isNullOrEmpty() && live.value == null && page.conversationError == null) {
            Note(if (conversation != null) "Nothing said yet. Yarvis answers here as it works." else "Loading…")
        }
    }
    // Read inside each row, so a streamed token doesn't rebuild the list.
    items(conversation?.entries.orEmpty(), key = { "entry:${entryId(it)}" }) { entry ->
        if (!shownLive(entry, live.value?.passId)) PageBox { ConversationRow(entry, page, links, viewModel) }
    }
    item(key = "conversation-live") { live.value?.let { PageBox { LivePassCard(it, links) } } }
    pageItem("reply-box") {
        MessageBox(ActionKey.REPLY, "Reply, or ask it to find something out", page, viewModel)
        Note(replyHint(conversation), Modifier.padding(top = 6.dp))
    }
}

private fun entryId(entry: ConversationEntry): String =
    entry.type + ":" + (entry.message?.id ?: entry.question?.id ?: entry.pass?.id).orEmpty()

@Composable
private fun ConversationRow(entry: ConversationEntry, page: HeadsDownPage, links: WorkspaceLinks, viewModel: HeadsDownViewModel) {
    val message = entry.message
    when {
        entry.type == "user-message" && message != null -> UserSaid(message)
        entry.type == "yarvis-message" && message != null -> YarvisSaid(message, page, links, viewModel)
        entry.type == "question" && entry.question != null -> YarvisAsked(entry.question, links)
        entry.type == "pass-end" && entry.pass != null -> PassEnd(entry.pass, links)
    }
}

@Composable
private fun UserSaid(message: ConversationMessage) {
    Card(Modifier.fillMaxWidth().padding(start = 40.dp)) {
        Column(Modifier.padding(12.dp)) {
            val author = "You" + (message.streamTitle?.takeIf { it.isNotEmpty() }?.let { " on $it" } ?: "")
            Note("$author · ${dateAndTime(message.createdAt)} · ${messageReadState(message.seenAt)}")
            Text(message.body.orEmpty(), style = MaterialTheme.typography.bodyMedium)
        }
    }
}

@Composable
private fun YarvisSaid(message: ConversationMessage, page: HeadsDownPage, links: WorkspaceLinks, viewModel: HeadsDownViewModel) {
    Note("Yarvis · ${dateAndTime(message.createdAt)}")
    val passId = message.passId
    if (message.callCount > 0 && passId != null) {
        Foldable(describeCalls(message), key = "calls:${message.id}", onOpen = { viewModel.loadTranscript(passId) }) {
            TranscriptView(page.transcripts[passId]) { messages ->
                ToolActivityList(messages.firstOrNull { it.id == message.id }?.toolCalls.orEmpty(), links.openArtifact)
            }
        }
    }
    message.content?.takeIf { it.isNotEmpty() }?.let { PassMarkdown(it, links) }
}

/** Read-only: it is answered under Needs you. */
@Composable
private fun YarvisAsked(question: HeadsDownQuestion, links: WorkspaceLinks) {
    OutlinedCard(Modifier.fillMaxWidth()) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Note("${if (question.kind == "approval") "Yarvis asked for approval" else "Yarvis asked"} · ${dateAndTime(question.createdAt)}")
            PassMarkdown(question.question, links)
            Note(describeAnswer(question), color = if (question.status == "open") Amber else muted)
        }
    }
}

@Composable
private fun PassEnd(pass: HeadsDownPass, links: WorkspaceLinks) {
    pass.notes?.takeIf { it.isNotEmpty() }?.let { notes ->
        Foldable("Notes for the next pass", key = "notes:${pass.id}") { PassMarkdown(notes, links) }
    }
    ErrorText(pass.error?.let { "Pass failed: $it" })
    Note("Pass ended ${dateAndTime(pass.finishedAt ?: pass.startedAt)}" + (describeSleep(pass)?.let { " · $it" } ?: ""))
    HorizontalDivider(Modifier.padding(vertical = 4.dp))
}

// ---- messages, approvals and the review stream ----

/** A message the next pass reads: direction, new work, a standing instruction. */
@Composable
internal fun MessageBox(key: String, placeholder: String, page: HeadsDownPage, viewModel: HeadsDownViewModel) {
    val draft = page.drafts[key].orEmpty()
    OutlinedTextField(
        value = draft,
        onValueChange = { viewModel.setDraft(key, it) },
        placeholder = { Text(placeholder) },
        minLines = 2,
        modifier = Modifier.fillMaxWidth(),
    )
    Button(enabled = key !in page.busy && draft.isNotBlank(), onClick = { viewModel.send(key) }, modifier = Modifier.padding(top = 8.dp)) {
        Text("Send")
    }
    ErrorText(page.actionErrors[key])
}

@Composable
internal fun SentMessage(message: HeadsDownMessage) {
    Note("${dateAndTime(message.createdAt)} · ${messageReadState(message.seenAt)}")
    Text(message.body, style = MaterialTheme.typography.bodySmall)
}

/** A call the decision model approved on the user's behalf: the tool, when, why, and with what arguments. */
@Composable
internal fun AutoApprovalRow(approval: HeadsDownQuestion) {
    Text(approval.action.orEmpty(), style = MaterialTheme.typography.bodySmall, fontFamily = FontFamily.Monospace)
    approval.answer?.takeIf { it.isNotEmpty() }?.let { Note(it) }
    Foldable(approval.answeredAt?.let(::dateAndTime) ?: "Arguments", key = "approved:${approval.id}") {
        ArgumentsBlock(approval.toolArgs ?: JsonNull)
    }
}

/** The PRs review prep has ready or is preparing, and the backlog behind them. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun ReviewStreamList(stream: ReviewStream) {
    Text(reviewSummary(stream), style = MaterialTheme.typography.bodyMedium)
    for (slot in stream.slots) {
        FlowRow(Modifier.padding(vertical = 2.dp), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            Text(slot.pr, style = MaterialTheme.typography.bodySmall, fontFamily = FontFamily.Monospace)
            Note(reviewSlotLabel(slot.state))
            when (slot.risk) {
                "high" -> Chip("High risk", MaterialTheme.colorScheme.error)
                "medium" -> Chip("Medium risk", Amber)
                "low" -> Chip("Low risk", Emerald)
            }
        }
    }
    if (stream.backlog.isNotEmpty()) {
        Foldable("Backlog, next first", key = "review-backlog") {
            for (item in stream.backlog) {
                Note(item.pr + (item.backloggedAt?.let { " · added ${relativeToNow(it)}" } ?: ""))
            }
        }
    }
}
