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
    /** The repo's files, as paths from its root, without those in a folder ignored as a whole. */
    val files: List<String> = emptyList(),
    /** The open folder's path, empty for the repo's root. */
    val folder: String = "",
    val query: String = "",
    val loading: Boolean = true,
    val error: String? = null,
    /** Where the server keeps the repo, so a full path to one of its files can be recognised. */
    val worktreePath: String = "",
) {
    private val wantedPath: String = pathInRepo(query, worktreePath)

    val searching: Boolean = query.isNotBlank()

    /** Names the list on screen: one folder's, or one search's results. */
    val listKey: String = if (searching) "search:$query" else "folder:$folder"

    /** What's in the open folder. */
    val contents: FolderContents by lazy { folderContents(files, folder) }

    /** Files anywhere in the repo that match the search. */
    val matches: List<String> = if (searching) matchingFiles(files, wantedPath) else emptyList()

    /** The path the user typed, when it could be a file the list leaves out, such as one in an ignored folder. */
    val typedPath: String? = wantedPath.takeIf { it.isNotEmpty() && it !in files }
}

/** A list's first visible item, and how many pixels of it are scrolled off. */
data class ScrollPosition(val index: Int = 0, val offset: Int = 0)

/** One folder's own folders and files, as paths from the repo's root. */
data class FolderContents(val folders: List<String>, val files: List<String>)

/** The files of one repo in a workspace, to pick one to edit. */
class RepoFilesViewModel(
    private val api: WorkspacesApi,
    private val workspaceId: String,
    private val workspaceRepoId: String,
    worktreePath: String = "",
) : ViewModel() {
    private val _state = MutableStateFlow(RepoFilesState(worktreePath = worktreePath))
    val state: StateFlow<RepoFilesState> = _state.asStateFlow()

    private val scrolls = mutableMapOf<String, ScrollPosition>()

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
                _state.update { it.copy(files = files, folder = nearestFolder(files, it.folder), loading = false, error = null) }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                _state.update { it.copy(loading = false, error = "Couldn't list the files: ${e.message}") }
            }
        }
    }

    fun search(query: String) = _state.update { it.copy(query = query) }

    /** Where the list [listKey] names was left. Kept here because opening a file drops the screen's own state. */
    fun scrollPosition(listKey: String): ScrollPosition = scrolls[listKey] ?: ScrollPosition()

    fun keepScrollPosition(listKey: String, position: ScrollPosition) {
        scrolls[listKey] = position
    }

    fun openFolder(path: String) = _state.update { it.copy(folder = path) }

    /** Back closes a search first, then goes up a folder. */
    fun back() = _state.update { if (it.query.isNotEmpty()) it.copy(query = "") else it.copy(folder = parentFolder(it.folder)) }
}

/** What [folder] holds directly, each kind by name in any case. */
internal fun folderContents(files: List<String>, folder: String): FolderContents {
    val prefix = if (folder.isEmpty()) "" else "$folder/"
    val (nested, direct) = files.filter { it.startsWith(prefix) }.partition { it.indexOf('/', prefix.length) >= 0 }
    val folders = nested.map { it.substring(0, it.indexOf('/', prefix.length)) }.distinct()
    return FolderContents(folders.sortedWith(String.CASE_INSENSITIVE_ORDER), direct.sortedWith(String.CASE_INSENSITIVE_ORDER))
}

/** [folder], or the closest one above it that still holds files. */
private fun nearestFolder(files: List<String>, folder: String): String =
    generateSequence(folder, ::parentFolder).first { path ->
        val prefix = "$path/"
        path.isEmpty() || files.any { it.startsWith(prefix) }
    }

/** The folders from the repo's root down to [folder], itself included, without the root. */
internal fun folderTrail(folder: String): List<String> =
    generateSequence(folder, ::parentFolder).takeWhile { it.isNotEmpty() }.toList().asReversed()

internal fun parentFolder(path: String): String = path.substringBeforeLast('/', "")

/**
 * What was typed, as a path from the repo's root when it is a full path to something in the repo.
 * Drops the quotes or backticks a path often brings along when it's copied from chat or a shell.
 * Narrower than the web's `locatePastedPath`, since this screen shows only the repo's own worktree.
 */
internal fun pathInRepo(typed: String, worktreePath: String): String {
    val trimmed = typed.trim()
    val quote = trimmed.firstOrNull()?.takeIf { it in "\"'`" }?.toString().orEmpty()
    val path = trimmed.removeSurrounding(quote).trim().removePrefix("./")
    return if (worktreePath.isEmpty()) path else path.removePrefix("$worktreePath/")
}

/** Whether a path names a markdown file, which the editor can also show rendered. */
internal fun isMarkdownPath(path: String): Boolean =
    path.endsWith(".md", ignoreCase = true) || path.endsWith(".markdown", ignoreCase = true)

/** Paths holding [query] in any case, those with it in the file's name first. */
internal fun matchingFiles(files: List<String>, query: String): List<String> {
    val wanted = query.trim()
    val (inName, inFolder) = files.filter { it.contains(wanted, ignoreCase = true) }
        .partition { fileName(it).contains(wanted, ignoreCase = true) }
    return inName + inFolder
}

internal fun fileName(path: String): String = path.substringAfterLast('/')
