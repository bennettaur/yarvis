package dev.yarvis.android

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.LocalOnBackPressedDispatcherOwner
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.Build
import androidx.compose.material.icons.filled.Email
import androidx.compose.material.icons.filled.Menu
import androidx.compose.material.icons.filled.MoreVert
import androidx.compose.material.icons.filled.Notifications
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material3.Badge
import androidx.compose.material3.BadgedBox
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.dynamicDarkColorScheme
import androidx.compose.material3.dynamicLightColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.Saver
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.style.TextOverflow
import androidx.core.content.ContextCompat
import androidx.lifecycle.ProcessLifecycleOwner
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.viewmodel.compose.LocalViewModelStoreOwner
import androidx.lifecycle.viewmodel.compose.viewModel
import dev.yarvis.android.api.PtyIds
import dev.yarvis.android.api.UserTask
import dev.yarvis.android.api.WorkspaceTask
import dev.yarvis.android.lock.DeviceAuth
import dev.yarvis.android.lock.LockScreen
import dev.yarvis.android.lock.LockState
import dev.yarvis.android.ui.CodePromptDialog
import dev.yarvis.android.ui.approvals.ApprovalBanner
import dev.yarvis.android.ui.approvals.ApprovalBannerViewModel
import dev.yarvis.android.ui.artifacts.AppPlace
import dev.yarvis.android.ui.artifacts.ArtifactPane
import dev.yarvis.android.ui.artifacts.ArtifactsScreen
import dev.yarvis.android.ui.artifacts.ArtifactsViewModel
import dev.yarvis.android.ui.attention.AttentionDestination
import dev.yarvis.android.ui.attention.AttentionScreen
import dev.yarvis.android.ui.attention.AttentionViewModel
import dev.yarvis.android.ui.automations.AutomationsScreen
import dev.yarvis.android.ui.automations.AutomationsViewModel
import dev.yarvis.android.ui.chat.ChatListScreen
import dev.yarvis.android.ui.chat.ChatListViewModel
import dev.yarvis.android.ui.chat.ChatThreadScreen
import dev.yarvis.android.ui.chat.ChatThreadViewModel
import dev.yarvis.android.ui.factory.FactoryRunScreen
import dev.yarvis.android.ui.factory.FactoryRunViewModel
import dev.yarvis.android.ui.factory.FactoryScreen
import dev.yarvis.android.ui.factory.FactoryViewModel
import dev.yarvis.android.ui.factory.PlanReviewScreen
import dev.yarvis.android.ui.factory.PlanReviewViewModel
import dev.yarvis.android.ui.factory.ShapingRunScreen
import dev.yarvis.android.ui.factory.ShapingRunViewModel
import dev.yarvis.android.ui.files.FileEditorScreen
import dev.yarvis.android.ui.files.FileEditorViewModel
import dev.yarvis.android.ui.files.RepoFilesScreen
import dev.yarvis.android.ui.files.RepoFilesViewModel
import dev.yarvis.android.ui.files.fileName
import dev.yarvis.android.ui.headsdown.HeadsDownScreen
import dev.yarvis.android.ui.headsdown.HeadsDownSettingsViewModel
import dev.yarvis.android.ui.headsdown.HeadsDownViewModel
import dev.yarvis.android.ui.more.MoreScreen
import dev.yarvis.android.ui.signin.SignInScreen
import dev.yarvis.android.ui.signin.SignInViewModel
import dev.yarvis.android.ui.tasks.TasksScreen
import dev.yarvis.android.ui.tasks.TasksViewModel
import dev.yarvis.android.ui.tasks.workspaceNameFor
import dev.yarvis.android.ui.terminal.TerminalScreen
import dev.yarvis.android.ui.terminal.TerminalSessionsScreen
import dev.yarvis.android.ui.voice.ChatVoiceViewModel
import dev.yarvis.android.ui.workspaces.NewWorkspaceScreen
import dev.yarvis.android.ui.workspaces.NewWorkspaceViewModel
import dev.yarvis.android.ui.workspaces.TeammateScreen
import dev.yarvis.android.ui.workspaces.TeammatesScreen
import dev.yarvis.android.ui.workspaces.TeammatesViewModel
import dev.yarvis.android.ui.workspaces.TerminalTarget
import dev.yarvis.android.ui.workspaces.WorkspaceDetailScreen
import dev.yarvis.android.ui.workspaces.WorkspaceDetailViewModel
import dev.yarvis.android.ui.workspaces.WorkspaceListScreen
import dev.yarvis.android.ui.workspaces.WorkspaceListViewModel
import dev.yarvis.android.ui.workspaces.teammateName
import java.util.UUID
import kotlinx.coroutines.launch
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json

class MainActivity : ComponentActivity() {
    private val openAttention = mutableStateOf(false)

    private val notificationPermission = registerForActivityResult(ActivityResultContracts.RequestPermission()) {}

    private val container get() = (application as YarvisApp).container

    private val screenLock = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) {
        container.appLock.promptEnded(it.resultCode == RESULT_OK)
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        // Only a fresh launch follows the notification's extra; a rotation keeps the user's tab.
        if (savedInstanceState == null) openAttention.value = intent.getBooleanExtra(EXTRA_OPEN_ATTENTION, false)
        // With the lock on, the recents screen shows a blank card rather than what was open.
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            lifecycleScope.launch { container.appLock.enabled.collect { setRecentsScreenshotEnabled(!it) } }
        }
        setContent {
            YarvisTheme {
                YarvisRoot(container, openAttention, ::askForNotifications, ::unlock)
            }
        }
    }

    private fun unlock() {
        val lock = container.appLock
        if (!lock.beginPrompt()) return
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            // A prompt that can't open must not leave the lock waiting on it.
            runCatching { DeviceAuth.prompt(this, lock::promptEnded) }.onFailure { lock.promptEnded(false) }
        } else {
            DeviceAuth.screenLockIntent(this)?.let(screenLock::launch) ?: lock.promptEnded(false)
        }
    }

    /** Asked once signed in, when it's clear what the notifications are for. */
    private fun askForNotifications() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
        if (ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED) return
        notificationPermission.launch(Manifest.permission.POST_NOTIFICATIONS)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        if (intent.getBooleanExtra(EXTRA_OPEN_ATTENTION, false)) openAttention.value = true
    }

    companion object {
        const val EXTRA_OPEN_ATTENTION = "open_attention"
    }
}

@Serializable
internal enum class Tab(val label: String) {
    Chat("Chat"),
    Workspaces("Workspaces"),
    HeadsDown("Heads down"),
    Attention("Attention"),
    More("More"),
}

/** The pages the More tab lists, in order. They open on More's stack, so Back returns to the list. */
internal enum class MorePage(val route: Route) {
    Terminal(Route.TerminalSessions),
    Tasks(Route.Tasks),
    Artifacts(Route.Artifacts),
    Automations(Route.Automations),
    Factory(Route.Factory),
}

/** A screen within a tab. Each tab keeps a stack of these, and Back pops it. */
@Serializable
internal sealed interface Route {
    @Serializable
    data object ChatList : Route

    /** [key] is a session id, or a key made by newThreadKey(). */
    @Serializable
    data class ChatThread(val key: String) : Route

    @Serializable
    data object WorkspaceList : Route

    /** [name] titles the screen before the workspace loads. [harness] is the
     * agent the New Workspace form picked, for the detail's first start. */
    @Serializable
    data class Workspace(val id: String, val name: String, val harness: String? = null) : Route

    /** A workspace's agent team. */
    @Serializable
    data class Teammates(val workspaceId: String) : Route

    /** One teammate's terminal. [id] is its session id. */
    @Serializable
    data class Teammate(val workspaceId: String, val id: String, val name: String) : Route

    /** The files of one of a workspace's repos. */
    @Serializable
    data class RepoFiles(val workspaceId: String, val workspaceRepoId: String, val repoName: String, val worktreePath: String = "") : Route

    /** One of those files, open for editing. */
    @Serializable
    data class FileEditor(val workspaceId: String, val workspaceRepoId: String, val path: String) : Route

    /** The New workspace form, filled in when it opens from a task. [formId] tells apart two
     * forms for the same task, so the second doesn't open with the first one's edits. */
    @Serializable
    data class NewWorkspace(
        val name: String = "",
        val task: WorkspaceTask? = null,
        val startWork: Boolean = false,
        val formId: String = "",
    ) : Route

    @Serializable
    data object More : Route

    @Serializable
    data object Tasks : Route

    @Serializable
    data object Artifacts : Route

    @Serializable
    data class Artifact(val id: String) : Route

    @Serializable
    data object Automations : Route

    @Serializable
    data object Factory : Route

    @Serializable
    data class FactoryRun(val id: String) : Route

    @Serializable
    data class ShapingRun(val id: String) : Route

    /** The plan a shaping run wrote, over that run's page. */
    @Serializable
    data class PlanReview(val runId: String) : Route

    @Serializable
    data object TerminalSessions : Route

    @Serializable
    data class Terminal(val sessionId: String, val title: String, val cwd: String?) : Route

    @Serializable
    data object HeadsDown : Route

    @Serializable
    data object Attention : Route
}

internal fun Tab.root(): Route = when (this) {
    Tab.Chat -> Route.ChatList
    Tab.Workspaces -> Route.WorkspaceList
    Tab.HeadsDown -> Route.HeadsDown
    Tab.Attention -> Route.Attention
    Tab.More -> Route.More
}

/** The open tab and every tab's stack, so switching tabs keeps where each one was. */
@Serializable
internal data class NavState(
    val tab: Tab = Tab.Chat,
    val stacks: Map<Tab, List<Route>> = Tab.entries.associateWith { listOf(it.root()) },
    /** An artifact the open chat should show over its messages. The chat takes it and clears it. */
    val chatArtifact: String? = null,
) {
    val stack: List<Route> get() = stacks[tab] ?: listOf(tab.root())
    val top: Route get() = stack.last()

    fun select(tab: Tab) = copy(tab = tab)

    /** Tapping the open tab again goes back to its first screen, or to a file open for editing under this one. */
    fun reselect() = copy(stacks = stacks + (tab to keptFor(tab)))

    fun push(route: Route) = copy(stacks = stacks + (tab to stack + route))

    fun replaceTop(route: Route) = copy(stacks = stacks + (tab to stack.dropLast(1) + route))

    fun pop() = if (stack.size > 1) copy(stacks = stacks + (tab to stack.dropLast(1))) else this

    /**
     * Goes where an attention item points, building that tab's stack so Back
     * walks up from it: a workspace's terminal sits over the workspace, which
     * sits over the list, or over a file open for editing (see [keptFor]).
     */
    fun open(destination: AttentionDestination): NavState = when (destination) {
        is AttentionDestination.Workspace -> {
            val terminal = destination.terminal?.let { id ->
                val kind = if (PtyIds.isAgentOrReview(id)) "Claude" else "shell"
                Route.Terminal(id, "${destination.name} · $kind", cwd = null)
            }
            show(Tab.Workspaces, listOfNotNull(Route.WorkspaceList, Route.Workspace(destination.workspaceId, destination.name), terminal))
        }
        is AttentionDestination.Terminal ->
            show(Tab.More, listOf(Route.More, Route.TerminalSessions, Route.Terminal(destination.sessionKey, "Terminal", cwd = null)))
        is AttentionDestination.ChatThread -> show(Tab.Chat, listOf(Route.ChatList, Route.ChatThread(destination.sessionId)))
        is AttentionDestination.Artifact ->
            show(Tab.More, listOf(Route.More, Route.Artifacts, Route.Artifact(destination.id)))
        is AttentionDestination.FactoryRun ->
            show(Tab.More, listOf(Route.More, Route.Factory, Route.FactoryRun(destination.runId)))
        AttentionDestination.HeadsDown -> show(Tab.HeadsDown, listOf(Route.HeadsDown))
    }

    /** Opens the Automations page over the More list. */
    fun openAutomations(): NavState = show(Tab.More, listOf(Route.More, Route.Automations))

    /** Opens the New workspace form over what [keptFor] keeps, normally the workspace list, with the task's name and link filled in. */
    fun openNewWorkspace(task: UserTask, startWork: Boolean, formId: String = UUID.randomUUID().toString()): NavState {
        val form = Route.NewWorkspace(workspaceNameFor(task), WorkspaceTask(task.id, task.title), startWork, formId)
        return show(Tab.Workspaces, listOf(Route.WorkspaceList, form))
    }

    /** Goes where a `yarvis://tab/` link points. A tab opens as it was left, as tapping it does. */
    fun open(place: AppPlace): NavState = when (place) {
        AppPlace.Chat -> select(Tab.Chat)
        AppPlace.Workspaces -> select(Tab.Workspaces)
        AppPlace.HeadsDown -> select(Tab.HeadsDown)
        AppPlace.Terminal -> show(Tab.More, listOf(Route.More, Route.TerminalSessions))
        AppPlace.Tasks -> show(Tab.More, listOf(Route.More, Route.Tasks))
        AppPlace.Automations -> openAutomations()
        AppPlace.Factory -> show(Tab.More, listOf(Route.More, Route.Factory))
    }

    /** Shows an artifact with the chat open on the Chat tab, or with a new one when only the list is. */
    fun openBesideChat(artifactId: String): NavState {
        val chat = stacks[Tab.Chat].orEmpty()
        val stack = if (chat.lastOrNull() is Route.ChatThread) chat else listOf(Route.ChatList, Route.ChatThread(newThreadKey()))
        return show(Tab.Chat, stack).copy(chatArtifact = artifactId)
    }

    /** [stack] starts with the tab's first screen, which [keptFor] already supplies. */
    private fun show(tab: Tab, stack: List<Route>) = copy(tab = tab, stacks = stacks + (tab to keptFor(tab) + stack.drop(1)))

    /**
     * What stays on [tab] when it's sent elsewhere: its first screen, or everything up to a file
     * open for editing, which may have unsaved text that only its own page asks about.
     */
    private fun keptFor(tab: Tab): List<Route> {
        val stack = stacks[tab].orEmpty()
        val editor = stack.indexOfLast { it is Route.FileEditor }
        return if (editor < 0) listOf(tab.root()) else stack.take(editor + 1)
    }

    /**
     * A key per screen on every stack, the open tab's top last. A key names the
     * sign-in, tab, depth and route, so a screen keeps its key across a rotation.
     */
    fun routeKeys(sessionId: String): Set<String> {
        fun keysOf(tab: Tab) = (stacks[tab] ?: listOf(tab.root())).mapIndexed { depth, route ->
            "$sessionId/$tab/$depth/" + navJson.encodeToString(Route.serializer(), route)
        }
        return (Tab.entries.filter { it != tab }.flatMap(::keysOf) + keysOf(tab)).toCollection(LinkedHashSet())
    }
}

private val navJson = Json { ignoreUnknownKeys = true }

internal fun NavState.encode(): String = navJson.encodeToString(NavState.serializer(), this)

/** Starts over when another version of the app saved a tab or a route this one doesn't have. */
internal fun decodeNavState(saved: String): NavState =
    runCatching { navJson.decodeFromString(NavState.serializer(), saved) }.getOrDefault(NavState())

/** Saved as JSON, so the stacks outlive a rotation and a process restart. */
private val NavStateSaver = Saver<MutableState<NavState>, String>(
    save = { it.value.encode() },
    restore = { saved -> mutableStateOf(decodeNavState(saved)) },
)

/** A thread that gets its session when the first message is sent. Each "New chat" gets its own. */
private const val NEW_THREAD_PREFIX = "new:"

private fun newThreadKey() = NEW_THREAD_PREFIX + UUID.randomUUID()

@Composable
private fun YarvisRoot(
    container: AppContainer,
    openAttention: MutableState<Boolean>,
    askForNotifications: () -> Unit,
    unlock: () -> Unit,
) {
    val auth by container.auth.collectAsStateWithLifecycle()
    val routeStores = viewModel<RouteStoresViewModel>().stores
    when (val state = auth) {
        AuthState.Loading -> Box(Modifier.fillMaxSize(), contentAlignment = Alignment.Center) { CircularProgressIndicator() }
        is AuthState.SignedOut -> Scaffold { padding ->
            // Signing out closes every screen, terminals' sockets included.
            LaunchedEffect(Unit) { routeStores.clearAll() }
            val vm = viewModel(key = "signin:${state.lastServerUrl}") { SignInViewModel(container.signInGateway, state.lastServerUrl) }
            SignInScreen(vm, state.notice, Modifier.padding(padding))
        }
        is AuthState.SignedIn -> {
            LaunchedEffect(Unit) { askForNotifications() }
            SignedInScreens(container, state.session, openAttention, routeStores, unlock)
        }
    }
    // A write that needs a fresh code waits for the unlock rather than asking over the lock screen.
    val lock by container.appLock.state.collectAsStateWithLifecycle()
    if (auth !is AuthState.SignedIn || lock == LockState.Unlocked) CodePromptDialog(container.codePrompt)
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun SignedInScreens(
    container: AppContainer,
    session: SignedInSession,
    openAttention: MutableState<Boolean>,
    routeStores: RouteStores,
    unlock: () -> Unit,
) {
    var nav by rememberSaveable(saver = NavStateSaver) { mutableStateOf(NavState()) }
    LaunchedEffect(openAttention.value) {
        if (openAttention.value) {
            nav = nav.select(Tab.Attention)
            openAttention.value = false
        }
    }
    // Below the nav state, so the stacks are still there once the app unlocks. The
    // screens themselves leave composition, so nothing of them stays on screen or
    // reachable by the keyboard; their `remember` state, such as a chat draft, is lost.
    val lock by container.appLock.state.collectAsStateWithLifecycle()
    if (lock != LockState.Unlocked) {
        LockScreen(container.appLock, lock, unlock)
        return
    }
    val attention by session.attention.state.collectAsStateWithLifecycle()
    val pending = attention.items.size + attention.approvals.size

    DisposableEffect(nav.tab) {
        container.notifier.attentionVisible = nav.tab == Tab.Attention
        onDispose { container.notifier.attentionVisible = false }
    }
    BackHandler(enabled = nav.stack.size > 1) { nav = nav.pop() }

    // Runs after every change to the stacks, so a screen that left one is cleared.
    SideEffect { routeStores.retain(nav.routeKeys(session.id)) }

    val top = nav.top
    val openTerminal = { target: TerminalTarget -> nav = nav.push(Route.Terminal(target.sessionId, target.title, target.cwd)) }

    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text(title(top), maxLines = 1, overflow = TextOverflow.Ellipsis) },
                navigationIcon = {
                    if (nav.stack.size > 1) {
                        // The same as the system's Back, so it closes an artifact open over a chat before leaving the chat.
                        val back = LocalOnBackPressedDispatcherOwner.current?.onBackPressedDispatcher
                        IconButton(onClick = { back?.onBackPressed() }) {
                            Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Back")
                        }
                    }
                },
                actions = { AppMenu(container) },
            )
        },
        bottomBar = {
            // A terminal and the file editor get the whole height; Back leaves them.
            if (top !is Route.Terminal && top !is Route.Teammate && top !is Route.FileEditor) {
                NavigationBar {
                    for (tab in Tab.entries) {
                        NavigationBarItem(
                            selected = nav.tab == tab,
                            onClick = { nav = if (nav.tab == tab) nav.reselect() else nav.select(tab) },
                            icon = {
                                if (tab == Tab.Attention) {
                                    BadgedBox(badge = { if (pending > 0) Badge { Text("$pending") } }) { TabIcon(tab) }
                                } else {
                                    TabIcon(tab)
                                }
                            },
                            label = { Text(tab.label, maxLines = 1) },
                        )
                    }
                }
            }
        },
    ) { padding ->
        val topKey = nav.routeKeys(session.id).last()
        val owner = remember(topKey) { routeStores.owner(topKey) }
        Column(Modifier.fillMaxSize().padding(padding).consumeWindowInsets(padding)) {
            // The Attention tab lists approvals itself.
            if (nav.tab != Tab.Attention) {
                val banner = viewModel(key = "approval-banner:${session.id}") { ApprovalBannerViewModel(session.attention, session.writes) }
                ApprovalBanner(attention.approvals, banner)
            }
            key(topKey) {
                CompositionLocalProvider(LocalViewModelStoreOwner provides owner) {
                    RouteContent(top, nav.chatArtifact, container, session, navigate = { nav = it(nav) }, openTerminal = openTerminal)
                }
            }
        }
    }
}

/** One screen's content. [navigate] applies a change to the stacks. */
@Composable
private fun RouteContent(
    top: Route,
    chatArtifact: String?,
    container: AppContainer,
    session: SignedInSession,
    navigate: ((NavState) -> NavState) -> Unit,
    openTerminal: (TerminalTarget) -> Unit,
) {
    when (top) {
        Route.ChatList -> {
            val vm = viewModel(key = "chats:${session.id}") { ChatListViewModel(session.client, session.chatTurns, session.writes) }
            ChatListScreen(vm, onOpen = { thread -> navigate { it.push(Route.ChatThread(thread ?: newThreadKey())) } })
        }
        is Route.ChatThread -> {
            val vm = viewModel(key = "thread:${session.id}:${top.key}") {
                ChatThreadViewModel(
                    session.client,
                    session.client,
                    container.chatModelPrefs,
                    session.chatTurns,
                    session.writes,
                    sessionId = top.key.takeUnless { it.startsWith(NEW_THREAD_PREFIX) },
                    threadKey = top.key,
                )
            }
            val voice = viewModel(key = "voice:${session.id}:${top.key}") {
                ChatVoiceViewModel(
                    session.client,
                    container.voiceDevices,
                    vm,
                    ProcessLifecycleOwner.get().lifecycle,
                    session.signingOut,
                )
            }
            LaunchedEffect(chatArtifact) {
                if (chatArtifact == null) return@LaunchedEffect
                vm.openArtifact(chatArtifact)
                navigate { it.copy(chatArtifact = null) }
            }
            ChatThreadScreen(vm, voice.session, session.client, onOpenPlace = { place -> navigate { it.open(place) } })
        }
        Route.WorkspaceList -> {
            val vm = viewModel(key = "workspaces:${session.id}") { WorkspaceListViewModel(session.client, container.workspaceListPrefs) }
            WorkspaceListScreen(
                vm,
                onOpen = { ws -> navigate { it.push(Route.Workspace(ws.id, ws.name)) } },
                onNew = { navigate { it.push(Route.NewWorkspace()) } },
                onOpenRun = { id -> navigate { it.push(Route.FactoryRun(id)) } },
            )
        }
        is Route.Workspace -> {
            val vm = viewModel(key = "workspace:${session.id}:${top.id}") {
                WorkspaceDetailViewModel(session.client, session.client, top.id, session.writes, top.harness)
            }
            WorkspaceDetailScreen(
                vm,
                onOpenTerminal = openTerminal,
                onOpenTeammates = { navigate { it.push(Route.Teammates(top.id)) } },
                onOpenFiles = { repo -> navigate { it.push(Route.RepoFiles(top.id, repo.id, repo.repo.name, repo.worktreePath)) } },
            )
        }
        is Route.RepoFiles -> {
            val vm = viewModel(key = "files:${session.id}:${top.workspaceRepoId}") {
                RepoFilesViewModel(session.client, top.workspaceId, top.workspaceRepoId, top.worktreePath)
            }
            RepoFilesScreen(vm, top.repoName, onOpenFile = { path -> navigate { it.push(Route.FileEditor(top.workspaceId, top.workspaceRepoId, path)) } })
        }
        is Route.FileEditor -> {
            val vm = viewModel(key = "file:${session.id}:${top.workspaceRepoId}:${top.path}") {
                FileEditorViewModel(session.client, top.workspaceId, top.workspaceRepoId, top.path, session.writes)
            }
            FileEditorScreen(vm, top.path, onClose = { navigate { if (it.top == top) it.pop() else it } })
        }
        is Route.Teammates -> {
            val vm = viewModel(key = "teammates:${session.id}:${top.workspaceId}") { TeammatesViewModel(session.client, top.workspaceId) }
            TeammatesScreen(vm, onOpen = { navigate { nav -> nav.push(Route.Teammate(top.workspaceId, it.id, teammateName(it))) } })
        }
        is Route.Teammate -> {
            val vm = viewModel(key = "teammates:${session.id}:${top.workspaceId}") { TeammatesViewModel(session.client, top.workspaceId) }
            TeammateScreen(vm, top.id) { modifier ->
                TerminalScreen(
                    pty = session.client,
                    sessionId = top.id,
                    title = top.name,
                    cwd = null,
                    onSignedOut = { container.onSessionRevoked(session) },
                    modifier = modifier,
                    viewModelKey = session.id,
                )
            }
        }
        is Route.NewWorkspace -> {
            val vm = viewModel(key = "new-workspace:${session.id}") {
                NewWorkspaceViewModel(session.client, session.writes, top.name, top.task, top.startWork)
            }
            NewWorkspaceScreen(
                vm,
                // The form's pick rides along on the route, so the detail's
                // first start uses it instead of the default.
                onCreated = { ws ->
                    navigate { it.replaceTop(Route.Workspace(ws.id, ws.name, vm.state.value.pickedHarness)) }
                },
                onCancel = { navigate { it.pop() } },
            )
        }
        Route.More -> MoreScreen(MorePage.entries, onOpen = { page -> navigate { it.push(page.route) } })
        Route.Tasks -> {
            val vm = viewModel(key = "tasks:${session.id}") { TasksViewModel(session.client, session.writes) }
            TasksScreen(vm, onNewWorkspace = { task, startWork -> navigate { it.openNewWorkspace(task, startWork) } })
        }
        Route.Artifacts -> {
            val vm = viewModel(key = "artifacts:${session.id}") { ArtifactsViewModel(session.client, session.writes) }
            ArtifactsScreen(vm, onOpen = { id -> navigate { it.push(Route.Artifact(id)) } })
        }
        is Route.Artifact ->
            ArtifactPane(
                session.client,
                top.id,
                onOpenArtifact = { id -> navigate { it.push(Route.Artifact(id)) } },
                onOpenPlace = { place -> navigate { it.open(place) } },
                onOpenBesideChat = { navigate { it.openBesideChat(top.id) } },
            )
        Route.Automations -> {
            val vm = viewModel(key = "automations:${session.id}") {
                AutomationsViewModel(session.client, session.client, session.writes, workspaces = { session.client.workspaces(badges = false) })
            }
            AutomationsScreen(
                vm,
                onOpenHeadsDown = { navigate { it.open(AttentionDestination.HeadsDown) } },
                onOpenWorkspace = { id, name -> navigate { it.open(AttentionDestination.Workspace(id, name, terminal = null)) } },
                onOpenArtifact = { id -> navigate { it.push(Route.Artifact(id)) } },
            )
        }
        Route.Factory -> {
            val vm = viewModel(key = "factory:${session.id}") {
                FactoryViewModel(session.client, session.client, session.client, session.writes)
            }
            FactoryScreen(
                vm,
                serverUrl = session.serverUrl.toString(),
                onOpenRun = { id -> navigate { it.push(Route.FactoryRun(id)) } },
                onOpenShaping = { id -> navigate { it.push(Route.ShapingRun(id)) } },
            )
        }
        is Route.FactoryRun -> {
            val vm = viewModel(key = "factory-run:${session.id}:${top.id}") {
                FactoryRunViewModel(session.client, session.client, top.id, session.writes)
            }
            FactoryRunScreen(
                vm,
                serverUrl = session.serverUrl.toString(),
                onOpenWorkspace = { id -> navigate { it.push(Route.Workspace(id, "Workspace")) } },
                onOpenHeadsDown = { navigate { it.open(AttentionDestination.HeadsDown) } },
            )
        }
        is Route.ShapingRun -> {
            val vm = viewModel(key = "shaping-run:${session.id}:${top.id}") {
                ShapingRunViewModel(session.client, session.client, top.id, session.writes)
            }
            ShapingRunScreen(
                vm,
                onOpenTerminal = openTerminal,
                onOpenWorkspace = { id -> navigate { it.push(Route.Workspace(id, "Workspace")) } },
                onOpenBuild = { id -> navigate { it.push(Route.FactoryRun(id)) } },
                onReviewPlan = { navigate { it.push(Route.PlanReview(top.id)) } },
            )
        }
        is Route.PlanReview -> {
            val vm = viewModel(key = "plan-review:${session.id}:${top.runId}") {
                PlanReviewViewModel(session.client, top.runId, session.writes)
            }
            // Leaves only this screen: the reply may land after the user has gone elsewhere.
            val close = { navigate { if (it.top == top) it.pop() else it } }
            PlanReviewScreen(vm, onAccepted = close, onBack = close)
        }
        Route.TerminalSessions -> TerminalSessionsScreen(
            pty = session.client,
            writes = session.writes,
            onOpen = { sessionId, title -> openTerminal(TerminalTarget(sessionId, title, null)) },
            viewModelKey = session.id,
        )
        is Route.Terminal -> {
            TerminalScreen(
                pty = session.client,
                sessionId = top.sessionId,
                title = top.title,
                cwd = top.cwd,
                onSignedOut = { container.onSessionRevoked(session) },
                viewModelKey = session.id,
            )
        }
        Route.HeadsDown -> {
            val vm = viewModel(key = "heads-down:${session.id}") {
                HeadsDownViewModel(session.client, session.client, session.attention, session.signingOut, session.writes, workspaces = { session.client.workspaces(badges = false) })
            }
            val settings = viewModel(key = "heads-down-settings:${session.id}") {
                HeadsDownSettingsViewModel(session.client, session.signingOut, session.writes, session.client::providers, onSaved = vm::refresh)
            }
            HeadsDownScreen(
                vm,
                settings,
                onOpenWorkspace = { id, name -> navigate { it.open(AttentionDestination.Workspace(id, name, terminal = null)) } },
                onOpenArtifact = { id -> navigate { it.open(AttentionDestination.Artifact(id)) } },
                onOpenAutomations = { navigate { it.openAutomations() } },
            )
        }
        Route.Attention -> {
            val vm = viewModel(key = "attention:${session.id}") {
                AttentionViewModel(session.client, session.attention, session.writes)
            }
            AttentionScreen(vm, onNavigate = { destination -> navigate { it.open(destination) } })
        }
    }
}

internal fun title(route: Route): String = when (route) {
    Route.ChatList, is Route.ChatThread -> "Chat"
    Route.WorkspaceList -> "Workspaces"
    is Route.Workspace -> route.name
    is Route.Teammates -> "Teammates"
    is Route.Teammate -> route.name
    is Route.RepoFiles -> "${route.repoName} files"
    is Route.FileEditor -> fileName(route.path)
    is Route.NewWorkspace -> "New workspace"
    Route.More -> "More"
    Route.Tasks -> "Tasks"
    Route.Artifacts -> "Artifacts"
    is Route.Artifact -> "Artifact"
    Route.Automations -> "Automations"
    Route.Factory -> "Factory"
    is Route.FactoryRun -> "Factory run"
    is Route.ShapingRun -> "Shaping"
    is Route.PlanReview -> "Review the plan"
    Route.TerminalSessions -> "Terminal"
    is Route.Terminal -> route.title
    Route.HeadsDown -> "Heads down"
    Route.Attention -> "Attention"
}

/** Settings that belong to this phone, and signing out. */
@Composable
private fun AppMenu(container: AppContainer) {
    var open by remember { mutableStateOf(false) }
    val lockEnabled by container.appLock.enabled.collectAsStateWithLifecycle()
    val context = LocalContext.current
    // Read when the menu opens, so a screen lock set up meanwhile counts.
    val canLock = remember(open) { DeviceAuth.canAuthenticate(context) }
    Box {
        IconButton(onClick = { open = true }) { Icon(Icons.Filled.MoreVert, contentDescription = "Menu") }
        DropdownMenu(expanded = open, onDismissRequest = { open = false }) {
            DropdownMenuItem(
                text = {
                    Column {
                        Text("Require unlock")
                        if (!canLock) Text("Set up a screen lock first", style = MaterialTheme.typography.bodySmall)
                    }
                },
                trailingIcon = { Checkbox(checked = lockEnabled, onCheckedChange = null) },
                enabled = canLock || lockEnabled,
                onClick = { container.appLock.setEnabled(!lockEnabled) },
            )
            DropdownMenuItem(text = { Text("Sign out") }, onClick = {
                open = false
                container.signOut()
            })
        }
    }
}

@Composable
private fun TabIcon(tab: Tab) {
    val icon = when (tab) {
        Tab.Chat -> Icons.Filled.Email
        Tab.Workspaces -> Icons.Filled.Build
        Tab.HeadsDown -> Icons.Filled.PlayArrow
        Tab.Attention -> Icons.Filled.Notifications
        Tab.More -> Icons.Filled.Menu
    }
    Icon(icon, contentDescription = null)
}

/** The wallpaper's colours on Android 12 and later, Material's defaults before that. */
@Composable
private fun YarvisTheme(content: @Composable () -> Unit) {
    val dark = isSystemInDarkTheme()
    val colors = when {
        Build.VERSION.SDK_INT >= Build.VERSION_CODES.S -> {
            val context = LocalContext.current
            if (dark) dynamicDarkColorScheme(context) else dynamicLightColorScheme(context)
        }
        dark -> darkColorScheme()
        else -> lightColorScheme()
    }
    MaterialTheme(colorScheme = colors, content = content)
}
