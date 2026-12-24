import AppKit
import Foundation
import Observation
import YarvisClient

/// A line under a section: green when it reports a success, red otherwise.
struct VoiceNotice: Equatable {
    var ok: Bool
    var text: String
}

/// The Voice page: the local speech server, saved voices and the studio, as
/// the web's `VoicePanel`. Which backends a spoken chat turn uses stays in
/// Settings → Voice.
@MainActor @Observable
final class VoiceModel {
    private unowned let app: AppModel
    private let client: YarvisClient

    private(set) var config: VoiceConfig?
    private(set) var voices: [VoiceProfile] = []
    private(set) var providers: [VoiceProviderInfo] = []
    private(set) var chatProviders: [ProviderInfo] = []
    private(set) var takes: [StudioTake] = []
    var server: SpeechServerStatus? { serverCheck.status }
    private(set) var localModels: [LocalModelStatus] = []
    /// A full load is running, so the page shows a spinner until the config arrives.
    private(set) var loading = false
    /// The last status check; `server` is its status.
    private(set) var serverCheck = SpeechServerCheck()
    /// The first failed read, in the web's order, or a failed config save.
    private var loadErrors: [String: String] = [:]
    private var saveError: String?

    // Local speech server
    var portText = ""
    private(set) var serverBusy = false
    private(set) var serverNotice: VoiceNotice?

    // Voices
    var form = VoiceProfileInput()
    private(set) var voicesNotice: VoiceNotice?
    private(set) var recordingFor: String?
    private(set) var busyVoice: String?
    private(set) var recorderError: String?

    // Studio
    var studioText = "" {
        didSet {
            let clamped = clampUTF16(studioText, to: maxStudioTextChars)
            if clamped != studioText { studioText = clamped }
        }
    }
    var studioLanguageText = "" {
        didSet {
            let clamped = clampUTF16(studioLanguageText, to: maxStudioLanguageChars)
            if clamped != studioLanguageText { studioLanguageText = clamped }
        }
    }
    var selectedVoices: [String] = [defaultStudioVoice]
    private(set) var generating = false
    private(set) var studioError: String?
    private(set) var failures: [StudioFailure] = []
    private(set) var translation: String?
    private(set) var takeAudio: [String: Data] = [:]
    private(set) var takeErrors: [String: String] = [:]

    let player = ClipPlayer()
    let recorder = ClipRecorder()
    private var stopped = false

    init(app: AppModel, client: YarvisClient) {
        self.app = app
        self.client = client
    }

    var error: String? {
        saveError ?? ["config", "voices", "providers", "chatProviders", "takes"].lazy.compactMap { self.loadErrors[$0] }.first
    }

    /// The config read's failure, which keeps the voices and studio off the page.
    var configError: String? { loadErrors["config"] }

    // MARK: Loading

    func load() async {
        loading = true
        defer { loading = false }
        let client = client
        async let config = attempt { try await client.voiceConfig() }
        async let voices = attempt { try await client.voiceProfiles() }
        async let providers = attempt { try await client.voiceProviders() }
        async let chat = attempt { try await client.chatProviders() }
        async let takes = attempt { try await client.studioTakes() }
        async let server: Void = refreshServer()
        if let value = keep("config", await config) { self.config = value }
        if let value = keep("voices", await voices) { self.voices = value }
        if let value = keep("providers", await providers) { self.providers = value }
        if let value = keep("chatProviders", await chat) { chatProviders = value }
        if let value = keep("takes", await takes) { self.takes = value }
        await server
    }

    private nonisolated func attempt<T: Sendable>(_ read: @Sendable () async throws -> T) async -> Result<T, Error> {
        do {
            return .success(try await read())
        } catch {
            return .failure(error)
        }
    }

    /// Records a read's failure under `key`, or clears it and answers the value.
    private func keep<T>(_ key: String, _ result: Result<T, Error>) -> T? {
        switch result {
        case .success(let value):
            loadErrors[key] = nil
            return value
        case .failure(let error):
            loadErrors[key] = error.localizedDescription
            return nil
        }
    }

    /// A failed status read is kept as unknown (`SpeechServerCheck`); a
    /// failed models read keeps the last list.
    func refreshServer() async {
        let client = client
        async let statusRead = attempt { try await client.speechServer() }
        async let modelsRead = try? client.localSpeechModels()
        let (statusResult, models) = await (statusRead, modelsRead)
        guard !stopped else { return }
        if case .success(let status) = statusResult, status.port != server?.port { portText = String(status.port) }
        serverCheck.apply(statusResult)
        if let models { localModels = models }
    }

    /// Polls while the server starts or a model downloads, for as long as the
    /// page is on screen.
    func followServer() async {
        while !Task.isCancelled && !stopped {
            try? await Task.sleep(for: speechServerPollInterval)
            if speechServerIsChanging(server, localModels) { await refreshServer() }
        }
    }

    /// Sign-out: the page is gone for good, so polling ends too.
    func stop() {
        stopped = true
        leave()
    }

    /// The page went off screen: close the microphone without keeping the
    /// clip, and stop playback. Polling ends with the view's task.
    func leave() {
        recorder.stop(.discard)
        player.stop()
    }

    func changeConfig(_ patch: [String: JSONValue]) async {
        saveError = nil
        do {
            config = try await client.saveVoiceConfig(patch)
        } catch {
            saveError = error.localizedDescription
        }
    }

    // MARK: Local speech server

    private func runServer(_ done: String? = nil, _ action: () async throws -> Void) async {
        serverBusy = true
        serverNotice = nil
        do {
            try await action()
            if let done { serverNotice = VoiceNotice(ok: true, text: done) }
        } catch {
            serverNotice = VoiceNotice(ok: false, text: error.localizedDescription)
        }
        serverBusy = false
        await refreshServer()
    }

    func startServer() async { await runServer { _ = try await self.client.startSpeechServer() } }
    func stopServer() async { await runServer { _ = try await self.client.stopSpeechServer() } }

    func setAutoStart(_ on: Bool) async {
        await runServer { _ = try await self.client.setSpeechServerAutoStart(on) }
    }

    func download(_ model: LocalModelStatus) async {
        await runServer { try await self.client.downloadLocalSpeechModel(model.id) }
    }

    /// The port field lost focus: a blank field goes back to the saved port,
    /// a changed one is saved.
    func commitPort() async {
        guard let server else { return }
        guard let port = Int(portText) else {
            portText = String(server.port)
            return
        }
        if port != server.port { await runServer { _ = try await self.client.setSpeechServerPort(port) } }
    }

    /// Registers the server as a provider and, where nothing is chosen yet,
    /// points both halves of the voice loop at it with the starter models.
    func useForVoice() async {
        await runServer("Added the server as a speech provider.") {
            let providerId = try await self.client.registerSpeechServerProvider()
            let current = try await self.client.voiceConfig()
            self.config = try await self.client.saveVoiceConfig(useForVoicePatch(current: current, providerId: providerId))
            // The registration already worked, so a failed refresh isn't reported as its failure.
            if let providers = try? await self.client.voiceProviders() { self.providers = providers }
        }
    }

    // MARK: Voices

    private func withVoiceStatus(_ id: String?, _ action: () async throws -> Void) async {
        busyVoice = id
        voicesNotice = nil
        do {
            try await action()
        } catch {
            voicesNotice = VoiceNotice(ok: false, text: error.localizedDescription)
        }
        busyVoice = nil
    }

    private func replace(_ row: VoiceProfile) {
        voices = voices.map { $0.id == row.id ? row : $0 }
    }

    private func storeClip(_ id: String, _ wav: @escaping @Sendable () async throws -> Data) async {
        await withVoiceStatus(id) {
            self.replace(try await self.client.uploadVoiceClip(id: id, wav: try await wav()))
            self.voicesNotice = VoiceNotice(ok: true, text: "Saved the clip.")
        }
    }

    func toggleRecording(_ id: String) async {
        if recordingFor == id {
            recorder.stop(.user)
            return
        }
        recorderError = nil
        // A clip still playing would be recorded too.
        player.stop()
        recordingFor = id
        let refusal = await recorder.start { [weak self] outcome in
            guard let self, self.recordingFor == id else { return }
            self.recordingFor = nil
            switch outcome {
            case .clip(let wav): Task { await self.storeClip(id) { wav } }
            case .silent: self.recorderError = noSpeechMessage
            case .discarded: break
            }
        }
        if let refusal {
            recorderError = refusal
            recordingFor = nil
        }
    }

    func upload(_ file: URL, for id: String) async {
        let size = try? file.resourceValues(forKeys: [.fileSizeKey]).fileSize
        if let refusal = clipUploadRefusal(bytes: size, seconds: nil) {
            voicesNotice = VoiceNotice(ok: false, text: refusal)
            return
        }
        // Decoding a long file takes a while, so it stays off the main actor.
        await storeClip(id) { try await Task.detached { try speechWav(fromFile: file) }.value }
    }

    func clipKey(_ voice: VoiceProfile) -> String { "clip:\(voice.id)" }
    func testKey(_ voice: VoiceProfile) -> String { "test:\(voice.id)" }

    /// Plays what `load` answers, or stops it when it is already playing. The
    /// row is busy only while loading, so its Stop button works.
    private func togglePlayback(_ voice: VoiceProfile, key: String, _ load: () async throws -> Data) async {
        if player.playing == key {
            player.stop()
            return
        }
        var audio: Data?
        await withVoiceStatus(voice.id) { audio = try await load() }
        guard let audio, recordingFor == nil, !stopped else { return }
        do {
            try await player.play(audio, key: key)
        } catch {
            voicesNotice = VoiceNotice(ok: false, text: error.localizedDescription)
        }
    }

    func toggleClip(_ voice: VoiceProfile) async {
        await togglePlayback(voice, key: clipKey(voice)) { try await self.client.voiceClip(id: voice.id) }
    }

    /// For a clip about to lose the button that stops it.
    private func stopIfPlaying(_ keys: String...) {
        if let playing = player.playing, keys.contains(playing) { player.stop() }
    }

    func removeClip(_ voice: VoiceProfile) async {
        stopIfPlaying(clipKey(voice))
        await withVoiceStatus(voice.id) { self.replace(try await self.client.deleteVoiceClip(id: voice.id)) }
    }

    func toggleTest(_ voice: VoiceProfile) async {
        await togglePlayback(voice, key: testKey(voice)) {
            try await self.client.speak(voiceId: voice.id, text: voiceTestPhrase)
        }
    }

    func toggleActive(_ voice: VoiceProfile) async {
        await changeConfig(["activeVoiceId": .string(config?.activeVoiceId == voice.id ? "" : voice.id)])
    }

    func delete(_ voice: VoiceProfile) async {
        stopIfPlaying(clipKey(voice), testKey(voice))
        await withVoiceStatus(voice.id) {
            try await self.client.deleteVoiceProfile(id: voice.id)
            self.voices.removeAll { $0.id == voice.id }
            if self.config?.activeVoiceId == voice.id { await self.changeConfig(["activeVoiceId": .string("")]) }
        }
    }

    func addVoice() async {
        await withVoiceStatus(nil) {
            self.voices.append(try await self.client.createVoiceProfile(self.form))
            self.form = VoiceProfileInput()
        }
    }

    // MARK: Studio

    var studioOptions: [StudioVoiceOption] { studioVoiceOptions(voices) }

    var translationModels: [ModelInfo] {
        chatProviders.first { $0.id == config?.translationProvider }?.models ?? []
    }

    func toggleStudioVoice(_ id: String) {
        if selectedVoices.contains(id) {
            selectedVoices.removeAll { $0 == id }
        } else {
            selectedVoices.append(id)
        }
    }

    func generate() async {
        generating = true
        studioError = nil
        failures = []
        translation = nil
        do {
            let out = try await client.generateTakes(text: studioText,
                                                     voiceIds: studioVoiceIds(selected: selectedVoices, options: studioOptions),
                                                     language: studioLanguage(studioLanguageText))
            player.stop()
            takes = out.takes
            takeAudio = [:]
            takeErrors = [:]
            failures = out.failures
            translation = out.translation
        } catch {
            studioError = error.localizedDescription
        }
        generating = false
    }

    /// The audio route needs the bearer token, so each take is fetched once
    /// and played from memory.
    func loadTake(_ take: StudioTake) async {
        guard takeAudio[take.file] == nil else { return }
        do {
            takeAudio[take.file] = try await client.takeAudio(file: take.file)
        } catch {
            takeErrors[take.file] = error.localizedDescription
        }
    }

    func togglePlay(_ take: StudioTake) async {
        let key = "take:\(take.file)"
        if player.playing == key {
            player.stop()
            return
        }
        guard let audio = takeAudio[take.file] else { return }
        do {
            try await player.play(audio, key: key)
        } catch {
            takeErrors[take.file] = error.localizedDescription
        }
    }

    /// Answers the save's error, if any.
    func save(_ take: StudioTake) async -> String? {
        do {
            let saved = try await client.saveTake(file: take.file)
            takes = takes.map { $0.file == saved.file ? saved : $0 }
            return nil
        } catch {
            return error.localizedDescription
        }
    }

    var canRevealTakes: Bool { app.server.map(canRevealSavedTakes) ?? false }

    /// Answers why it couldn't, if it couldn't.
    func reveal(_ path: String) -> String? {
        let url = URL(fileURLWithPath: path)
        guard FileManager.default.fileExists(atPath: url.path) else {
            return "Couldn't show it in Finder: \(path) isn't on this Mac"
        }
        NSWorkspace.shared.activateFileViewerSelecting([url])
        return nil
    }
}
