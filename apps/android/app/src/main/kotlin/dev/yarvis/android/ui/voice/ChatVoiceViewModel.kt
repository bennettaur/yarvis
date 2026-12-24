package dev.yarvis.android.ui.voice

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.yarvis.android.api.TurnSource
import dev.yarvis.android.api.VoiceApi
import dev.yarvis.android.ui.chat.ChatThreadViewModel

/** Keeps a thread's [VoiceSession] across a rotation, and ends it with the thread's screen. */
class ChatVoiceViewModel(api: VoiceApi, devices: VoiceDevices, thread: ChatThreadViewModel) : ViewModel() {
    val session = VoiceSession(api, devices, thread.state, viewModelScope) { text -> thread.send(text, TurnSource.Voice) }

    override fun onCleared() = session.cancel()
}
