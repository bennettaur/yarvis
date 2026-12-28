package dev.yarvis.android.ui.approvals

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModel
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import dev.yarvis.android.api.ReauthCancelledException
import dev.yarvis.android.api.ServerApproval
import dev.yarvis.android.data.AttentionRepository
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.launch

/** Answers server approvals from the banner shown over every page. */
class ApprovalBannerViewModel(private val repository: AttentionRepository, private val writes: CoroutineScope) : ViewModel() {
    private val _busy = MutableStateFlow(false)
    val busy: StateFlow<Boolean> = _busy.asStateFlow()

    private val _message = MutableStateFlow<String?>(null)
    val message: StateFlow<String?> = _message.asStateFlow()

    fun dismissMessage() {
        _message.value = null
    }

    /** One answer at a time, so a double tap can't answer twice. */
    fun answer(approval: ServerApproval, approve: Boolean, allowForSecs: Int?) {
        if (_busy.value) return
        _busy.value = true
        writes.launch {
            try {
                _message.value = repository.answerApproval(approval, approve, allowForSecs)
            } catch (e: CancellationException) {
                throw e
            } catch (_: ReauthCancelledException) {
                // The user closed the code prompt; nothing was sent.
            } catch (e: Exception) {
                _message.value = "Couldn't send that: ${e.message}"
            } finally {
                _busy.value = false
            }
        }
    }
}

/**
 * The oldest waiting server approval, over whatever page is open, since a
 * `git commit` blocks until someone answers it. Shows nothing when nothing
 * waits and no message is left to read.
 */
@Composable
fun ApprovalBanner(approvals: List<ServerApproval>, viewModel: ApprovalBannerViewModel, modifier: Modifier = Modifier) {
    val busy by viewModel.busy.collectAsStateWithLifecycle()
    val message by viewModel.message.collectAsStateWithLifecycle()
    val oldest = approvals.firstOrNull()
    if (oldest == null && message == null) return
    Column(modifier.fillMaxWidth().padding(horizontal = 8.dp, vertical = 4.dp)) {
        message?.let {
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text(it, style = MaterialTheme.typography.bodySmall, modifier = Modifier.weight(1f))
                TextButton(onClick = viewModel::dismissMessage) { Text("OK") }
            }
        }
        if (oldest != null) {
            val othersWaiting = approvals.size - 1
            val label = "Approval needed · ${oldest.kind}" + if (othersWaiting > 0) " (+$othersWaiting more)" else ""
            ServerApprovalCard(
                approval = oldest,
                busy = busy,
                onAnswer = { approve, allowForSecs -> viewModel.answer(oldest, approve, allowForSecs) },
                label = label,
                colors = CardDefaults.cardColors(containerColor = MaterialTheme.colorScheme.tertiaryContainer),
            )
        }
    }
}
