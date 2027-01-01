package dev.yarvis.android.ui.files

import androidx.lifecycle.viewModelScope
import dev.yarvis.android.MainDispatcherRule
import dev.yarvis.android.api.WorktreeFile
import dev.yarvis.android.testWrites
import dev.yarvis.android.ui.workspaces.FakeWorkspacesApi
import java.io.IOException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.cancel
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

class FileViewModelsTest {
    @get:Rule
    val main = MainDispatcherRule()

    private val api = FakeWorkspacesApi().apply { files[".env"] = "A=1\n" }

    private fun editor(path: String = ".env") = FileEditorViewModel(api, "w1", "wr1", path, testWrites())

    @Test
    fun `an edit is saved, and a second one builds on it`() = runTest {
        val vm = editor()
        assertEquals("A=1\n", vm.state.value.text)
        assertFalse(vm.state.value.dirty)

        for (text in listOf("A=2\n", "A=3\n")) {
            vm.edit(text)
            assertTrue(vm.state.value.dirty)
            vm.save()
            assertEquals(text, api.files[".env"])
            assertFalse(vm.state.value.dirty)
        }
    }

    @Test
    fun `nothing is sent when nothing changed, or while a save runs`() = runTest {
        val vm = editor()
        vm.save()
        assertEquals(emptyList<String>(), api.calls)

        val gate = CompletableDeferred<Unit>()
        api.saveGate = gate
        vm.edit("A=2\n")
        vm.save()
        vm.save()
        assertEquals(listOf("save:.env"), api.calls)
        gate.complete(Unit)
    }

    @Test
    fun `what is typed during a save stays, unsaved`() = runTest {
        val gate = CompletableDeferred<Unit>()
        api.saveGate = gate
        val vm = editor()
        vm.edit("A=2\n")
        vm.save()
        vm.edit("A=23\n")
        gate.complete(Unit)

        assertEquals("A=2\n", api.files[".env"])
        assertEquals("A=23\n", vm.state.value.text)
        assertTrue(vm.state.value.dirty)
        vm.save()
        assertEquals("A=23\n", api.files[".env"])
    }

    @Test
    fun `a file that changed on disk isn't overwritten until the user says so`() = runTest {
        val vm = editor()
        vm.edit("mine")
        api.files[".env"] = "the agent's"
        vm.save()
        assertTrue(vm.state.value.conflict)
        assertEquals("the agent's", api.files[".env"])
        assertEquals("mine", vm.state.value.text)

        vm.overwrite()
        assertEquals("mine", api.files[".env"])
        assertFalse(vm.state.value.conflict)
        assertFalse(vm.state.value.dirty)
    }

    @Test
    fun `reloading after a conflict takes the version on disk`() = runTest {
        val vm = editor()
        vm.edit("mine")
        api.files[".env"] = "the agent's"
        vm.save()

        vm.reload()
        assertEquals("the agent's", vm.state.value.text)
        assertFalse(vm.state.value.conflict)
        assertFalse(vm.state.value.dirty)
    }

    @Test
    fun `a failed save or reload keeps the edit`() = runTest {
        val vm = editor()
        vm.edit("mine")
        api.filesFailure = IOException("offline")
        vm.save()
        assertEquals("Couldn't save the file: offline", vm.state.value.error)
        vm.reload()
        assertEquals("Couldn't open the file: offline", vm.state.value.error)
        assertEquals("mine", vm.state.value.text)

        api.filesFailure = null
        vm.save()
        assertEquals("mine", api.files[".env"])
        assertNull(vm.state.value.error)
    }

    @Test
    fun `after a conflict, going back to the first text can still overwrite`() = runTest {
        val vm = editor()
        vm.edit("mine")
        api.files[".env"] = "the agent's"
        vm.save()

        vm.edit("A=1\n")
        assertTrue(vm.state.value.dirty)
        vm.overwrite()
        assertEquals("A=1\n", api.files[".env"])
        assertFalse(vm.state.value.dirty)
    }

    @Test
    fun `a save finishes after the editor is left`() = runTest {
        val gate = CompletableDeferred<Unit>()
        api.saveGate = gate
        val vm = editor()
        vm.edit("A=2\n")
        vm.save()
        vm.viewModelScope.cancel()
        gate.complete(Unit)

        assertEquals("A=2\n", api.files[".env"])
    }

    @Test
    fun `a file that can't be read can't be edited or saved over`() = runTest {
        api.binary += ".env"
        val vm = editor()
        vm.edit("typed")
        vm.save()

        assertFalse(vm.state.value.editable)
        assertFalse(vm.state.value.dirty)
        assertEquals(emptyList<String>(), api.calls)
    }

    @Test
    fun `nothing can be typed while the file is read again`() = runTest {
        val vm = editor()
        val gate = CompletableDeferred<Unit>()
        api.readGate = gate
        vm.reload()
        vm.edit("lost")
        assertEquals("A=1\n", vm.state.value.text)
        gate.complete(Unit)
        assertFalse(vm.state.value.busy)
    }

    @Test
    fun `a missing file says so, and one that can't be read says why`() = runTest {
        assertEquals("Couldn't open the file: file not found", editor("nope").state.value.error)
        assertTrue(unreadableText(WorktreeFile("a.png", unreadable = "binary", size = 12)).startsWith("This is a binary file."))
    }

    @Test
    fun `a search matches names before folders and offers a path that isn't listed`() = runTest {
        for (path in listOf("env/readme.md", "app/.env.local", "src/main.rs")) api.files[path] = ""
        val vm = RepoFilesViewModel(api, "w1", "wr1")
        assertFalse(vm.state.value.searching)
        assertNull(vm.state.value.typedPath)

        // From inside a folder it still covers the whole repo.
        vm.openFolder("src")
        vm.search("ENV")
        assertEquals(listOf(".env", "app/.env.local", "env/readme.md"), vm.state.value.matches)
        vm.search(" .env ")
        assertNull(vm.state.value.typedPath)
        vm.search("dist/.env")
        assertEquals("dist/.env", vm.state.value.typedPath)
    }

    @Test
    fun `a full path to a file in the repo is found as the file`() = runTest {
        api.files["docs/plan.md"] = ""
        val vm = RepoFilesViewModel(api, "w1", "wr1", "/ws/web")
        vm.search("/ws/web/docs/plan.md\n")
        assertEquals(listOf("docs/plan.md"), vm.state.value.matches)
        assertNull(vm.state.value.typedPath)

        for (copied in listOf("`/ws/web/docs/plan.md`", "'docs/plan.md'", "./docs/plan.md")) {
            vm.search(copied)
            assertEquals(listOf("docs/plan.md"), vm.state.value.matches)
        }

        vm.search("/ws/web/dist/notes.md")
        assertEquals("dist/notes.md", vm.state.value.typedPath)
        // Another worktree's path isn't cut short. The server refuses it.
        vm.search("/ws/web-api/plan.md")
        assertEquals("/ws/web-api/plan.md", vm.state.value.typedPath)
    }

    @Test
    fun `only a markdown file can be previewed`() {
        assertTrue(isMarkdownPath("docs/PLAN.MD") && isMarkdownPath("a.markdown"))
        assertFalse(isMarkdownPath("notes.md.bak") || isMarkdownPath("src/main.rs"))
    }

    @Test
    fun `a folder shows only what it holds, folders apart from files`() = runTest {
        for (path in listOf("docs/a.md", "README.md", "App2/x", "app/src/ui/Screen.kt", "build.gradle", "app/build.gradle", "app/src/Main.kt")) api.files[path] = ""
        val vm = RepoFilesViewModel(api, "w1", "wr1")
        assertEquals(FolderContents(listOf("app", "App2", "docs"), listOf(".env", "build.gradle", "README.md")), vm.state.value.contents)

        vm.openFolder("app")
        assertEquals(FolderContents(listOf("app/src"), listOf("app/build.gradle")), vm.state.value.contents)
        vm.openFolder("app/src")
        assertEquals(FolderContents(listOf("app/src/ui"), listOf("app/src/Main.kt")), vm.state.value.contents)
        assertEquals(listOf("app", "app/src"), folderTrail(vm.state.value.folder))
    }

    @Test
    fun `back closes a search, then goes up a folder at a time`() = runTest {
        api.files["app/src/Main.kt"] = ""
        val vm = RepoFilesViewModel(api, "w1", "wr1")
        vm.openFolder("app/src")
        vm.search("main")

        vm.back()
        assertEquals("" to "app/src", vm.state.value.query to vm.state.value.folder)
        vm.back()
        assertEquals("app", vm.state.value.folder)
        vm.back()
        assertEquals("", vm.state.value.folder)
    }

    @Test
    fun `a refresh keeps the open folder, or the closest one left when it's gone`() = runTest {
        for (path in listOf("app/a.kt", "app/src/ui/Screen.kt")) api.files[path] = ""
        val vm = RepoFilesViewModel(api, "w1", "wr1")
        vm.openFolder("app/src/ui")
        vm.refresh()
        assertEquals("app/src/ui", vm.state.value.folder)

        api.files -= "app/src/ui/Screen.kt"
        vm.refresh()
        assertEquals("app", vm.state.value.folder)

        api.filesFailure = IOException("offline")
        vm.refresh()
        assertEquals("Couldn't list the files: offline", vm.state.value.error)
        assertEquals("app" to listOf("app/a.kt"), vm.state.value.folder to vm.state.value.contents.files)
    }

    @Test
    fun `each folder keeps its own scroll position, and a new search starts at the top`() = runTest {
        val vm = RepoFilesViewModel(api, "w1", "wr1")
        fun position() = vm.scrollPosition(vm.state.value.listKey)
        val root = ScrollPosition(index = 12, offset = 30)
        vm.keepScrollPosition(vm.state.value.listKey, root)

        vm.openFolder("app")
        assertEquals(ScrollPosition(), position())
        vm.search("env")
        assertEquals(ScrollPosition(), position())
        vm.keepScrollPosition(vm.state.value.listKey, ScrollPosition(index = 3))
        vm.search("envi")
        assertEquals(ScrollPosition(), position())

        vm.back()
        vm.back()
        assertEquals(root, position())
    }

    @Test
    fun `a failed listing says why, and a refresh recovers`() = runTest {
        api.filesFailure = IOException("offline")
        val vm = RepoFilesViewModel(api, "w1", "wr1")
        assertEquals("Couldn't list the files: offline", vm.state.value.error)

        api.filesFailure = null
        vm.refresh()
        assertNull(vm.state.value.error)
        assertEquals(listOf(".env"), vm.state.value.contents.files)
    }
}
