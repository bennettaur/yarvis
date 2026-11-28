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
    @ObservationIgnored private var calendars: [String: CalendarModel] = [:]
    private var buildTask: Task<Void, Never>?

    private static let specKey = "yarvis.omni.spec"
    private static let messagesKey = "yarvis.omni.messages"
    private static let collapsedKey = "yarvis.omni.builderCollapsed"

    init(app: AppModel, client: YarvisClient) {
        self.app = app
        self.client = client
        serverDefaults = ServerDefaults(server: client.baseURL)
        let savedSpec = serverDefaults.data(Self.specKey).flatMap { try? JSONDecoder().decode(JSONValue.self, from: $0) }
        spec = savedSpec?.isOmniSpecWithContent == true ? savedSpec : nil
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
        for calendar in calendars.values { calendar.stop() }
    }

    /// The page came on screen.
    func appeared() {
        resync()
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
        let history = messages
        let current = hasContent ? spec : nil
        input = ""
        messages.append(OmniMessage(role: "user", content: trimmed))
        busy = true
        error = nil
        let request = omniRequestMessages(history: history, prompt: trimmed, currentSpec: current)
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
                dropWidgetState()
                spec = layout.spec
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

    /// Keyed by the view too, so an edit that turns a week widget into a
    /// month one gets a model in the right mode.
    func calendar(_ key: String, mode: CalendarModel.Mode,
                  orientation: CalendarModel.Orientation = .vertical) -> CalendarModel {
        let cacheKey = "\(key):\(mode.rawValue):\(orientation.rawValue)"
        if let calendar = calendars[cacheKey] { return calendar }
        let calendar = CalendarModel(app: app, client: client)
        calendar.mode = mode
        calendar.orientation = orientation
        calendars[cacheKey] = calendar
        return calendar
    }

    private func dropWidgetState() {
        for thread in chatThreads.values { thread.stop() }
        for calendar in calendars.values { calendar.stop() }
        chatThreads = [:]
        calendars = [:]
    }

    var widgetClient: YarvisClient { client }
}
