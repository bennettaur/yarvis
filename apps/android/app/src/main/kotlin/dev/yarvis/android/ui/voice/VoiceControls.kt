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
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.Checkbox
import androidx.compose.material3.FilledTonalButton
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
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.core.app.ActivityCompat
import androidx.lifecycle.compose.LifecycleStartEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle

/**
 * The mic, Speak replies, Auto-stop and Continuous, below the composer as on the web. Hands-free draws them
 * large, and is part of this composable because leaving it ends voice ([FollowScreen]).
 */
@Composable
fun VoiceControls(
    voice: VoiceSession,
    /** The chat has a turn running. */
    replying: Boolean,
    approvalWaiting: Boolean,
    /** The chat is too short for hands-free's full-size controls. */
    short: Boolean,
    /** Hands-free's Stop, which also stops the turn: its text isn't on screen to carry on in. */
    onStopAll: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val state by voice.state.collectAsStateWithLifecycle()
    val activity = LocalActivity.current
    FollowScreen(voice, activity)
    AskForMicrophone(voice, state.permission, activity)
    val view = LocalView.current
    val keepScreenOn = state.keepsScreenOn(replying)
    DisposableEffect(view, keepScreenOn) {
        view.keepScreenOn = keepScreenOn
        onDispose { view.keepScreenOn = false }
    }

    if (state.handsFree) {
        HandsFreeControls(voice, state, canStop = state.canStop || replying, onStopAll, approvalWaiting, short, modifier)
        return
    }

    // Always the same controls, disabled when they do nothing. A row that grew or shrank
    // would move the approval bar's buttons above it under the user's finger.
    FlowRow(
        modifier = modifier.fillMaxWidth().padding(horizontal = 12.dp).padding(bottom = 6.dp),
        horizontalArrangement = Arrangement.spacedBy(12.dp),
        itemVerticalAlignment = Alignment.CenterVertically,
    ) {
        MicButton(voice, state)
        Toggle("Speak replies", state.config.speakReplies && state.config.canSpeak, state.config.canSpeak, voice::setSpeakReplies)
        ListeningToggles(voice, state)
        TextButton(onClick = voice::cancel, enabled = state.canStop) { Text("Stop") }
    }
}

/** Continuous already ends each turn by itself, so Auto-stop does nothing beside it. */
@Composable
private fun ListeningToggles(voice: VoiceSession, state: VoiceState, large: Boolean = false) {
    val config = state.config
    Toggle("Auto-stop", config.autoStop, config.canTranscribe && !config.continuous, voice::setAutoStop, large)
    Toggle("Continuous", config.continuous, config.canTranscribe, voice::setContinuous, large)
}

/**
 * Big enough to hit without looking closely. They shrink to one row on a short screen, or while an approval
 * waits, so the status and the approval's answers have room.
 */
@Composable
private fun HandsFreeControls(
    voice: VoiceSession,
    state: VoiceState,
    canStop: Boolean,
    onStop: () -> Unit,
    approvalWaiting: Boolean,
    short: Boolean,
    modifier: Modifier,
) {
    val oneRow = approvalWaiting || short
    Column(
        modifier.fillMaxWidth().padding(12.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        if (!oneRow) MicButton(voice, state, 160.dp)
        Row(horizontalArrangement = Arrangement.spacedBy(12.dp), verticalAlignment = Alignment.CenterVertically) {
            if (oneRow) MicButton(voice, state, 64.dp)
            LargeButton("Stop", canStop, onStop, Modifier.weight(1f))
            LargeButton("Exit", enabled = true, { voice.setHandsFree(false) }, Modifier.weight(1f))
        }
        if (!approvalWaiting) {
            FlowRow(horizontalArrangement = Arrangement.spacedBy(24.dp)) { ListeningToggles(voice, state, large = true) }
        }
    }
}

@Composable
private fun LargeButton(label: String, enabled: Boolean, onClick: () -> Unit, modifier: Modifier) {
    FilledTonalButton(onClick = onClick, enabled = enabled, modifier = modifier.heightIn(min = 64.dp)) {
        Text(label, style = MaterialTheme.typography.titleLarge)
    }
}

/** What hands-free shows in place of the messages. */
internal fun handsFreeLabel(state: VoiceState, replying: Boolean, approvalWaiting: Boolean): String =
    state.status ?: when {
        approvalWaiting -> "Waiting for your approval"
        replying -> "Thinking…"
        else -> "Tap the microphone to talk"
    }

@Composable
fun HandsFreeStatus(voice: VoiceSession, replying: Boolean, approvalWaiting: Boolean, modifier: Modifier = Modifier) {
    val state by voice.state.collectAsStateWithLifecycle()
    Text(
        handsFreeLabel(state, replying, approvalWaiting),
        style = MaterialTheme.typography.headlineMedium,
        textAlign = TextAlign.Center,
        modifier = modifier.padding(24.dp),
    )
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
        if (state.loaded && !state.configured) {
            Note("Set up speech under Settings → Voice in the web UI to talk to this chat.")
        }
        val queued = if (state.queued > 0) "${state.queued} queued" else null
        // Hands-free already shows the status, large.
        listOfNotNull(state.status.takeUnless { state.handsFree }, queued).takeIf { it.isNotEmpty() }?.let { Note(it.joinToString(" · ")) }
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
private fun MicButton(voice: VoiceSession, state: VoiceState, size: Dp = 40.dp) {
    Box(contentAlignment = Alignment.Center) {
        if (state.recording) LevelRing(voice, size)
        FilledTonalIconButton(
            modifier = Modifier.size(size),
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
            Icon(
                MicIcon,
                contentDescription = if (state.recording) "Stop listening" else "Start listening",
                modifier = Modifier.size(size * 0.6f),
            )
        }
    }
}

/** Grows with the user's voice, which tells listening apart from a muted microphone. */
@Composable
private fun LevelRing(voice: VoiceSession, size: Dp) {
    val level = voice.level.collectAsStateWithLifecycle()
    Surface(
        shape = CircleShape,
        color = MaterialTheme.colorScheme.error,
        modifier = Modifier.size(size).graphicsLayer {
            // Speech rarely passes about 0.3, so it is scaled up or the ring barely moves.
            val ring = (level.value * 3).coerceAtMost(1f)
            scaleX = 1 + ring * 0.35f
            scaleY = 1 + ring * 0.35f
            alpha = ring * 0.4f
        },
    ) {}
}

@Composable
private fun Toggle(label: String, checked: Boolean, enabled: Boolean, onChange: (Boolean) -> Unit, large: Boolean = false) {
    Row(
        Modifier.toggleable(checked, enabled = enabled, role = Role.Checkbox, onValueChange = onChange)
            .padding(vertical = if (large) 16.dp else 8.dp),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Checkbox(checked = checked, onCheckedChange = null, enabled = enabled)
        if (large) Text(label, style = MaterialTheme.typography.titleMedium) else Note(label)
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
