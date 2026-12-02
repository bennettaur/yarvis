import Foundation
import Observation
import YarvisClient

/// The Omni page: a canvas of widgets the model lays out from a description,
/// the Builder conversation that edits it, and saved layouts.
@MainActor @Observable
final class OmniModel {
    unowned let app: AppModel
    private let client: YarvisClient
    private let serverDefaults: ServerDefaults

    private(set) var providers: [ProviderInfo] = []
    private(set) var provider = ""
    private(set) var model = ""

    /// The layout on the canvas. Kept per server, since it can name that
    /// server's workspaces, and survives switching pages and relaunching.
    private(set) var spec: JSONValue? {
        didSet {
            serverDefaults.set(spec.flatMap { $0.isOmniSpecWithContent ? try? JSONEncoder().encode($0) : nil },
                               Self.specKey)
            dropRemovedWidgetState()
        }
    }
    private(set) var messages: [OmniMessage] {
        didSet { serverDefaults.set(messages.isEmpty ? nil : try? JSONEncoder().encode(messages), Self.messagesKey) }
    }
    /// The reply as it streams.
    private(set) var streaming = ""
    var input = ""
    private(set) var busy = false
    var error: String?

    private(set) var layouts: [OmniLayoutSummary] = []
    var layoutName = ""
    private(set) var loadedId = ""

    var builderCollapsed = UserDefaults.standard.bool(forKey: OmniModel.collapsedKey) {
        didSet { UserDefaults.standard.set(builderCollapsed, forKey: Self.collapsedKey) }
    }

    /// Widgets that keep state of their own, by element key, so a re-render
    /// or a follow-up edit doesn't reset them. Made while a view renders,
    /// so they aren't observed.
    @ObservationIgnored private var chatThreads: [String: ChatThread] = [:]
    @ObservationIgnored private var calendars: [String: (view: CalendarWidgetView, model: CalendarModel)] = [:]
    private var buildTask: Task<Void, Never>?

    private static let specKey = "yarvis.omni.spec"
    private static let messagesKey = "yarvis.omni.messages"
    private static let collapsedKey = "yarvis.omni.builderCollapsed"

    init(app: AppModel, client: YarvisClient) {
        self.app = app
        self.client = client
        serverDefaults = ServerDefaults(server: client.baseURL)
        spec = serverDefaults.data(Self.specKey).flatMap { omniLoadableSpec(data: $0) }
        messages = serverDefaults.data(Self.messagesKey)
            .flatMap { try? JSONDecoder().decode([OmniMessage].self, from: $0) } ?? []
    }

    var hasContent: Bool { spec?.isOmniSpecWithContent == true }
    var canBuild: Bool { !busy && !provider.isEmpty && !model.isEmpty }

    // MARK: Interface for AppModel

    func handle(_ event: ServerEvent) {
        if event.kind == "sidecar.started" { resync() }
    }

    func resync() {
        loadProviders()
        refreshLayouts()
    }

    func stop() {
        buildTask?.cancel()
        for thread in chatThreads.values { thread.stop() }
        for kept in calendars.values { kept.model.stop() }
    }

    // MARK: Model pick

    private func loadProviders() {
        Task {
            do {
                providers = try await client.chatProviders()
                let pick = defaultChatModel(providers, savedProvider: serverDefaults.string(ChatModel.providerKey),
                                            savedModel: serverDefaults.string(ChatModel.modelKey))
                if let pick, provider.isEmpty || !offers(provider, model) {
                    provider = pick.provider
                    model = pick.model
                }
            } catch {
                self.error = error.localizedDescription
            }
        }
    }

    private func offers(_ provider: String, _ model: String) -> Bool {
        providers.first { $0.id == provider }?.models.contains { $0.id == model } ?? false
    }

    func models(for provider: String) -> [String] {
        providers.first { $0.id == provider }?.models.map(\.id) ?? []
    }

    /// A new provider starts on its first model.
    func choose(provider: String) {
        self.provider = provider
        model = models(for: provider).first ?? ""
        remember()
    }

    func choose(model: String) {
        self.model = model
        remember()
    }

    private func remember() {
        if !provider.isEmpty { serverDefaults.set(provider, ChatModel.providerKey) }
        if !model.isEmpty { serverDefaults.set(model, ChatModel.modelKey) }
    }

    // MARK: Building

    func send(_ text: String) {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, canBuild else { return }
        let current = hasContent ? spec : nil
        let request: [OmniMessage]
        do {
            request = try omniRequestMessages(history: messages, prompt: trimmed, currentSpec: current)
        } catch {
            self.error = error.localizedDescription
            return
        }
        input = ""
        messages.append(OmniMessage(role: "user", content: trimmed))
        busy = true
        error = nil
        let (provider, model) = (provider, model)
        buildTask = Task {
            var build = OmniBuild(current: current)
            do {
                let stream = try client.generateOmni(messages: request, provider: provider, model: model)
                for try await event in stream {
                    if build.handle(event) { spec = build.spec }
                    streaming = build.prose
                }
                if build.finish() { spec = build.spec }
            } catch {
                if build.finish(thrown: error) { spec = build.spec }
            }
            if let reply = build.reply { messages.append(OmniMessage(role: "assistant", content: reply)) }
            self.error = build.error
            streaming = ""
            busy = false
        }
    }

    /// Clears the canvas and the conversation.
    func reset() {
        dropWidgetState()
        spec = nil
        messages = []
        streaming = ""
        error = nil
        loadedId = ""
    }

    // MARK: Saved layouts

    /// Layouts need the database; without it the list stays empty.
    func refreshLayouts() {
        Task {
            if let list = try? await client.omniLayouts() { layouts = list }
        }
    }

    func save() {
        let name = layoutName.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !name.isEmpty, hasContent, !busy, let spec else { return }
        Task {
            do {
                let saved = try await client.saveOmniLayout(name: name, spec: spec)
                layoutName = ""
                loadedId = saved.id
                error = nil
                refreshLayouts()
            } catch {
                self.error = "Could not save layout: \(error.localizedDescription)"
            }
        }
    }

    /// Loading a layout clears the Builder conversation.
    func load(_ id: String) {
        guard !id.isEmpty else { return }
        Task {
            do {
                let layout = try await client.omniLayout(id: id)
                guard let loaded = omniLoadableSpec(layout.spec) else {
                    error = "Could not load layout: it is too large to show."
                    return
                }
                dropWidgetState()
                spec = loaded
                messages = []
                streaming = ""
                error = nil
                loadedId = id
            } catch {
                self.error = "Could not load layout: \(error.localizedDescription)"
            }
        }
    }

    func deleteLoaded() {
        guard !loadedId.isEmpty else { return }
        let id = loadedId
        Task {
            do {
                try await client.deleteOmniLayout(id: id)
                loadedId = ""
                refreshLayouts()
            } catch {
                self.error = "Could not delete layout: \(error.localizedDescription)"
            }
        }
    }

    // MARK: Widget state

    /// A Chat widget's thread: a new, empty conversation each time the layout loads.
    func chatThread(_ key: String) -> ChatThread? {
        if let thread = chatThreads[key] { return thread }
        guard let thread = app.chat?.detachedThread() else { return nil }
        chatThreads[key] = thread
        return thread
    }

    /// A calendar widget's model, or nil for any other type. A model is kept
    /// for one view, so an edit that turns a week widget into a month one
    /// gets a new model in the right mode.
    func calendar(_ key: String, _ element: OmniElement) -> CalendarModel? {
        guard let view = Self.calendarView(element) else { return nil }
        if let kept = calendars[key], kept.view == view { return kept.model }
        calendars[key]?.model.stop()
        let calendar = CalendarModel(app: app, client: client)
        calendar.mode = view.mode
        calendar.orientation = view.orientation
        calendars[key] = (view, calendar)
        return calendar
    }

    private static func calendarView(_ element: OmniElement) -> CalendarWidgetView? {
        switch element.type {
        case "Calendar": return CalendarWidgetView(mode: .agenda, orientation: .vertical)
        case "CalendarWeek": return CalendarWidgetView(mode: .week, orientation: .vertical)
        case "CalendarMonth": return CalendarWidgetView(mode: .month, orientation: .vertical)
        case "CalendarDay":
            return CalendarWidgetView(mode: .day,
                                      orientation: element.string("orientation") == "horizontal" ? .horizontal : .vertical)
        default: return nil
        }
    }

    private func dropWidgetState() {
        for thread in chatThreads.values { release(thread) }
        for kept in calendars.values { kept.model.stop() }
        chatThreads = [:]
        calendars = [:]
    }

    /// Stops the widget models whose element left the layout or changed view,
    /// so a removed calendar stops refreshing and a removed chat stops its turn.
    private func dropRemovedWidgetState() {
        guard !chatThreads.isEmpty || !calendars.isEmpty else { return }
        guard let spec, spec.isOmniSpecWithContent else {
            dropWidgetState()
            return
        }
        for (key, thread) in chatThreads where spec.omniElement(key)?.type != "Chat" {
            release(thread)
            chatThreads[key] = nil
        }
        for (key, kept) in calendars where spec.omniElement(key).flatMap(Self.calendarView) != kept.view {
            kept.model.stop()
            calendars[key] = nil
        }
    }

    private func release(_ thread: ChatThread) {
        if let chat = app.chat { chat.releaseDetached(thread) } else { thread.stop() }
    }
}

/// Which calendar view a calendar widget shows.
struct CalendarWidgetView: Equatable {
    var mode: CalendarModel.Mode
    var orientation: CalendarModel.Orientation
}
