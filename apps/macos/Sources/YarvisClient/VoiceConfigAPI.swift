import Foundation

/// The Voice settings' rules, matching the web's `VoiceSection`.
public enum VoiceSettingsRules {
    /// Long enough to judge the voice by.
    public static let testPhrase = "Voice output is working. This is how I will read replies back to you."

    /// Gemini has no default voice, so naming one is how the user picks other than Kore.
    public static let geminiVoices = ["Zephyr", "Puck", "Charon", "Kore", "Fenrir", "Leda", "Orus", "Aoede"]

    /// Largest reference clip accepted, before base64 inflates it by a third.
    public static let maxRefAudioBytes = 3 * 1024 * 1024

    /// The extras box's text as saved: indented JSON, or blank for none.
    public static func extrasText(_ extras: [String: JSONValue]) -> String {
        extras.isEmpty ? "" : JSONValue.object(extras).prettyPrinted
    }

    /// The extras a typed box saves, or the web's message for one that isn't a JSON object.
    public static func parseExtras(_ text: String) -> Result<[String: JSONValue], VoiceProblem> {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty { return .success([:]) }
        guard let value = try? JSONDecoder().decode(JSONValue.self, from: Data(trimmed.utf8)) else {
            return .failure(VoiceProblem(message: #"Extra fields must be valid JSON, e.g. {"speed": 1.1}"#))
        }
        guard case .object(let fields) = value else {
            return .failure(VoiceProblem(message: "Extra fields must be a JSON object"))
        }
        return .success(fields)
    }

    /// The reference clip as a data URI, or why it was refused.
    public static func referenceClip(_ data: Data, mimeType: String) -> Result<String, VoiceProblem> {
        if let problem = referenceClipSizeProblem(bytes: data.count) { return .failure(problem) }
        return .success("data:\(mimeType);base64,\(data.base64EncodedString())")
    }

    /// Why a clip of this size is refused, if it is. Checked against the file's
    /// size first, so an oversized file is never read into memory.
    public static func referenceClipSizeProblem(bytes: Int) -> VoiceProblem? {
        guard bytes > maxRefAudioBytes else { return nil }
        let kb = Int((Double(bytes) / 1024).rounded())
        return VoiceProblem(message: "Reference clip is too large (\(kb) KB). A few seconds of speech is enough.")
    }

    public static func referenceClipHint(_ refAudio: String) -> String {
        refAudio.isEmpty
            ? "Only for models that clone a voice, e.g. MOSS-TTS-Nano."
            : "Loaded (\(Int((Double(refAudio.count) / 1024).rounded())) KB), sent as ref_audio."
    }

    public static func providers(_ all: [VoiceProviderInfo], serving capability: String) -> [VoiceProviderInfo] {
        all.filter { $0.capabilities.contains(capability) }
    }

    public static func suggestions(_ all: [VoiceProviderInfo], provider: String, capability: String) -> [String] {
        guard let chosen = all.first(where: { $0.id == provider }) else { return [] }
        return capability == "stt" ? chosen.sttModels : chosen.ttsModels
    }

    public struct VoiceProblem: Error, Equatable {
        public var message: String
    }
}

extension YarvisClient {
    /// Synthesizes `text` with the given fields and returns the audio.
    public func speak(provider: String, model: String, text: String, voice: String? = nil,
                      refAudio: String? = nil, extras: [String: JSONValue]? = nil) async throws -> Data {
        var body: [String: JSONValue] = [
            "provider": .string(provider), "model": .string(model), "text": .string(text),
        ]
        if let voice, !voice.isEmpty { body["voice"] = .string(voice) }
        if let refAudio, !refAudio.isEmpty { body["refAudio"] = .string(refAudio) }
        if let extras, !extras.isEmpty { body["extras"] = .object(extras) }
        return try await send("POST", Self.sidecar("/api/voice/speak"), body: .object(body))
    }
}
