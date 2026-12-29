import Foundation
import Testing
@testable import YarvisClient

private let narratorJSON = """
{"id":"v/1","name":"Narrator","provider":"gemini","model":"tts-model","voice":"","hasClip":true,
 "refAudioMode":"inline","extras":{"speed":1.2},"createdAt":"2026-11-01T09:00:00.000Z","updatedAt":"2026-11-01T09:00:00.000Z"}
"""

private let configJSON = """
{"sttProvider":"","sttModel":"","sttLanguage":"","ttsProvider":"gemini","ttsModel":"m","ttsVoice":"",
 "ttsRefAudio":"","ttsExtras":{},"speakReplies":true,"continuous":false,"activeVoiceId":"",
 "translationProvider":"","translationModel":""}
"""

private func serverJSON(_ state: String, owner: String? = nil) -> String {
    let owner = owner.map { "\"\($0)\"" } ?? "null"
    return #"{"state":"\#(state)","owner":\#(owner),"port":8000,"baseUrl":"http://127.0.0.1:8000","log":["up"],"error":null}"#
}

private func status(_ state: String, owner: String? = nil) throws -> SpeechServerStatus {
    try JSONDecoder().decode(SpeechServerStatus.self, from: json(serverJSON(state, owner: owner)))
}

/// A client whose stub answers each path from `routes`, recording every request.
private func client(_ routes: [String: (Int, String)]) -> (YarvisClient, String) {
    let (session, id) = StubProtocol.session { req, _ in
        let path = req.url.flatMap { URLComponents(url: $0, resolvingAgainstBaseURL: false)?.percentEncodedPath } ?? ""
        let key = "\(req.httpMethod ?? "GET") \(path)"
        return routes[key].map { ($0.0, json($0.1)) } ?? (404, json(#"{"error":"not stubbed"}"#))
    }
    return (YarvisClient(baseURL: base, token: "tok", session: session), id)
}

@Suite struct VoiceAPITests {
    @Test func readsAndPatchesTheVoiceConfigThroughTheServer() async throws {
        let (c, id) = client([
            "GET /api/sidecar/api/voice/config": (200, configJSON),
            "PATCH /api/sidecar/api/voice/config": (200, configJSON.replacingOccurrences(of: #""activeVoiceId":"""#,
                                                                                        with: #""activeVoiceId":"v/1""#)),
        ])
        let config = try await c.voiceConfig()
        #expect(config.ttsProvider == "gemini")
        // A server without the setting still loads.
        #expect(config.autoStop == nil)
        let saved = try await c.saveVoiceConfig(["activeVoiceId": .string("v/1")])
        #expect(saved.activeVoiceId == "v/1")
        let (req, body) = try #require(StubProtocol.recorded(id).last)
        #expect(req.httpMethod == "PATCH")
        #expect(bodyJSON(body) == .object(["activeVoiceId": .string("v/1")]))
    }

    @Test func createsAVoiceWithEmptyExtras() async throws {
        let (c, id) = client(["POST /api/sidecar/api/voice/voices": (201, narratorJSON)])
        var input = VoiceProfileInput()
        input.name = "Narrator"
        input.provider = "gemini"
        input.model = "tts-model"
        input.refAudioMode = .inline
        let voice = try await c.createVoiceProfile(input)
        #expect(voice.id == "v/1" && voice.hasClip && voice.refAudioMode == .inline)
        #expect(voice.extras["speed"] == .number(1.2))
        let body = bodyJSON(StubProtocol.recorded(id).first?.1)
        #expect(body == .object([
            "name": .string("Narrator"), "provider": .string("gemini"), "model": .string("tts-model"),
            "voice": .string(""), "refAudioMode": .string("inline"), "extras": .object([:]),
        ]))
    }

    @Test func uploadsAClipAsRawWavToTheEncodedVoiceId() async throws {
        let (c, id) = client(["PUT /api/sidecar/api/voice/voices/v%2F1/clip": (200, narratorJSON)])
        let wav = wavFromSamples([0, 0.5, -0.5], sampleRate: 16_000)
        _ = try await c.uploadVoiceClip(id: "v/1", wav: wav)
        let (req, body) = try #require(StubProtocol.recorded(id).first)
        #expect(req.url?.absoluteString == "https://yarvis.example.ts.net/api/sidecar/api/voice/voices/v%2F1/clip")
        #expect(req.value(forHTTPHeaderField: "Content-Type") == "audio/wav")
        #expect(req.value(forHTTPHeaderField: "Authorization") == "Bearer tok")
        #expect(body == wav)
    }

    @Test func speaksInASavedVoiceAndReturnsTheAudioBytes() async throws {
        let (c, id) = client(["POST /api/sidecar/api/voice/voices/v%2F1/speak": (200, "RIFF")])
        let audio = try await c.speak(voiceId: "v/1", text: voiceTestPhrase)
        #expect(audio == Data("RIFF".utf8))
        #expect(bodyJSON(StubProtocol.recorded(id).first?.1) == .object(["text": .string(voiceTestPhrase)]))
    }

    @Test func surfacesTheServersReasonWhenSpeakingFails() async throws {
        let (c, _) = client(["POST /api/sidecar/api/voice/voices/v/speak": (502, #"{"error":"provider down"}"#)])
        await #expect(throws: YarvisError.http(status: 502, error: "provider down", detail: nil)) {
            try await c.speak(voiceId: "v", text: "hi")
        }
    }

    @Test func generatesTakesWithALanguageOnlyWhenGiven() async throws {
        let result = """
        {"takes":[{"file":"a.wav","voiceId":"default","voiceName":"Default","text":"hi","contentType":"audio/wav",
          "savedPath":null,"createdAt":"2026-11-01T09:00:00.000Z"}],
         "failures":[{"voiceId":"v","voiceName":"Narrator","error":"no key"}],"translation":"salut"}
        """
        let (c, id) = client(["POST /api/sidecar/api/voice/studio/generate": (200, result)])
        let out = try await c.generateTakes(text: "hi", voiceIds: ["default", "v"], language: "French")
        #expect(out.takes.map(\.file) == ["a.wav"] && out.takes[0].savedPath == nil)
        #expect(out.failures.first?.error == "no key" && out.translation == "salut")
        _ = try await c.generateTakes(text: "hi", voiceIds: ["default"], language: nil)
        let bodies = StubProtocol.recorded(id).map { bodyJSON($0.1) }
        #expect(bodies[0]?["language"] == .string("French"))
        #expect(bodies[0]?["voiceIds"] == .array([.string("default"), .string("v")]))
        #expect(bodies[1]?["language"] == nil)
    }

    @Test func listsSavedVoicesProvidersAndTakes() async throws {
        let provider = #"[{"id":"gemini","label":"Gemini","available":true,"capabilities":["stt","tts"],"sttModels":[],"ttsModels":["g"]}]"#
        let take = #"[{"file":"a.wav","voiceId":"default","voiceName":"Default","text":"hi","contentType":"audio/wav","savedPath":"/x/a.wav","createdAt":"t"}]"#
        let (c, _) = client([
            "GET /api/sidecar/api/voice/voices": (200, "[\(narratorJSON)]"),
            "GET /api/sidecar/api/voice/providers": (200, provider),
            "GET /api/sidecar/api/voice/studio/takes": (200, take),
        ])
        #expect(try await c.voiceProfiles().map(\.id) == ["v/1"])
        let providers = try await c.voiceProviders()
        #expect(providers.first?.ttsModels == ["g"] && providers.first?.custom == nil)
        #expect(try await c.studioTakes().first?.savedPath == "/x/a.wav")
    }

    @Test func deletesAVoiceAtItsEncodedId() async throws {
        let (c, id) = client(["DELETE /api/sidecar/api/voice/voices/v%2F1": (200, #"{"ok":true}"#)])
        try await c.deleteVoiceProfile(id: "v/1")
        #expect(StubProtocol.recorded(id).first?.0.httpMethod == "DELETE")
    }

    @Test func readsAndRemovesAVoicesClip() async throws {
        let (c, id) = client([
            "GET /api/sidecar/api/voice/voices/v%2F1/clip": (200, "RIFF"),
            "DELETE /api/sidecar/api/voice/voices/v%2F1/clip": (200, narratorJSON.replacingOccurrences(of: #""hasClip":true"#,
                                                                                                         with: #""hasClip":false"#)),
        ])
        #expect(try await c.voiceClip(id: "v/1") == Data("RIFF".utf8))
        #expect(try await c.deleteVoiceClip(id: "v/1").hasClip == false)
        #expect(StubProtocol.recorded(id).map { $0.0.httpMethod } == ["GET", "DELETE"])
    }

    @Test func fetchesAndSavesATakeWhoseNameHasASpaceAndASlash() async throws {
        let saved = #"{"file":"a b/c.wav","voiceId":"default","voiceName":"Default","text":"hi","contentType":"audio/wav","savedPath":"/d/c.wav","createdAt":"t"}"#
        let (c, id) = client([
            "GET /api/sidecar/api/voice/studio/takes/a%20b%2Fc.wav": (200, "RIFF"),
            "POST /api/sidecar/api/voice/studio/takes/a%20b%2Fc.wav/save": (200, saved),
        ])
        #expect(try await c.takeAudio(file: "a b/c.wav") == Data("RIFF".utf8))
        #expect(try await c.saveTake(file: "a b/c.wav").savedPath == "/d/c.wav")
        #expect(StubProtocol.recorded(id).map { $0.0.httpMethod } == ["GET", "POST"])
    }

    @Test func readsTheSpeechServersStatus() async throws {
        let (c, _) = client(["GET /api/sidecar/api/voice/server": (200, serverJSON("stopped"))])
        #expect(try await c.speechServer().state == .stopped)
    }

    @Test func changesTheSpeechServersPort() async throws {
        let (c, id) = client(["PATCH /api/sidecar/api/voice/server": (200, serverJSON("stopped"))])
        _ = try await c.setSpeechServerPort(8001)
        let (req, body) = try #require(StubProtocol.recorded(id).first)
        #expect(req.httpMethod == "PATCH")
        #expect(bodyJSON(body) == .object(["port": .number(8001)]))
    }

    @Test func aPortChangeWhileTheServerRunsIsRefusedWith409() async throws {
        let (c, _) = client(["PATCH /api/sidecar/api/voice/server": (409, #"{"error":"stop the server first"}"#)])
        await #expect(throws: YarvisError.http(status: 409, error: "stop the server first", detail: nil)) {
            try await c.setSpeechServerPort(8001)
        }
    }

    @Test func turnsOnAutomaticStart() async throws {
        let held = #"{"state":"stopped","owner":null,"port":8000,"baseUrl":"http://127.0.0.1:8000/v1","log":[],"error":null,"autoStart":true,"notice":"Not started automatically"}"#
        let (c, id) = client(["PATCH /api/sidecar/api/voice/server": (200, held)])
        let saved = try await c.setSpeechServerAutoStart(true)
        #expect(saved.autoStart == true)
        #expect(saved.notice == "Not started automatically")
        let (req, body) = try #require(StubProtocol.recorded(id).first)
        #expect(req.httpMethod == "PATCH")
        #expect(bodyJSON(body) == .object(["autoStart": .bool(true)]))
    }

    /// A server without the setting sends neither field.
    @Test func readsAStatusWithoutTheAutomaticStartFields() throws {
        let old = try status("running")
        #expect(old.autoStart == nil && old.notice == nil)
    }

    @Test func startsAndStopsTheSpeechServer() async throws {
        let (c, id) = client([
            "POST /api/sidecar/api/voice/server/start": (200, serverJSON("starting")),
            "POST /api/sidecar/api/voice/server/stop": (200, serverJSON("stopped")),
        ])
        #expect(try await c.startSpeechServer().state == .starting)
        #expect(try await c.stopSpeechServer().state == .stopped)
        #expect(StubProtocol.recorded(id).map { $0.0.httpMethod } == ["POST", "POST"])
    }

    @Test func listsAndDownloadsLocalModels() async throws {
        let models = #"[{"id":"mlx/a","kind":"tts","cloning":true,"note":"n","state":"downloading","error":null}]"#
        let (c, id) = client([
            "GET /api/sidecar/api/voice/server/models": (200, models),
            "POST /api/sidecar/api/voice/server/models/download": (202, models),
        ])
        #expect(try await c.localSpeechModels().first?.state == .downloading)
        try await c.downloadLocalSpeechModel("mlx/a")
        let (req, body) = try #require(StubProtocol.recorded(id).last)
        #expect(req.httpMethod == "POST")
        #expect(bodyJSON(body) == .object(["model": .string("mlx/a")]))
    }

    @Test func registersTheSpeechServerAsAProvider() async throws {
        let (c, id) = client(["POST /api/sidecar/api/voice/server/provider": (200, #"{"providerId":"custom:local-speech"}"#)])
        #expect(try await c.registerSpeechServerProvider() == "custom:local-speech")
        #expect(StubProtocol.recorded(id).first?.0.httpMethod == "POST")
    }
}

@Suite struct SpeechServerRulesTests {
    @Test func labelsEachStateAsTheWebDoes() throws {
        #expect(try status("stopped").label.text == "Stopped")
        #expect(try status("starting").label.text == "Starting…")
        #expect(try status("external").label.text == "Running (started elsewhere)")
        #expect(try status("external", owner: "work").label.text == "Running (started by the work instance)")
        #expect(try status("occupied").label.text == "Port in use")
    }

    /// The card's check across reads: a failure keeps the last status (its
    /// port) but says Unknown and holds back Use for voice, until a read answers.
    @Test func aFailedReadMarksTheLastStatusUnknownUntilOneAnswers() throws {
        struct Down: LocalizedError { var errorDescription: String? { "connection refused" } }
        var check = SpeechServerCheck()
        #expect(check.pill == nil)
        check.apply(.success(try status("running")))
        #expect(check.pill?.text == "Running")
        #expect(check.offersUseForVoice)

        check.apply(.failure(Down()))
        #expect(check.pill?.text == "Unknown")
        #expect(check.error == "connection refused")
        #expect(check.status?.port == 8000)
        #expect(!check.offersUseForVoice)

        check.apply(.success(try status("stopped")))
        #expect(check.pill?.text == "Stopped")
        #expect(check.error == nil)
        #expect(!check.offersUseForVoice)
    }

    /// A failed check must not leave a server that has died showing Running.
    @Test func aFailedCheckShowsUnknownInsteadOfTheLastStatus() throws {
        let running = try status("running")
        #expect(speechServerPill(running, checkFailed: false)?.text == "Running")
        let failed = speechServerPill(running, checkFailed: true)
        #expect(failed?.text == "Unknown")
        #expect(failed?.tone == .bad)
        // Even before any status has been read.
        #expect(speechServerPill(nil, checkFailed: true)?.text == "Unknown")
        #expect(speechServerPill(nil, checkFailed: false) == nil)
        // The next check that answers shows its status again.
        #expect(speechServerPill(try status("stopped"), checkFailed: false)?.text == "Stopped")
    }

    @Test func offersStopOnlyForThisInstancesServerAndStartOnlyOnAFreePort() throws {
        let running = try status("running"), starting = try status("starting")
        let external = try status("external"), occupied = try status("occupied"), failed = try status("failed")
        #expect(running.isOwnedAndLive && starting.isOwnedAndLive && !external.isOwnedAndLive)
        #expect(!external.canStart && !occupied.canStart && failed.canStart)
        #expect(running.isUsable && external.isUsable && !starting.isUsable && !occupied.isUsable)
        #expect(occupied.startHint == "Another program answers on this port. Choose a different port.")
    }

    @Test func pollsOnlyWhileSomethingIsChanging() throws {
        let downloading = LocalModelStatus(id: "m", kind: "stt", cloning: false, note: "", state: .downloading, error: nil)
        var done = downloading
        done.state = .downloaded
        #expect(speechServerIsChanging(try status("starting"), []))
        #expect(speechServerIsChanging(try status("running"), [downloading]))
        #expect(!speechServerIsChanging(try status("running"), [done]))
        var kept = try status("running")
        kept.autoStart = true
        #expect(speechServerIsChanging(kept, []))
        #expect(!speechServerIsChanging(nil, []))
    }

    @Test func useForVoiceFillsOnlyTheHalvesNotYetSet() {
        let fresh = useForVoicePatch(current: VoiceConfig(), providerId: "p")
        #expect(fresh == [
            "sttProvider": .string("p"), "sttModel": .string(starterSTTModel),
            "ttsProvider": .string("p"), "ttsModel": .string(starterTTSModel),
        ])
        let partly = useForVoicePatch(current: VoiceConfig(ttsProvider: "gemini"), providerId: "p")
        #expect(partly.keys.sorted() == ["sttModel", "sttProvider"])
    }

    @Test func thePortFieldKeepsDigitsOnly() {
        #expect(portDigits("80a0 1٣") == "8001")
    }
}

@Suite struct VoicePageRulesTests {
    private func provider(_ id: String, _ caps: [String], tts: [String] = []) -> VoiceProviderInfo {
        VoiceProviderInfo(id: id, label: id, available: true, capabilities: caps, sttModels: [], ttsModels: tts)
    }

    @Test func savedVoicesUseOnlyProvidersThatSpeak() {
        let all = [provider("hf", ["stt"]), provider("gemini", ["stt", "tts"], tts: ["g-tts"])]
        #expect(ttsProviders(all).map(\.id) == ["gemini"])
        #expect(ttsModelSuggestions(all, provider: "gemini") == ["g-tts"])
        #expect(ttsModelSuggestions(all, provider: "") == [])
    }

    @Test func addVoiceNeedsANameProviderAndModel() {
        var input = VoiceProfileInput()
        input.name = "  "
        input.provider = "gemini"
        input.model = "m"
        #expect(!input.isComplete)
        input.name = "Narrator"
        #expect(input.isComplete)
        input.provider = ""
        #expect(!input.isComplete)
        input.provider = "gemini"
        input.model = "   "
        #expect(!input.isComplete)
    }

    @Test func aNewVoiceSendsTheClipAsAPathByDefault() {
        #expect(VoiceProfileInput().refAudioMode == .path)
    }

    @Test func studioCapsCountUTF16CodeUnitsWithoutSplittingACharacter() {
        #expect(clampUTF16("abc", to: 5) == "abc")
        #expect(clampUTF16("abcdef", to: 4) == "abcd")
        // 😀 is two UTF-16 units, so it doesn't fit in the last one.
        #expect(clampUTF16("ab😀", to: 3) == "ab")
        #expect(clampUTF16("ab😀", to: 4) == "ab😀")
        #expect(clampUTF16("e\u{301}x", to: 1) == "")
    }

    @Test func refusesAClipFileTooBigOrTooLongForTheServer() {
        #expect(clipUploadRefusal(bytes: maxClipUploadBytes, seconds: nil) == nil)
        #expect(clipUploadRefusal(bytes: maxClipUploadBytes + 1, seconds: nil) == "That file is too large for a short clip.")
        #expect(clipUploadRefusal(bytes: nil, seconds: 98) == nil)
        #expect(clipUploadRefusal(bytes: nil, seconds: 99) != nil)
        #expect(clipUploadRefusal(bytes: nil, seconds: nil) == nil)
        // The longest accepted clip, once converted, is still within the server's limit.
        let samples = Int(maxClipUploadSeconds * speechSampleRate)
        #expect(44 + samples * 2 <= maxStoredClipBytes)
    }

    @Test func theStudioOffersTheDefaultFirstAndDropsDeletedVoices() throws {
        let voice = try JSONDecoder().decode(VoiceProfile.self, from: json(narratorJSON))
        let options = studioVoiceOptions([voice])
        #expect(options.map(\.id) == [defaultStudioVoice, "v/1"])
        #expect(options[0].name == "Default (Settings → Voice)")
        #expect(studioVoiceIds(selected: ["gone", "v/1", "default"], options: options) == ["v/1", "default"])
    }

    @Test func generateNeedsTextAndATickedVoice() {
        #expect(canGenerateTakes(text: "hi", selected: ["default"], generating: false))
        #expect(!canGenerateTakes(text: " \n", selected: ["default"], generating: false))
        #expect(!canGenerateTakes(text: "hi", selected: [], generating: false))
        #expect(!canGenerateTakes(text: "hi", selected: ["default"], generating: true))
        #expect(studioLanguage("  French ") == "French" && studioLanguage(" ") == nil)
    }

    @Test func showInFinderOnlyForAServerOnThisMac() throws {
        #expect(canRevealSavedTakes(server: try #require(URL(string: "http://127.0.0.1:7878"))))
        #expect(!canRevealSavedTakes(server: base))
    }
}

@Suite struct ClipRecordingTests {
    @Test func aRecordingTheUserStopsIsKeptEvenIfQuiet() throws {
        var rec = ClipRecording(sampleRate: 16_000)
        rec.append([Float](repeating: 0.002, count: 1600))
        #expect(!rec.heardSpeech)
        #expect(rec.finish(.user) == .clip(wavFromSamples(rec.samples, sampleRate: 16_000)))
    }

    @Test func aRecordingWithNothingInItIsReportedAsSilent() {
        var rec = ClipRecording(sampleRate: 16_000)
        #expect(rec.finish(.user) == .silent)
        rec.append([Float](repeating: 0.0005, count: 1600))
        #expect(rec.finish(.user) == .silent)
        // One loud buffer is enough, however quiet the rest is.
        rec.append([Float](repeating: 0.1, count: 800))
        rec.append([Float](repeating: 0, count: 16_000))
        #expect(rec.finish(.user) != .silent)
    }

    @Test func theCapEndsARecordingAndDropsItWhenNobodySpoke() {
        var quiet = ClipRecording(sampleRate: 1000, maxSeconds: 1)
        quiet.append([Float](repeating: 0, count: 1500))
        #expect(quiet.reachedCap && quiet.samples.count == 1000)
        #expect(quiet.finish(.cap) == .silent)

        var spoken = ClipRecording(sampleRate: 1000, maxSeconds: 1)
        spoken.append([Float](repeating: 0.5, count: 1000))
        #expect(spoken.heardSpeech && spoken.finish(.cap) != .silent)
        #expect(spoken.finish(.discard) == .discarded)
    }
}

@Suite struct WavTests {
    private func u32(_ d: Data, _ at: Int) -> UInt32 {
        d.subdata(in: at..<at + 4).withUnsafeBytes { $0.loadUnaligned(as: UInt32.self) }.littleEndian
    }

    private func i16(_ d: Data, _ at: Int) -> Int16 {
        d.subdata(in: at..<at + 2).withUnsafeBytes { $0.loadUnaligned(as: Int16.self) }.littleEndian
    }

    @Test func writesA16kMonoPcmHeader() {
        let wav = encodeWav([0, 1, -1, 2], sampleRate: 16_000)
        #expect(String(decoding: wav.prefix(4), as: UTF8.self) == "RIFF")
        #expect(String(decoding: wav.subdata(in: 8..<16), as: UTF8.self) == "WAVEfmt ")
        #expect(u32(wav, 4) == 36 + 8)
        #expect(u32(wav, 24) == 16_000 && u32(wav, 28) == 32_000)
        #expect(u32(wav, 40) == 8)
        // Out-of-range samples clamp rather than wrap.
        #expect([i16(wav, 44), i16(wav, 46), i16(wav, 48), i16(wav, 50)] == [0, 32767, -32768, 32767])
    }

    @Test func resamplesAndMixesDown() {
        #expect(resample([0, 1, 2, 3, 4, 5], from: 48_000, to: 16_000) == [0, 3])
        #expect(resample([0, 1], from: 16_000, to: 32_000) == [0, 0.5, 1, 1])
        #expect(mixToMono([[1, 0], [0, 1]]) == [0.5, 0.5])
        #expect(wavFromSamples([Float](repeating: 0, count: 4800), sampleRate: 48_000).count == 44 + 1600 * 2)
    }
}
