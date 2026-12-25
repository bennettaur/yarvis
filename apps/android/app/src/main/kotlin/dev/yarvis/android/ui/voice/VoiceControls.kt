package dev.yarvis.android.ui.voice

import android.Manifest
import android.app.Activity
import android.content.Intent
import android.net.Uri
import android.provider.Settings
import androidx.activity.compose.LocalActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.Checkbox
import androidx.compose.material3.FilledTonalIconButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButtonDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.path
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.core.app.ActivityCompat
import androidx.lifecycle.compose.LifecycleStartEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle

/** The mic, Speak replies and Continuous, below the composer as on the web. */
@Composable
fun VoiceControls(voice: VoiceSession, modifier: Modifier = Modifier) {
    val state by voice.state.collectAsStateWithLifecycle()
    val activity = LocalActivity.current
    FollowScreen(voice, activity)
    AskForMicrophone(voice, state.permission, activity)
    // A screen that times out would stop a hands-free chat.
    val view = LocalView.current
    val keepOn = state.recording || state.starting || state.speaking
    DisposableEffect(view, keepOn) {
        view.keepScreenOn = keepOn
        onDispose { view.keepScreenOn = false }
    }

    Box(modifier.fillMaxWidth().padding(horizontal = 12.dp).padding(bottom = 6.dp)) {
        if (state.loaded && !state.configured) {
            Note("Set up speech under Settings → Voice in the web UI to talk to this chat.")
            return@Box
        }
        // Always the same controls, disabled when they do nothing. A row that grew or shrank
        // would move the approval bar's buttons above it under the user's finger.
        FlowRow(
            horizontalArrangement = Arrangement.spacedBy(12.dp),
            itemVerticalAlignment = Alignment.CenterVertically,
        ) {
            MicButton(voice, state)
            Toggle("Speak replies", state.config.speakReplies && state.config.canSpeak, state.config.canSpeak, voice::setSpeakReplies)
            Toggle("Continuous", state.config.continuous, state.config.canTranscribe, voice::setContinuous)
            TextButton(onClick = voice::cancel, enabled = state.canStop) { Text("Stop") }
        }
    }
}

/**
 * What voice is doing and what went wrong. Its height changes, so it goes above
 * the approval bar, where the message list makes room for it.
 */
@Composable
fun VoiceStatus(voice: VoiceSession, modifier: Modifier = Modifier) {
    val state by voice.state.collectAsStateWithLifecycle()
    val activity = LocalActivity.current
    Column(modifier.fillMaxWidth().padding(horizontal = 12.dp)) {
        state.loadError?.let { error -> ErrorLine(error, action = "Retry", onAction = voice::loadConfig) }
        val queued = if (state.queued > 0) "${state.queued} queued" else null
        listOfNotNull(state.status, queued).takeIf { it.isNotEmpty() }?.let { Note(it.joinToString(" · ")) }
        state.startingDetail?.let {
            Text(
                it,
                style = MaterialTheme.typography.bodySmall,
                fontFamily = FontFamily.Monospace,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
                overflow = TextOverflow.Ellipsis,
            )
        }
        state.notice?.let { Note(it) }
        state.error?.let { error ->
            val openSettings = activity?.takeIf { state.permissionBlocked }?.let { { it.openAppSettings() } }
            ErrorLine(error, action = "Open settings", onAction = openSettings)
        }
    }
}

/** Voice runs only while the chat is on screen. */
@Composable
private fun FollowScreen(voice: VoiceSession, activity: Activity?) {
    LifecycleStartEffect(voice) {
        voice.setVisible(true)
        onStopOrDispose { voice.screenStopped(rotating = activity?.isChangingConfigurations == true) }
    }
}

@Composable
private fun AskForMicrophone(voice: VoiceSession, step: PermissionStep, activity: Activity?) {
    val launcher = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        val canAskAgain = activity != null &&
            ActivityCompat.shouldShowRequestPermissionRationale(activity, Manifest.permission.RECORD_AUDIO)
        voice.permissionAnswered(granted, canAskAgain)
    }
    LaunchedEffect(step) {
        if (step == PermissionStep.Wanted) {
            voice.permissionAsked()
            launcher.launch(Manifest.permission.RECORD_AUDIO)
        }
    }
}

private fun Activity.openAppSettings() =
    startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", packageName, null)))

@Composable
private fun MicButton(voice: VoiceSession, state: VoiceState) {
    Box(contentAlignment = Alignment.Center) {
        if (state.recording) LevelRing(voice)
        FilledTonalIconButton(
            onClick = { if (state.recording) voice.stopListening() else voice.startListening() },
            enabled = state.recording || state.micEnabled,
            colors = if (state.recording) {
                IconButtonDefaults.filledTonalIconButtonColors(
                    containerColor = MaterialTheme.colorScheme.errorContainer,
                    contentColor = MaterialTheme.colorScheme.onErrorContainer,
                )
            } else {
                IconButtonDefaults.filledTonalIconButtonColors()
            },
        ) {
            Icon(MicIcon, contentDescription = if (state.recording) "Stop listening" else "Start listening")
        }
    }
}

/** Grows with the user's voice, which tells listening apart from a muted microphone. */
@Composable
private fun LevelRing(voice: VoiceSession) {
    val level = voice.level.collectAsStateWithLifecycle()
    Surface(
        shape = CircleShape,
        color = MaterialTheme.colorScheme.error,
        modifier = Modifier.size(40.dp).graphicsLayer {
            // Speech rarely passes about 0.3, so it is scaled up or the ring barely moves.
            val ring = (level.value * 3).coerceAtMost(1f)
            scaleX = 1 + ring * 0.35f
            scaleY = 1 + ring * 0.35f
            alpha = ring * 0.4f
        },
    ) {}
}

@Composable
private fun Toggle(label: String, checked: Boolean, enabled: Boolean, onChange: (Boolean) -> Unit) {
    Row(
        Modifier.toggleable(checked, enabled = enabled, role = Role.Checkbox, onValueChange = onChange).padding(vertical = 8.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Checkbox(checked = checked, onCheckedChange = null, enabled = enabled)
        Note(label)
    }
}

@Composable
private fun Note(text: String) =
    Text(text, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)

@Composable
private fun ErrorLine(error: String, action: String, onAction: (() -> Unit)?) {
    Row(verticalAlignment = Alignment.CenterVertically) {
        Text(
            error,
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.error,
            modifier = Modifier.weight(1f, fill = false),
        )
        if (onAction != null) TextButton(onClick = onAction) { Text(action) }
    }
}

/** The web's microphone, drawn here because material-icons-core lacks one. */
private val MicIcon: ImageVector by lazy {
    ImageVector.Builder(name = "Mic", defaultWidth = 24.dp, defaultHeight = 24.dp, viewportWidth = 24f, viewportHeight = 24f)
        .path(stroke = SolidColor(Color.Black), strokeLineWidth = 2f, strokeLineCap = StrokeCap.Round) {
            moveTo(9f, 5f)
            arcToRelative(3f, 3f, 0f, false, true, 6f, 0f)
            verticalLineToRelative(6f)
            arcToRelative(3f, 3f, 0f, false, true, -6f, 0f)
            close()
            moveTo(5f, 11f)
            arcToRelative(7f, 7f, 0f, false, false, 14f, 0f)
            moveTo(12f, 18f)
            verticalLineToRelative(4f)
        }
        .build()
}
