package dev.yarvis.android.ui.voice

import android.annotation.SuppressLint
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.yarvis.android.api.TurnSource
import dev.yarvis.android.api.VoiceApi
import dev.yarvis.android.ui.chat.ChatThreadViewModel

/** Keeps a thread's [VoiceSession] across a rotation, and ends it with the thread's screen. */
class ChatVoiceViewModel(
    api: VoiceApi,
    devices: VoiceDevices,
    thread: ChatThreadViewModel,
    // The process lifecycle, which outlives every activity, so there is nothing to leak.
    @SuppressLint("StaticFieldLeak") private val appLifecycle: Lifecycle,
) : ViewModel() {
    val session = VoiceSession(api, devices, thread.state, viewModelScope) { text -> thread.send(text, TurnSource.Voice) }

    // A phone locked mid-rotation may never show the new screen, so nothing there would close the microphone.
    private val closeInBackground = object : DefaultLifecycleObserver {
        override fun onStop(owner: LifecycleOwner) = session.setVisible(false)
    }

    init {
        appLifecycle.addObserver(closeInBackground)
    }

    override fun onCleared() {
        appLifecycle.removeObserver(closeInBackground)
        session.cancel()
    }
}
