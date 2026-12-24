import Foundation

/// The Voice page's routes, under the server's `/api/voice`.
extension YarvisClient {
    private static func voicePath(_ rest: String) -> String { sidecar("/api/voice\(rest)") }

    // MARK: Config and providers

    public func voiceConfig() async throws -> VoiceConfig {
        try await get(VoiceConfig.self, Self.voicePath("/config"))
    }

    /// Saves the given fields, leaving the rest as they are.
    public func saveVoiceConfig(_ patch: [String: JSONValue]) async throws -> VoiceConfig {
        try Self.decode(VoiceConfig.self, await send("PATCH", Self.voicePath("/config"), body: .object(patch)))
    }

    public func voiceProviders() async throws -> [VoiceProviderInfo] {
        try await get([VoiceProviderInfo].self, Self.voicePath("/providers"))
    }

    // MARK: Saved voices

    public func voiceProfiles() async throws -> [VoiceProfile] {
        try await get([VoiceProfile].self, Self.voicePath("/voices"))
    }

    public func createVoiceProfile(_ input: VoiceProfileInput) async throws -> VoiceProfile {
        try await post(VoiceProfile.self, Self.voicePath("/voices"), body: .object([
            "name": .string(input.name),
            "provider": .string(input.provider),
            "model": .string(input.model),
            "voice": .string(input.voice),
            "refAudioMode": .string(input.refAudioMode.rawValue),
            "extras": .object([:]),
        ]))
    }

    public func deleteVoiceProfile(id: String) async throws {
        try await send("DELETE", Self.voicePath("/voices/\(encodePathSegment(id))"))
    }

    /// Stores a cloning clip, already 16 kHz mono WAV (`wavFromSamples`).
    public func uploadVoiceClip(id: String, wav: Data) async throws -> VoiceProfile {
        try Self.decode(VoiceProfile.self, await sendAudio("PUT", Self.voicePath("/voices/\(encodePathSegment(id))/clip"),
                                                           wav, contentType: "audio/wav"))
    }

    /// The stored clip as WAV, for playback.
    public func voiceClip(id: String) async throws -> Data {
        try await send("GET", Self.voicePath("/voices/\(encodePathSegment(id))/clip"))
    }

    public func deleteVoiceClip(id: String) async throws -> VoiceProfile {
        try Self.decode(VoiceProfile.self, await send("DELETE", Self.voicePath("/voices/\(encodePathSegment(id))/clip")))
    }

    /// Speaks `text` in a saved voice. The audio is in whatever format the
    /// provider returned (mp3, wav, flac).
    public func speak(voiceId: String, text: String) async throws -> Data {
        try await send("POST", Self.voicePath("/voices/\(encodePathSegment(voiceId))/speak"),
                       body: .object(["text": .string(text)]))
    }

    // MARK: Studio

    public func studioTakes() async throws -> [StudioTake] {
        try await get([StudioTake].self, Self.voicePath("/studio/takes"))
    }

    /// One take per voice. Deletes the previous takes; saved copies stay.
    public func generateTakes(text: String, voiceIds: [String], language: String?) async throws -> StudioResult {
        var body: [String: JSONValue] = ["text": .string(text), "voiceIds": .array(voiceIds.map(JSONValue.string))]
        if let language { body["language"] = .string(language) }
        return try await post(StudioResult.self, Self.voicePath("/studio/generate"), body: .object(body))
    }

    public func takeAudio(file: String) async throws -> Data {
        try await send("GET", Self.voicePath("/studio/takes/\(encodePathSegment(file))"))
    }

    /// Copies a take to Downloads/Yarvis Voice on the server's machine.
    public func saveTake(file: String) async throws -> StudioTake {
        try await post(StudioTake.self, Self.voicePath("/studio/takes/\(encodePathSegment(file))/save"))
    }

    // MARK: Local speech server

    public func speechServer() async throws -> SpeechServerStatus {
        try await get(SpeechServerStatus.self, Self.voicePath("/server"))
    }

    /// A 409 while the server runs: it has to be stopped first.
    public func setSpeechServerPort(_ port: Int) async throws -> SpeechServerStatus {
        try Self.decode(SpeechServerStatus.self, await send("PATCH", Self.voicePath("/server"),
                                                            body: .object(["port": .number(Double(port))])))
    }

    public func setSpeechServerAutoStart(_ autoStart: Bool) async throws -> SpeechServerStatus {
        try Self.decode(SpeechServerStatus.self, await send("PATCH", Self.voicePath("/server"),
                                                            body: .object(["autoStart": .bool(autoStart)])))
    }

    public func startSpeechServer() async throws -> SpeechServerStatus {
        try await post(SpeechServerStatus.self, Self.voicePath("/server/start"))
    }

    public func stopSpeechServer() async throws -> SpeechServerStatus {
        try await post(SpeechServerStatus.self, Self.voicePath("/server/stop"))
    }

    public func localSpeechModels() async throws -> [LocalModelStatus] {
        try await get([LocalModelStatus].self, Self.voicePath("/server/models"))
    }

    public func downloadLocalSpeechModel(_ model: String) async throws {
        try await send("POST", Self.voicePath("/server/models/download"), body: .object(["model": .string(model)]))
    }

    /// Adds the server under LLM Providers and returns its provider id.
    public func registerSpeechServerProvider() async throws -> String {
        struct Registered: Decodable { var providerId: String }
        return try await post(Registered.self, Self.voicePath("/server/provider")).providerId
    }

    /// Sends a raw audio body rather than JSON.
    private func sendAudio(_ method: String, _ path: String, _ audio: Data, contentType: String) async throws -> Data {
        var req = try request(method, path)
        req.setValue(contentType, forHTTPHeaderField: "Content-Type")
        req.httpBody = audio
        let (data, res) = try await session.data(for: req, delegate: SameOriginRedirects(origin: baseURL))
        try checkAuthed(data, res)
        return data
    }
}
