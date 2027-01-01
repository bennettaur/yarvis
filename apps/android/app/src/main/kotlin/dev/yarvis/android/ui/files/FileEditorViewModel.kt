package dev.yarvis.android.ui.files

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.yarvis.android.api.ApiException
import dev.yarvis.android.api.WorkspacesApi
import dev.yarvis.android.api.WorktreeFile
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

data class FileEditorState(
    /** The file as last read or saved. */
    val file: WorktreeFile? = null,
    /** What's in the editor. */
    val text: String = "",
    val loading: Boolean = false,
    val saving: Boolean = false,
    val error: String? = null,
    /** A save was refused because the file changed on disk after it was read. */
    val conflict: Boolean = false,
) {
    val editable: Boolean get() = file?.content != null

    /** After a conflict even the text that was first read differs from what's on disk. */
    val dirty: Boolean get() = editable && (conflict || text != file?.content)
    val busy: Boolean get() = loading || saving
}

/**
 * One file of a workspace repo, open for editing. The agent works in the same
 * folder, so a save names the version it was based on and the server refuses
 * it when the file has changed since.
 *
 * The text is only ever in memory. It may hold secrets, so it isn't put in the
 * saved state Android writes to disk.
 */
class FileEditorViewModel(
    private val api: WorkspacesApi,
    private val workspaceId: String,
    private val workspaceRepoId: String,
    private val path: String,
    private val writes: CoroutineScope,
) : ViewModel() {
    private val _state = MutableStateFlow(FileEditorState())
    val state: StateFlow<FileEditorState> = _state.asStateFlow()

    init {
        reload()
    }

    /** Reads the file again. Once it's read, any edits are dropped. */
    fun reload() {
        if (_state.value.busy) return
        _state.update { it.copy(loading = true, error = null) }
        viewModelScope.launch {
            try {
                val file = api.repoFile(workspaceId, workspaceRepoId, path)
                _state.value = FileEditorState(file, text = file.content.orEmpty())
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                _state.update { it.copy(loading = false, error = "Couldn't open the file: ${e.message}") }
            }
        }
    }

    fun edit(text: String) = _state.update { if (it.loading) it else it.copy(text = text) }

    fun save() = saveOver { file -> file }

    /** Saves over whatever is on disk now, after a conflict. */
    fun overwrite() = saveOver { api.repoFile(workspaceId, workspaceRepoId, path) }

    /** Saves the text over the version [versionToReplace] returns, given the file as last read. */
    private fun saveOver(versionToReplace: suspend (WorktreeFile) -> WorktreeFile) {
        val current = _state.value
        val file = current.file ?: return
        if (current.busy || !current.dirty) return
        val text = current.text
        _state.update { it.copy(saving = true, error = null) }
        writes.launch {
            try {
                val hash = versionToReplace(file).hash ?: throw IllegalStateException("the file is now too large to edit")
                val saved = api.saveRepoFile(workspaceId, workspaceRepoId, path, text, hash)
                // Anything typed while it saved stays in the editor, unsaved.
                _state.update { it.copy(file = file.copy(content = text, hash = saved.hash, size = saved.size), conflict = false) }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                val conflict = e is ApiException && e.status == 409
                _state.update { if (conflict) it.copy(conflict = true) else it.copy(error = "Couldn't save the file: ${e.message}") }
            } finally {
                _state.update { it.copy(saving = false) }
            }
        }
    }
}

/** Why a file can't be edited, in the web's words. */
internal fun unreadableText(file: WorktreeFile): String {
    val reason = when (file.unreadable) {
        "binary" -> "This is a binary file."
        "too-large" -> "This file is too large to open in the editor."
        "encoding" -> "This file is not valid UTF-8, so editing it would rewrite the bytes we cannot read."
        else -> "This file can't be edited here."
    }
    return "$reason (${"%,d".format(file.size)} bytes)"
}
