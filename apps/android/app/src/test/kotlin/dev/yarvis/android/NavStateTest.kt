package dev.yarvis.android

import dev.yarvis.android.api.TaskScope
import dev.yarvis.android.api.UserTask
import dev.yarvis.android.api.WorkspaceTask
import dev.yarvis.android.ui.artifacts.AppPlace
import dev.yarvis.android.ui.attention.AttentionDestination
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Test

class NavStateTest {
    private val task = UserTask("1a2b3c4d-5e6f", "Ship it", status = "open", scope = TaskScope.Daily)

    @Test
    fun `a workspace's agent opens over the workspace, over the list`() {
        val nav = NavState().open(AttentionDestination.Workspace("w1", "api", terminal = "ws-claude:w1"))

        assertEquals(Tab.Workspaces, nav.tab)
        assertEquals(
            listOf(Route.WorkspaceList, Route.Workspace("w1", "api"), Route.Terminal("ws-claude:w1", "api · Claude", cwd = null)),
            nav.stack,
        )
        assertEquals(listOf(Route.WorkspaceList, Route.Workspace("w1", "api")), nav.pop().stack)
    }

    @Test
    fun `a workspace shell and a bare workspace build their stacks`() {
        val shell = NavState().open(AttentionDestination.Workspace("w1", "api", terminal = "ws:w1/t1/p1"))
        assertEquals(Route.Terminal("ws:w1/t1/p1", "api · shell", cwd = null), shell.top)

        val bare = NavState().open(AttentionDestination.Workspace("w1", "api", terminal = null))
        assertEquals(listOf(Route.WorkspaceList, Route.Workspace("w1", "api")), bare.stack)
    }

    @Test
    fun `a Terminal-page session opens over the More list, and a chat on its tab`() {
        val terminal = NavState().open(AttentionDestination.Terminal("tab:terminal/t1/p1"))
        assertEquals(Tab.More, terminal.tab)
        assertEquals(
            listOf(Route.More, Route.TerminalSessions, Route.Terminal("tab:terminal/t1/p1", "Terminal", cwd = null)),
            terminal.stack,
        )
        assertEquals(listOf(Route.More, Route.TerminalSessions), terminal.pop().stack)
        assertEquals(listOf(Route.More), terminal.pop().pop().stack)

        val chat = NavState().open(AttentionDestination.ChatThread("c1"))
        assertEquals(Tab.Chat, chat.tab)
        assertEquals(listOf(Route.ChatList, Route.ChatThread("c1")), chat.stack)
    }

    @Test
    fun `heads-down mode opens on its own tab`() {
        val nav = NavState().select(Tab.Attention).open(AttentionDestination.HeadsDown)

        assertEquals(Tab.HeadsDown, nav.tab)
        assertEquals(listOf(Route.HeadsDown), nav.stack)
    }

    @Test
    fun `an artifact opens over the Artifacts page on More`() {
        val nav = NavState().open(AttentionDestination.Artifact("a1"))

        assertEquals(Tab.More, nav.tab)
        assertEquals(listOf(Route.More, Route.Artifacts, Route.Artifact("a1")), nav.stack)
        assertEquals(nav, decodeNavState(nav.encode()))
    }

    @Test
    fun `a factory run opens over the board, over the More list`() {
        val nav = NavState().open(AttentionDestination.FactoryRun("f1"))

        assertEquals(Tab.More, nav.tab)
        assertEquals(listOf(Route.More, Route.Factory, Route.FactoryRun("f1")), nav.stack)
        assertEquals(nav, decodeNavState(nav.encode()))
    }

    @Test
    fun `a shaping run and its plan review survive being saved`() {
        val nav = NavState().select(Tab.More).push(Route.Factory).push(Route.ShapingRun("s1")).push(Route.PlanReview("s1"))

        val restored = decodeNavState(nav.encode())

        assertEquals(listOf(Route.More, Route.Factory, Route.ShapingRun("s1"), Route.PlanReview("s1")), restored.stack)
        assertEquals(Route.ShapingRun("s1"), restored.pop().top)
    }

    @Test
    fun `an open file survives being saved, over its repo's files`() {
        val files = Route.RepoFiles("w1", "wr1", "yarvis")
        val editor = Route.FileEditor("w1", "wr1", "app/.env")
        val nav = NavState().select(Tab.Workspaces).push(files).push(editor)

        val restored = decodeNavState(nav.encode())

        assertEquals(editor, restored.top)
        assertEquals(".env", title(restored.top))
        assertEquals(files, restored.pop().top)
    }

    @Test
    fun `going elsewhere on its tab keeps a file open for editing underneath`() {
        val editor = Route.FileEditor("w1", "wr1", ".env")
        val editing = NavState().select(Tab.Workspaces).push(Route.Workspace("w1", "api")).push(editor)

        val away = editing.select(Tab.Attention).open(AttentionDestination.Workspace("w2", "web", terminal = "ws-claude:w2"))
        assertEquals(Route.Terminal("ws-claude:w2", "web · Claude", cwd = null), away.top)
        assertEquals(editing.stack, away.pop().pop().stack)
        assertEquals(editing.stack, away.pop().reselect().stack)
        // A second visit replaces the first rather than piling up on it.
        val again = away.open(AttentionDestination.Workspace("w3", "cli", terminal = null))
        assertEquals(editing.stack + Route.Workspace("w3", "cli"), again.stack)
        // A second file opened over the first is kept as well.
        val both = again.push(Route.FileEditor("w3", "wr3", "notes.md"))
        assertEquals(both.stack, both.push(Route.Terminal("ws-claude:w3", "Claude", cwd = null)).reselect().stack)
        assertEquals(both.stack, both.open(AttentionDestination.Workspace("w2", "web", terminal = null)).pop().stack)
    }

    @Test
    fun `opening leaves the other tabs' stacks alone`() {
        val start = NavState().select(Tab.Chat).push(Route.ChatThread("c9"))

        val nav = start.open(AttentionDestination.Workspace("w1", "api", terminal = null))

        assertEquals(listOf(Route.ChatList, Route.ChatThread("c9")), nav.stacks[Tab.Chat])
        assertEquals(listOf(Route.Attention), nav.stacks[Tab.Attention])
    }

    @Test
    fun `the tabs start on their first screens`() {
        assertEquals(listOf(Tab.Chat, Tab.Workspaces, Tab.HeadsDown, Tab.Attention, Tab.More), Tab.entries)
        assertEquals(Tab.Chat, NavState().tab)
        assertEquals(listOf(Route.More), NavState().select(Tab.More).stack)
    }

    @Test
    fun `every page opened from More keeps the More tab, and Back returns to the list`() {
        for (page in MorePage.entries) {
            val nav = NavState().select(Tab.More).push(page.route)

            assertEquals(Tab.More, nav.tab)
            assertEquals(page.route, nav.top)
            assertEquals(listOf(Route.More), nav.pop().stack)
            assertEquals(listOf(Route.More), nav.reselect().stack)
        }
    }

    @Test
    fun `the heads-down page opens Automations over the More list`() {
        val nav = NavState().select(Tab.HeadsDown).openAutomations()

        assertEquals(Tab.More, nav.tab)
        assertEquals(listOf(Route.More, Route.Automations), nav.stack)
    }

    @Test
    fun `a page left open on More is still there after a visit to another tab`() {
        val nav = NavState().select(Tab.More).push(Route.Tasks).select(Tab.Chat).select(Tab.More)

        assertEquals(listOf(Route.More, Route.Tasks), nav.stack)
    }

    @Test
    fun `a task opens the New workspace form over the workspace list and leaves Tasks open`() {
        val tasks = NavState().select(Tab.More).push(Route.Tasks)

        val nav = tasks.openNewWorkspace(task, startWork = true, formId = "f1")

        assertEquals(Tab.Workspaces, nav.tab)
        val form = Route.NewWorkspace("Ship it", WorkspaceTask("1a2b3c4d-5e6f", "Ship it"), startWork = true, formId = "f1")
        assertEquals(listOf(Route.WorkspaceList, form), nav.stack)
        assertEquals(listOf(Route.More, Route.Tasks), nav.stacks[Tab.More])
    }

    @Test
    fun `a page link opens its tab as it was left, or its page over the More list`() {
        val nav = NavState().select(Tab.Workspaces).push(Route.Workspace("w1", "api")).select(Tab.Chat)

        assertEquals(Route.Workspace("w1", "api"), nav.open(AppPlace.Workspaces).top)
        assertEquals(Tab.HeadsDown, nav.open(AppPlace.HeadsDown).tab)
        assertEquals(Tab.Chat, nav.select(Tab.More).open(AppPlace.Chat).tab)
        assertEquals(listOf(Route.More, Route.Tasks), nav.open(AppPlace.Tasks).stack)
        assertEquals(listOf(Route.More, Route.TerminalSessions), nav.open(AppPlace.Terminal).stack)
        assertEquals(listOf(Route.More, Route.Factory), nav.open(AppPlace.Factory).stack)
        assertEquals(listOf(Route.More, Route.Automations), nav.open(AppPlace.Automations).stack)
    }

    @Test
    fun `an artifact opens beside the chat already open, which keeps its screen`() {
        val chat = NavState().push(Route.ChatThread("c1"))
        val nav = chat.select(Tab.More).push(Route.Artifacts).push(Route.Artifact("a1")).openBesideChat("a1")

        assertEquals(Tab.Chat, nav.tab)
        assertEquals("a1", nav.chatArtifact)
        assertEquals(chat.routeKeys("s1").last(), nav.routeKeys("s1").last())
        assertEquals(listOf(Route.More, Route.Artifacts, Route.Artifact("a1")), nav.stacks[Tab.More])
    }

    @Test
    fun `an artifact opens beside a new chat when none is open`() {
        val nav = NavState().select(Tab.More).openBesideChat("a1")

        assertEquals(Route.ChatList, nav.stack.first())
        assertEquals(2, nav.stack.size)
        assertEquals("a1", nav.chatArtifact)
        assertNotEquals(nav.top, NavState().openBesideChat("a1").top)
    }

    @Test
    fun `opening the same task twice gives each form its own key`() {
        val first = NavState().openNewWorkspace(task, startWork = true)
        val second = first.select(Tab.More).openNewWorkspace(task, startWork = true)

        assertNotEquals(first.routeKeys("s1").last(), second.routeKeys("s1").last())
    }

    @Test
    fun `a form opened from a task keeps its key across a rotation`() {
        val nav = NavState().openNewWorkspace(task, startWork = true)

        assertEquals(nav.routeKeys("s1"), decodeNavState(nav.encode()).routeKeys("s1"))
    }

    @Test
    fun `a form saved without an id still opens`() {
        val saved = """{"tab":"Workspaces","stacks":{"Workspaces":[{"type":"dev.yarvis.android.Route.NewWorkspace"}]}}"""

        assertEquals(Route.NewWorkspace(), decodeNavState(saved).top)
    }

    @Test
    fun `the state survives being saved`() {
        val nav = NavState()
            .select(Tab.More).push(Route.Tasks)
            .select(Tab.Workspaces).push(Route.NewWorkspace("Ship it", WorkspaceTask("t1", "Ship it"), startWork = true))

        assertEquals(nav, decodeNavState(nav.encode()))
    }

    @Test
    fun `a tab or route this version doesn't have falls back to the default`() {
        val chatList = """[{"type":"dev.yarvis.android.Route.ChatList"}]"""
        // What the version with a Terminal tab saved.
        val terminalTab = """{"tab":"Terminal","stacks":{"Chat":$chatList,"Terminal":[{"type":"dev.yarvis.android.Route.TerminalSessions"}]}}"""

        assertEquals(NavState(), decodeNavState(terminalTab))
        assertEquals(NavState(), decodeNavState(terminalTab.replace(""""tab":"Terminal",""", "")))
        assertEquals(NavState(), decodeNavState("""{"stacks":{"Chat":[{"type":"dev.yarvis.android.Route.Gone"}]}}"""))
        assertEquals(NavState(), decodeNavState("not json"))
    }

    @Test
    fun `a tab missing from the saved stacks opens on its first screen`() {
        val saved = """{"tab":"More","stacks":{"Chat":[{"type":"dev.yarvis.android.Route.ChatList"}]}}"""

        val nav = decodeNavState(saved)

        assertEquals(Tab.More, nav.tab)
        assertEquals(listOf(Route.More), nav.stack)
        assertEquals(listOf(Route.More, Route.Tasks), nav.push(Route.Tasks).stack)
    }
}
