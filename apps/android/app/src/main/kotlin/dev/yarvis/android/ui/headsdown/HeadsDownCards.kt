package dev.yarvis.android.ui.headsdown

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedCard
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import dev.yarvis.android.api.AttentionItem
import dev.yarvis.android.api.AttentionNavTarget
import dev.yarvis.android.api.HeadsDownAnswer
import dev.yarvis.android.api.HeadsDownQuestion
import dev.yarvis.android.ui.Amber
import dev.yarvis.android.ui.tasks.Chip
import dev.yarvis.android.ui.tools.PromptToolTags
import dev.yarvis.android.ui.workspaces.openUrl

/**
 * One thing heads-down mode is waiting on the user for. An approval shows the
 * exact call it would make, since approving lets that call, and only that one,
 * run. A held merge shows the PR's open feedback too.
 */
@Composable
internal fun QuestionCard(
    question: HeadsDownQuestion,
    review: MergeReview?,
    page: HeadsDownPage,
    armed: Boolean,
    links: WorkspaceLinks,
    viewModel: HeadsDownViewModel,
) {
    val key = ActionKey.question(question.id)
    val enabled = armed && key !in page.busy
    val draft = page.drafts[key].orEmpty()
    val onDraft = { text: String -> viewModel.setDraft(key, text.take(MAX_ANSWER_CHARS)) }
    val content = remember(question, review, links) { questionCardContent(question, review, links.names) }
    OutlinedCard(Modifier.fillMaxWidth()) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            CardContent(content, links)
            if (review == null) {
                questionMcpTool(question)?.let { page.promptTools[it] }?.let { prompt ->
                    PromptToolTags(prompt, armed, { viewModel.setToolRisk(question, it) }, { viewModel.setToolTrust(question, it) })
                }
            }
            when {
                review != null -> MergeReviewActions(question, review, draft, onDraft, enabled, content.canApprove, viewModel)
                question.kind == "approval" -> ApprovalActions(question, canAlwaysAllow(question, page.alwaysAsking), draft, onDraft, enabled, viewModel)
                else -> QuestionActions(question, draft, onDraft, enabled, viewModel)
            }
            ErrorText(page.actionErrors[key])
            TextButton(enabled = enabled, onClick = { viewModel.dismiss(question) }) { Text("Dismiss") }
        }
    }
}

@Composable
private fun CardLabel(text: String) = Text(text, style = MaterialTheme.typography.labelMedium, color = Amber)

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun QuestionActions(
    question: HeadsDownQuestion,
    draft: String,
    onDraft: (String) -> Unit,
    enabled: Boolean,
    viewModel: HeadsDownViewModel,
) {
    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        for (option in question.options) {
            OutlinedButton(enabled = enabled, onClick = { viewModel.answer(question, HeadsDownAnswer(choice = option)) }) { Text(option) }
        }
    }
    OutlinedTextField(
        value = draft,
        onValueChange = onDraft,
        placeholder = { Text("Or answer in your own words") },
        modifier = Modifier.fillMaxWidth(),
    )
    Button(enabled = enabled && draft.isNotBlank(), onClick = { viewModel.answer(question, HeadsDownAnswer(answer = draft.trim())) }) {
        Text("Answer")
    }
}

@Composable
private fun CardContent(content: QuestionCardContent, links: WorkspaceLinks) {
    CardLabel(content.label)
    MentionText(content.question, links, style = MaterialTheme.typography.bodyLarge)
    content.situation?.let { MentionText(it, links, style = MaterialTheme.typography.bodySmall, color = muted) }
    content.workspace?.let { Note("Workspace: $it") }
    content.review?.let { review ->
        review.instruction?.let {
            Note("It would send this to the workspace's session:")
            CodeBlock(it)
        }
        review.unchecked?.let { Text("It couldn't check the PR for open review feedback: $it", style = MaterialTheme.typography.bodyMedium) }
        review.prs.forEach { PrFeedbackView(it) }
    }
    content.call?.let { Note(it) }
    content.arguments?.let { ArgumentsBlock(it) }
    content.decision?.let { Note(it) }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun ApprovalActions(
    question: HeadsDownQuestion,
    canAllow: Boolean,
    draft: String,
    onDraft: (String) -> Unit,
    enabled: Boolean,
    viewModel: HeadsDownViewModel,
) {
    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        OutlinedButton(enabled = enabled, onClick = { viewModel.answer(question, denial(draft)) }) {
            Text(if (draft.isBlank()) "Deny" else "Deny with directions")
        }
        if (canAllow) {
            OutlinedButton(enabled = enabled, onClick = { viewModel.allowTool(question) }) {
                Text("Always allow this tool in heads-down mode")
            }
            OutlinedButton(enabled = enabled, onClick = { viewModel.allowTool(question, inChatToo = true) }) {
                Text("Always allow in heads-down mode and chat")
            }
        }
        Button(enabled = enabled, onClick = { viewModel.answer(question, HeadsDownAnswer(choice = "approve")) }) { Text("Approve this call") }
    }
    Directions("If you deny it, what should heads down do instead? (optional)", draft, onDraft)
}

@Composable
private fun Directions(placeholder: String, draft: String, onDraft: (String) -> Unit) {
    OutlinedTextField(value = draft, onValueChange = onDraft, placeholder = { Text(placeholder) }, modifier = Modifier.fillMaxWidth())
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun MergeReviewActions(
    question: HeadsDownQuestion,
    review: MergeReview,
    draft: String,
    onDraft: (String) -> Unit,
    enabled: Boolean,
    canApprove: Boolean,
    viewModel: HeadsDownViewModel,
) {
    Directions("If you don't approve, what should heads down do instead? (optional)", draft, onDraft)
    FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        OutlinedButton(enabled = enabled, onClick = { viewModel.denyMerge(question, review, draft) }) { Text(review.denyLabel) }
        Button(enabled = enabled && canApprove, onClick = { viewModel.answer(question, HeadsDownAnswer(choice = "approve")) }) {
            Text(review.approveLabel)
        }
    }
}

@Composable
private fun PrFeedbackView(pr: PrFeedback) {
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        Text("${pr.repo}#${pr.number}", style = MaterialTheme.typography.titleMedium)
        pr.title?.takeIf { it.isNotEmpty() }?.let { Text("PR title: $it", style = MaterialTheme.typography.bodyMedium) }
        Note(pr.handoffNote)
        if (pr.changesRequestedBy.isNotEmpty()) {
            Note("Changes requested by ${pr.changesRequestedBy.joinToString(", ")}", color = MaterialTheme.colorScheme.error)
        }
        for (thread in pr.threads) {
            Column(Modifier.padding(start = 8.dp)) {
                Note(thread.heading)
                Text(thread.body, style = MaterialTheme.typography.bodyMedium)
            }
        }
        pr.moreThreadsNote?.let { Note(it) }
    }
}

/** A merge a pass made, or an instruction it sent that mentions merging. It doesn't wait on the user; this makes sure they notice it. */
@OptIn(ExperimentalLayoutApi::class)
@Composable
internal fun MergeAlertCard(
    item: AttentionItem,
    merge: MergeAnnouncement,
    page: HeadsDownPage,
    armed: Boolean,
    links: WorkspaceLinks,
    viewModel: HeadsDownViewModel,
) {
    val key = ActionKey.merge(item.id)
    val enabled = armed && key !in page.busy
    val context = LocalContext.current
    OutlinedCard(Modifier.fillMaxWidth()) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            CardLabel(merge.heading)
            Text(merge.label, style = MaterialTheme.typography.titleMedium)
            merge.title?.takeIf { it.isNotEmpty() }?.let { Text("PR title: $it", style = MaterialTheme.typography.bodyMedium) }
            Chip(
                mergeRiskLabel(merge.risk),
                when (merge.risk) {
                    "high" -> MaterialTheme.colorScheme.error
                    "medium" -> Amber
                    "low" -> Emerald
                    else -> muted
                },
            )
            Text(merge.why, style = MaterialTheme.typography.bodyMedium)
            ErrorText(page.actionErrors[key])
            FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                val url = merge.url
                val target = item.target
                if (url != null) {
                    OutlinedButton(enabled = enabled, onClick = { openUrl(context, url) }) { Text("Open PR") }
                } else if (target is AttentionNavTarget.Workspace) {
                    val name = links.names[target.workspaceId.lowercase()] ?: "Workspace"
                    OutlinedButton(enabled = enabled, onClick = { links.open(target.workspaceId, name) }) { Text("Open workspace") }
                }
                Button(enabled = enabled, onClick = { viewModel.acknowledgeMerge(item) }) { Text("Got it") }
            }
        }
    }
}
