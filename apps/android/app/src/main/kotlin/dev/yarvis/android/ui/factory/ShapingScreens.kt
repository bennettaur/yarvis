package dev.yarvis.android.ui.factory

import android.content.ClipData
import android.content.ClipboardManager
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedCard
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInRoot
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import com.mikepenz.markdown.m3.Markdown
import com.mikepenz.markdown.model.rememberMarkdownState
import dev.yarvis.android.api.PtyIds
import dev.yarvis.android.api.ShapingDetail
import dev.yarvis.android.api.ShapingRun
import dev.yarvis.android.ui.Amber
import dev.yarvis.android.ui.approvals.APPROVAL_ARMING_MS
import dev.yarvis.android.ui.artifacts.ModelLinks
import dev.yarvis.android.ui.chat.relativeTime
import dev.yarvis.android.ui.headsdown.rememberArmed
import dev.yarvis.android.ui.workspaces.TerminalTarget
import java.time.Instant

/** The Factory page's part that starts shaping runs and lists them. */
internal fun LazyListScope.shaping(state: FactoryState, viewModel: FactoryViewModel, onOpen: (runId: String) -> Unit) {
    item(key = "shaping") { ShapingFormFields(state, viewModel) }
    items(state.shaping, key = { "shaping:${it.id}" }) { run ->
        Row(
            Modifier.fillMaxWidth().clickable { onOpen(run.id) }.padding(horizontal = 16.dp, vertical = 12.dp),
            horizontalArrangement = Arrangement.spacedBy(12.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(run.title, maxLines = 1, overflow = TextOverflow.Ellipsis, modifier = Modifier.weight(1f))
            Muted(shapingWhen(run))
        }
        HorizontalDivider()
    }
}

private fun shapingWhen(run: ShapingRun): String =
    if (isActive(run)) {
        "started ${relativeTime(run.createdAt, Instant.now())}"
    } else {
        "finished ${run.finishedAt?.let { relativeTime(it, Instant.now()) }.orEmpty()}"
    }

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun ShapingFormFields(state: FactoryState, viewModel: FactoryViewModel) {
    val form = state.shapingForm
    Column(Modifier.padding(horizontal = 16.dp, vertical = 16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Text("Shape an idea", style = MaterialTheme.typography.titleSmall)
        Muted("Work out the requirements with a Claude Code session that has your own tools. No line or repo needed.")
        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            for (kind in ShapingKind.entries) {
                FilterChip(
                    selected = kind == form.kind,
                    onClick = { viewModel.editShapingForm { it.copy(kind = kind) } },
                    label = { Text(kind.label) },
                )
            }
        }
        Muted(form.kind.hint)
        OutlinedTextField(
            value = form.title,
            onValueChange = { text -> viewModel.editShapingForm { it.withTitle(text) } },
            label = { Text("Title") },
            placeholder = { Text("A short name for it") },
            singleLine = true,
            modifier = Modifier.fillMaxWidth(),
        )
        OutlinedTextField(
            value = form.pitch,
            onValueChange = { text -> viewModel.editShapingForm { it.withPitch(text) } },
            label = { Text("What you have in mind") },
            placeholder = { Text("What you have in mind, in your own words. Links are welcome.") },
            minLines = 3,
            maxLines = 10,
            modifier = Modifier.fillMaxWidth(),
        )
        Button(onClick = viewModel::startShaping, enabled = !state.busy && form.toSend() != null) { Text("Start") }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun ShapingRunScreen(
    viewModel: ShapingRunViewModel,
    onOpenTerminal: (TerminalTarget) -> Unit,
    onOpenWorkspace: (workspaceId: String) -> Unit,
    onOpenBuild: (factoryRunId: String) -> Unit,
    onReviewPlan: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    LifecycleResumeEffect(viewModel) {
        viewModel.resume()
        onPauseOrDispose { viewModel.pause() }
    }
    Column(modifier.fillMaxSize().imePadding()) {
        PageErrors(listOfNotNull(state.loadError), state.actionError, onDismiss = viewModel::dismissActionError)
        PullToRefreshBox(
            isRefreshing = state.refreshing,
            onRefresh = viewModel::refresh,
            modifier = Modifier.weight(1f).fillMaxWidth(),
        ) {
            LazyColumn(Modifier.fillMaxSize(), contentPadding = PaddingValues(start = 16.dp, end = 16.dp, bottom = 24.dp)) {
                if (state.loading) item(key = "loading") { LinearProgressIndicator(Modifier.fillMaxWidth()) }
                val detail = state.detail ?: return@LazyColumn
                item(key = "header") {
                    ShapingHeader(detail, state, viewModel, onOpenTerminal, onOpenWorkspace, onOpenBuild, onReviewPlan)
                }
                item(key = "doc") { Requirements(detail, state, viewModel) }
            }
        }
    }
    val detail = state.detail
    if (state.confirmingFinish && detail != null) {
        AlertDialog(
            onDismissRequest = viewModel::cancelFinish,
            title = { Text("Finish this run?") },
            text = { Text(finishWarning(detail)) },
            confirmButton = {
                TextButton(onClick = viewModel::confirmFinish) { Text("Finish", color = MaterialTheme.colorScheme.error) }
            },
            dismissButton = { TextButton(onClick = viewModel::cancelFinish) { Text("Cancel") } },
        )
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun ShapingHeader(
    detail: ShapingDetail,
    state: ShapingRunState,
    viewModel: ShapingRunViewModel,
    onOpenTerminal: (TerminalTarget) -> Unit,
    onOpenWorkspace: (String) -> Unit,
    onOpenBuild: (String) -> Unit,
    onReviewPlan: () -> Unit,
) {
    val run = detail.run
    val workspaceId = run.workspaceId
    val editing = state.edit != null
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Text(run.title, style = MaterialTheme.typography.titleMedium)
        run.workspaceError?.let { Text(it, color = MaterialTheme.colorScheme.error) }
        if (isActive(run)) {
            FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                if (state.sessionLive && workspaceId != null) {
                    Button(onClick = { onOpenTerminal(TerminalTarget(PtyIds.agent(workspaceId), run.title, null)) }) {
                        Text("Open session")
                    }
                }
                if (workspaceId != null) OutlinedButton(onClick = { onOpenWorkspace(workspaceId) }) { Text("Open workspace") }
                if (run.workspaceStatus != "archiving") {
                    OutlinedButton(onClick = onReviewPlan, enabled = !editing && canBuild(detail)) { Text("Build it") }
                }
                OutlinedButton(onClick = viewModel::askToFinish, enabled = !editing && !state.busy && !isFinishing(run)) {
                    Text(if (isFinishing(run)) "Finishing…" else "Finish")
                }
            }
            if (editing) Muted("Save or cancel your edit first")
            if (!state.sessionLive) Muted(noSession(run))
        } else {
            SpokenText("What you said", run.pitch)
        }
        if (detail.builds.isNotEmpty()) {
            Text("Builds", style = MaterialTheme.typography.titleSmall)
            FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                for (build in detail.builds) {
                    OutlinedButton(onClick = { onOpenBuild(build.id) }) { Text("${build.repo}: ${words(build.status)}") }
                }
            }
        }
    }
}

@Composable
private fun Requirements(detail: ShapingDetail, state: ShapingRunState, viewModel: ShapingRunViewModel) {
    val context = LocalContext.current
    val content = detail.doc.content
    val edit = state.edit
    var copied by remember { mutableStateOf<String?>(null) }
    Column(Modifier.padding(top = 16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Text("Requirements", style = MaterialTheme.typography.titleSmall)
        if (edit != null) {
            if (state.changedSince) {
                Text(
                    "The session has changed the doc since you started editing, so this can't be saved. Copy what you need, " +
                        "cancel, and edit the new version.",
                    style = MaterialTheme.typography.bodySmall,
                    color = Amber,
                )
            }
            OutlinedTextField(
                value = edit.text,
                onValueChange = viewModel::editDoc,
                label = { Text("Requirements doc") },
                textStyle = MaterialTheme.typography.bodySmall.copy(fontFamily = FontFamily.Monospace),
                minLines = 10,
                maxLines = 20,
                modifier = Modifier.fillMaxWidth(),
            )
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Button(onClick = viewModel::saveEdit, enabled = !state.busy && !state.changedSince) { Text("Save") }
                OutlinedButton(onClick = viewModel::cancelEdit, enabled = !state.busy) { Text("Cancel") }
            }
        } else if (content != null) {
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedButton(onClick = {
                    context.getSystemService(ClipboardManager::class.java)?.setPrimaryClip(ClipData.newPlainText("Requirements", content))
                    copied = content
                }) { Text(if (copied == content) "Copied" else "Copy markdown") }
                if (detail.doc.hash != null) OutlinedButton(onClick = viewModel::startEdit) { Text("Edit") }
            }
            // The old text stays up while a change is parsed, so the reader keeps their place as the session writes.
            ModelLinks(untrusted = false, onOpenArtifact = null) { Markdown(rememberMarkdownState(content, retainState = true)) }
        } else {
            Muted(noDoc(detail))
        }
    }
}

@Composable
internal fun PlanReviewScreen(viewModel: PlanReviewViewModel, onAccepted: () -> Unit, onBack: () -> Unit, modifier: Modifier = Modifier) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    LaunchedEffect(state.accepted) { if (state.accepted) onAccepted() }
    val draft = state.draft
    val doc = remember(draft?.plan) { docChunks(showInvisible(draft?.plan?.doc.orEmpty())) }
    // An approval banner above the page moves the button when it comes or goes.
    var pageTop by remember { mutableFloatStateOf(0f) }
    // Waits after a plan loads too, so a tap meant for the last one can't accept this one.
    val armed = rememberArmed(listOf(draft?.plan, state.loadError, state.actionError, state.busy, pageTop), APPROVAL_ARMING_MS)
    Column(modifier.onGloballyPositioned { pageTop = it.positionInRoot().y }.fillMaxSize().imePadding()) {
        PageErrors(listOfNotNull(state.loadError), state.actionError, onDismiss = viewModel::dismissActionError)
        if (state.busy) LinearProgressIndicator(Modifier.fillMaxWidth())
        LazyColumn(Modifier.weight(1f).fillMaxWidth(), contentPadding = PaddingValues(start = 16.dp, end = 16.dp, bottom = 24.dp)) {
            item(key = "intro") { PlanIntro(draft, state.busy, viewModel, onBack) }
            if (draft == null) return@LazyColumn
            items(draft.repos, key = { "repo:${it.key}" }) { repo ->
                RepoFields(repo, onChange = { next -> viewModel.edit { it.edit(next) } }, onDrop = { viewModel.edit { it.drop(repo) } })
            }
            item(key = "doc") {
                Column(Modifier.padding(top = 16.dp, bottom = 4.dp)) {
                    Muted("The requirements, which every build gets as text to read")
                    HiddenWarning(draft.plan.doc.orEmpty())
                }
            }
            itemsIndexed(doc, key = { i, _ -> "doc:$i" }) { _, chunk ->
                Text(chunk, style = MaterialTheme.typography.bodySmall, fontFamily = FontFamily.Monospace)
            }
            item(key = "accept") {
                Button(
                    onClick = viewModel::accept,
                    enabled = armed && !state.busy && draft.toAccept() != null,
                    modifier = Modifier.padding(top = 16.dp),
                ) { Text(if (state.busy) "Working…" else "Accept and build") }
            }
        }
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun PlanIntro(draft: PlanDraft?, busy: Boolean, viewModel: PlanReviewViewModel, onBack: () -> Unit) {
    Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
        FlowRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            OutlinedButton(onClick = viewModel::load, enabled = !busy) { Text("Load the latest") }
            OutlinedButton(onClick = onBack, enabled = !busy) { Text("Back to the session") }
        }
        Muted(
            "Accepting starts one run with a build for each repo below, and approves the criteria. Each build opens its own draft " +
                "PR, which you merge unless the line does. On a public repo the title and criteria are public once the PR opens.",
        )
        if (draft == null) return@Column
        draft.plan.problem?.let { Text(it, style = MaterialTheme.typography.bodySmall, color = Amber) }
        PlanField("Title", draft.title, { text -> viewModel.edit { it.copy(title = text) } }, singleLine = true)
        Choice("Line", draft.lines, draft.line, { it.name }, { line -> viewModel.edit { it.copy(lineId = line.id) } })
        if (draft.repos.isEmpty()) {
            Text(
                "The plan names no repos. Ask the session to write the plan, then load the latest.",
                style = MaterialTheme.typography.bodySmall,
                color = Amber,
            )
        }
    }
}

@Composable
private fun RepoFields(repo: RepoDraft, onChange: (RepoDraft) -> Unit, onDrop: () -> Unit) {
    OutlinedCard(Modifier.fillMaxWidth().padding(top = 12.dp)) {
        Column(Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(showInvisible(repo.name), style = MaterialTheme.typography.titleSmall, modifier = Modifier.weight(1f))
                TextButton(onClick = onDrop) { Text("Drop") }
            }
            PlanField("Acceptance criteria, one per line", repo.criteria, { onChange(repo.copy(criteria = it)) })
            if (repo.registered != null) {
                Muted("Already in Yarvis. It keeps the settings you gave it.")
            } else {
                Text(
                    "New to Yarvis. Accepting registers it. Its CLAUDE.md, skills and agents load in the sessions that build it, " +
                        "and builders follow the text below as your own instructions.",
                    style = MaterialTheme.typography.bodySmall,
                    color = Amber,
                )
                PlanField("Clone URL", repo.cloneUrl, { onChange(repo.copy(cloneUrl = it)) }, singleLine = true)
                PlanField("How to build and test it", repo.buildAndTest, { onChange(repo.copy(buildAndTest = it)) })
                PlanField("Tools for it", repo.tooling, { onChange(repo.copy(tooling = it)) })
            }
        }
    }
}

/** As tall as its text, so blank lines can't push part of it out of sight. */
@Composable
private fun PlanField(label: String, value: String, onChange: (String) -> Unit, singleLine: Boolean = false) {
    Column {
        OutlinedTextField(
            value = value,
            onValueChange = { onChange(if (singleLine) it.replace("\n", "") else it) },
            label = { Text(label) },
            minLines = if (singleLine) 1 else 3,
            modifier = Modifier.fillMaxWidth(),
        )
        HiddenWarning(value)
    }
}
