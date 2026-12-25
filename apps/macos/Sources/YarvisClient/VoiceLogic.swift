import Foundation

// The Voice page's rules, as `src/components/voice/` has them.

// MARK: Local speech server

public enum SpeechServerTone: Sendable {
    case neutral, pending, good, bad
}

/// The starter models Use for voice picks when nothing is chosen yet.
public let starterSTTModel = "mlx-community/whisper-large-v3-turbo-asr-fp16"
public let starterTTSModel = "mlx-community/Soprano-1.1-80M-bf16"

/// How often the status is read again while something is changing.
public let speechServerPollInterval: Duration = .seconds(2)

extension SpeechServerStatus {
    public var label: (text: String, tone: SpeechServerTone) {
        switch state {
        case .stopped: return ("Stopped", .neutral)
        case .starting: return ("Starting…", .pending)
        case .running: return ("Running", .good)
        case .external:
            if let owner { return ("Running (started by the \(owner) instance)", .good) }
            return ("Running (started elsewhere)", .good)
        case .occupied: return ("Port in use", .bad)
        case .failed: return ("Failed", .bad)
        }
    }

    /// Something answers on the port that Yarvis can use.
    public var isUsable: Bool { state == .running || state == .external }

    /// This instance's server is up or coming up, so Stop is offered and the
    /// port can't change.
    public var isOwnedAndLive: Bool { state == .running || state == .starting }

    /// Only the instance that started a server may stop it, and a port some
    /// other program answers on is no use.
    public var canStart: Bool { state != .external && state != .occupied }

    public var startHint: String {
        switch state {
        case .external:
            return "A speech server already answers on this port. Yarvis uses it, but only whoever started it can stop it."
        case .occupied: return "Another program answers on this port. Choose a different port."
        default: return "Start the server. The first start downloads its Python packages."
        }
    }
}

/// The server card's pill. A status check that failed says so rather than
/// keeping the last answer, since a server last seen running may have died.
public func speechServerPill(_ status: SpeechServerStatus?, checkFailed: Bool) -> (text: String, tone: SpeechServerTone)? {
    if checkFailed { return ("Unknown", .bad) }
    return status?.label
}

/// The speech server card's last status check. A failure keeps the last
/// status, whose port the field still shows, but marks it unknown until a
/// check answers again.
public struct SpeechServerCheck: Sendable {
    public private(set) var status: SpeechServerStatus?
    /// Why the last check failed; nil once one answers.
    public private(set) var error: String?

    public init() {}

    public mutating func apply(_ result: Result<SpeechServerStatus, Error>) {
        switch result {
        case .success(let status):
            self.status = status
            error = nil
        case .failure(let failure):
            error = failure.localizedDescription
        }
    }

    public var failed: Bool { error != nil }
    public var pill: (text: String, tone: SpeechServerTone)? { speechServerPill(status, checkFailed: failed) }
    /// Use for voice registers the server, so it waits for a check that says it answers.
    public var offersUseForVoice: Bool { !failed && status?.isUsable == true }
}

/// True while the server starts or a model downloads, so the page polls. A
/// running server that starts automatically counts too, since it can crash and
/// restart while the page is open.
public func speechServerIsChanging(_ status: SpeechServerStatus?, _ models: [LocalModelStatus]) -> Bool {
    status?.state == .starting || (status?.state == .running && status?.autoStart == true)
        || models.contains { $0.state == .downloading }
}

/// The port field keeps digits only.
public func portDigits(_ text: String) -> String { text.filter(\.isASCIIDigit) }

private extension Character {
    var isASCIIDigit: Bool { isASCII && isNumber }
}

/// The voice config fields Use for voice sets: each half of the loop that has
/// no provider yet points at the server with its starter model.
public func useForVoicePatch(current: VoiceConfig, providerId: String) -> [String: JSONValue] {
    var patch: [String: JSONValue] = [:]
    if current.sttProvider.isEmpty {
        patch["sttProvider"] = .string(providerId)
        patch["sttModel"] = .string(starterSTTModel)
    }
    if current.ttsProvider.isEmpty {
        patch["ttsProvider"] = .string(providerId)
        patch["ttsModel"] = .string(starterTTSModel)
    }
    return patch
}

// MARK: Saved voices

/// A cloning clip only needs five to ten seconds; this leaves room for a slow start.
public let maxClipSeconds: Double = 15

/// Largest file accepted for upload, before it is converted to 16 kHz WAV.
public let maxClipUploadBytes = 20 * 1024 * 1024

/// The server's `MAX_CLIP_BYTES`: it refuses a bigger stored clip.
public let maxStoredClipBytes = 3 * 1024 * 1024

/// The longest file that still fits under `maxStoredClipBytes` once it is
/// 16 kHz 16-bit mono WAV (about 98 seconds).
public let maxClipUploadSeconds = Double(maxStoredClipBytes - 44) / (2 * speechSampleRate)

/// Why a chosen file can't become a clip, in the web's wording, or nil when
/// it can. A size the system couldn't read is left to the length check,
/// which runs before the file is decoded.
public func clipUploadRefusal(bytes: Int?, seconds: Double?) -> String? {
    let tooBig = (bytes ?? 0) > maxClipUploadBytes || (seconds ?? 0) > maxClipUploadSeconds
    return tooBig ? "That file is too large for a short clip." : nil
}

public let voiceTestPhrase = "Hello. This is how this voice sounds."

/// The providers a saved voice can use: those that speak.
public func ttsProviders(_ providers: [VoiceProviderInfo]) -> [VoiceProviderInfo] {
    providers.filter { $0.capabilities.contains("tts") }
}

public func ttsModelSuggestions(_ providers: [VoiceProviderInfo], provider: String) -> [String] {
    providers.first { $0.id == provider }?.ttsModels ?? []
}

// MARK: Studio

/// Studio id for the text-to-speech setup in Settings → Voice.
public let defaultStudioVoice = "default"

/// Matches the server's cap on one synthesis call. Both caps count UTF-16
/// code units, as the server's limit and the web's `maxLength` do.
public let maxStudioTextChars = 2000
public let maxStudioLanguageChars = 40

/// `text` cut to at most `limit` UTF-16 code units, never splitting a
/// character.
public func clampUTF16(_ text: String, to limit: Int) -> String {
    guard text.utf16.count > limit else { return text }
    var used = 0
    var end = text.startIndex
    for index in text.indices {
        let width = text[index].utf16.count
        if used + width > limit { break }
        used += width
        end = text.index(after: index)
    }
    return String(text[..<end])
}

public struct StudioVoiceOption: Sendable, Identifiable, Equatable {
    public var id: String
    public var name: String
}

/// The Settings → Voice default, then each saved voice.
public func studioVoiceOptions(_ voices: [VoiceProfile]) -> [StudioVoiceOption] {
    [StudioVoiceOption(id: defaultStudioVoice, name: "Default (Settings → Voice)")]
        + voices.map { StudioVoiceOption(id: $0.id, name: $0.name) }
}

/// The ticked voices that still exist: a voice deleted since it was ticked
/// would only come back as a failure.
public func studioVoiceIds(selected: [String], options: [StudioVoiceOption]) -> [String] {
    selected.filter { id in options.contains { $0.id == id } }
}

public func canGenerateTakes(text: String, selected: [String], generating: Bool) -> Bool {
    !generating && !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty && !selected.isEmpty
}

/// The language to translate to, or nil to speak the text as typed.
public func studioLanguage(_ text: String) -> String? {
    let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
    return trimmed.isEmpty ? nil : trimmed
}

/// A saved take's path is on the server's machine, so Show in Finder is
/// offered only for a server on this Mac.
public func canRevealSavedTakes(server: URL) -> Bool {
    server.host.map(isLoopback) ?? false
}

// MARK: Recording a clip

public let noSpeechMessage =
    "Didn't hear anything, so the recording was dropped. Check your microphone in Settings → Voice."

/// One clip recording: mono samples at the input's rate, how loud it was, and
/// when it hits the length cap. The app feeds it microphone buffers.
public struct ClipRecording: Sendable {
    public enum EndReason: Sendable {
        /// The user pressed Stop recording.
        case user
        /// The length cap ended it.
        case cap
        case discard
    }

    public enum Outcome: Sendable, Equatable {
        /// The clip as 16 kHz mono WAV.
        case clip(Data)
        /// The microphone picked up nothing worth keeping, so the user should be told.
        case silent
        case discarded
    }

    /// RMS some buffer has to reach for the recording to have sound in it. Far
    /// below quiet speech, so it only catches a muted, unrouted or wrong mic.
    static let silenceLevel: Float = 0.001

    /// RMS above which the user counts as speaking (0..1).
    static let speechLevel: Float = 0.04

    public let sampleRate: Double
    public let maxSeconds: Double
    public private(set) var samples: [Float] = []
    public private(set) var heardSpeech = false
    /// The last buffer's RMS, for a level meter.
    public private(set) var level: Float = 0
    private var loudest: Float = 0

    public init(sampleRate: Double, maxSeconds: Double = maxClipSeconds) {
        self.sampleRate = sampleRate
        self.maxSeconds = maxSeconds
    }

    public var seconds: Double { Double(samples.count) / sampleRate }
    public var reachedCap: Bool { seconds >= maxSeconds }

    public mutating func append(_ buffer: [Float]) {
        guard !reachedCap, !buffer.isEmpty else { return }
        let room = Int(maxSeconds * sampleRate) - samples.count
        let kept = buffer.prefix(room)
        samples.append(contentsOf: kept)
        level = rms(kept)
        loudest = max(loudest, level)
        if level >= Self.speechLevel { heardSpeech = true }
    }

    /// A recording the cap ended with no speech heard is dropped, since nobody
    /// was talking. One the user stopped is kept unless it is silent.
    public func finish(_ reason: EndReason) -> Outcome {
        if reason == .discard { return .discarded }
        if reason == .cap && !heardSpeech { return .silent }
        if loudest < Self.silenceLevel { return .silent }
        return .clip(wavFromSamples(samples, sampleRate: sampleRate))
    }
}

private func rms<C: Collection>(_ samples: C) -> Float where C.Element == Float {
    guard !samples.isEmpty else { return 0 }
    let sum = samples.reduce(Float(0)) { $0 + $1 * $1 }
    return (sum / Float(samples.count)).squareRoot()
}

// MARK: WAV

/// Sample rate every speech model here works in. Whisper resamples to it
/// anyway, and higher rates only make the upload bigger.
public let speechSampleRate: Double = 16_000

/// Resamples mono samples to 16 kHz and wraps them as 16-bit PCM WAV, which
/// every speech backend here accepts.
public func wavFromSamples(_ samples: [Float], sampleRate: Double) -> Data {
    encodeWav(resample(samples, from: sampleRate, to: speechSampleRate), sampleRate: Int(speechSampleRate))
}

/// Averages one array per channel down to a single channel.
public func mixToMono(_ channels: [[Float]]) -> [Float] {
    guard let first = channels.first else { return [] }
    if channels.count == 1 { return first }
    var mono = [Float](repeating: 0, count: first.count)
    let scale = 1 / Float(channels.count)
    for channel in channels {
        for i in 0..<min(channel.count, mono.count) { mono[i] += channel[i] * scale }
    }
    return mono
}

/// Linear interpolation, as the web's `audioEncoding.ts` does: speech
/// recognition is unbothered by the artifacts a low-pass would remove.
func resample(_ samples: [Float], from: Double, to: Double) -> [Float] {
    if from == to || samples.isEmpty { return samples }
    let ratio = from / to
    let count = Int((Double(samples.count) / ratio).rounded(.down))
    var out = [Float](repeating: 0, count: count)
    for i in 0..<count {
        let position = Double(i) * ratio
        let index = Int(position)
        let next = min(index + 1, samples.count - 1)
        let weight = Float(position - Double(index))
        out[i] = samples[index] * (1 - weight) + samples[next] * weight
    }
    return out
}

/// Mono float samples as a RIFF/WAVE file of signed 16-bit PCM.
func encodeWav(_ samples: [Float], sampleRate: Int) -> Data {
    let bytesPerSample = 2
    let dataBytes = samples.count * bytesPerSample
    var data = Data(capacity: 44 + dataBytes)
    func u32(_ v: Int) { withUnsafeBytes(of: UInt32(v).littleEndian) { data.append(contentsOf: $0) } }
    func u16(_ v: Int) { withUnsafeBytes(of: UInt16(v).littleEndian) { data.append(contentsOf: $0) } }
    data.append(contentsOf: Array("RIFF".utf8))
    u32(36 + dataBytes)
    data.append(contentsOf: Array("WAVEfmt ".utf8))
    u32(16)
    u16(1) // PCM
    u16(1) // mono
    u32(sampleRate)
    u32(sampleRate * bytesPerSample)
    u16(bytesPerSample)
    u16(8 * bytesPerSample)
    data.append(contentsOf: Array("data".utf8))
    u32(dataBytes)
    for sample in samples {
        // Clamped first: a sample past ±1 would wrap and come back as a click.
        let clamped = max(-1, min(1, sample))
        let value = Int16(clamped < 0 ? clamped * 0x8000 : clamped * 0x7fff)
        withUnsafeBytes(of: value.littleEndian) { data.append(contentsOf: $0) }
    }
    return data
}
