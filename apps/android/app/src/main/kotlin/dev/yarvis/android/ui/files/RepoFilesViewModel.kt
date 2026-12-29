package dev.yarvis.android.ui.files

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import dev.yarvis.android.api.WorkspacesApi
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

data class RepoFilesState(
    val files: List<String> = emptyList(),
    val query: String = "",
    val loading: Boolean = true,
    val error: String? = null,
) {
    val shown: List<String> = matchingFiles(files, query)

    /** What the user typed, when it could be a file the list leaves out, such as one in an ignored folder. */
    val typedPath: String? = query.trim().takeIf { it.isNotEmpty() && it !in files }
}

/** The files of one repo in a workspace, to pick one to edit. */
class RepoFilesViewModel(
    private val api: WorkspacesApi,
    private val workspaceId: String,
    private val workspaceRepoId: String,
) : ViewModel() {
    private val _state = MutableStateFlow(RepoFilesState())
    val state: StateFlow<RepoFilesState> = _state.asStateFlow()

    private var load: Job? = null

    init {
        refresh()
    }

    fun refresh() {
        load?.cancel()
        _state.update { it.copy(loading = true) }
        load = viewModelScope.launch {
            try {
                val files = api.repoFiles(workspaceId, workspaceRepoId)
                _state.update { it.copy(files = files, loading = false, error = null) }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                _state.update { it.copy(loading = false, error = "Couldn't list the files: ${e.message}") }
            }
        }
    }

    fun search(query: String) = _state.update { it.copy(query = query) }
}

/** Paths holding [query] in any case, those with it in the file's name first. */
internal fun matchingFiles(files: List<String>, query: String): List<String> {
    val wanted = query.trim()
    if (wanted.isEmpty()) return files
    val (inName, inFolder) = files.filter { it.contains(wanted, ignoreCase = true) }
        .partition { fileName(it).contains(wanted, ignoreCase = true) }
    return inName + inFolder
}

internal fun fileName(path: String): String = path.substringAfterLast('/')
