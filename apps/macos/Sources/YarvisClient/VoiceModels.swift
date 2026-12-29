import Foundation

/// The speech settings the server keeps (`GET /api/voice/config`), as the
/// web's `VoiceConfig`. The Voice page only reads and patches a few of them.
public struct VoiceConfig: Codable, Sendable, Equatable {
    public var sttProvider: String
    public var sttModel: String
    public var sttLanguage: String
    public var ttsProvider: String
    public var ttsModel: String
    public var ttsVoice: String
    public var ttsRefAudio: String
    public var ttsExtras: [String: JSONValue]
    public var speakReplies: Bool
    public var continuous: Bool
    /// The turn detector ends a push-to-talk recording. Nil from a server without the setting.
    public var autoStop: Bool?
    /// The saved voice replies are spoken in; blank uses the `tts*` fields.
    public var activeVoiceId: String
    /// The chat model the studio translates with.
    public var translationProvider: String
    public var translationModel: String

    public init(sttProvider: String = "", sttModel: String = "", sttLanguage: String = "",
                ttsProvider: String = "", ttsModel: String = "", ttsVoice: String = "",
                ttsRefAudio: String = "", ttsExtras: [String: JSONValue] = [:], speakReplies: Bool = true,
                continuous: Bool = false, autoStop: Bool? = nil, activeVoiceId: String = "",
                translationProvider: String = "", translationModel: String = "") {
        self.sttProvider = sttProvider
        self.sttModel = sttModel
        self.sttLanguage = sttLanguage
        self.ttsProvider = ttsProvider
        self.ttsModel = ttsModel
        self.ttsVoice = ttsVoice
        self.ttsRefAudio = ttsRefAudio
        self.ttsExtras = ttsExtras
        self.speakReplies = speakReplies
        self.continuous = continuous
        self.autoStop = autoStop
        self.activeVoiceId = activeVoiceId
        self.translationProvider = translationProvider
        self.translationModel = translationModel
    }
}

/// A speech backend (`GET /api/voice/providers`).
public struct VoiceProviderInfo: Codable, Sendable, Identifiable, Equatable {
    public var id: String
    public var label: String
    public var available: Bool
    /// `stt`, `tts` or both; Hugging Face transcribes but can't speak.
    public var capabilities: [String]
    public var sttModels: [String]
    public var ttsModels: [String]
    public var custom: Bool?
}

/// How a saved voice's clip reaches the speech server.
public enum RefAudioMode: String, Codable, Sendable, CaseIterable {
    /// mlx-audio reads the clip from disk.
    case path
    /// vLLM-Omni wants the audio in the request.
    case inline
}

/// A saved voice (`/api/voice/voices`).
public struct VoiceProfile: Codable, Sendable, Identifiable, Equatable {
    public var id: String
    public var name: String
    public var provider: String
    public var model: String
    public var voice: String
    public var hasClip: Bool
    public var refAudioMode: RefAudioMode
    public var extras: [String: JSONValue]
    public var createdAt: String
    public var updatedAt: String
}

/// What the Add voice form sends.
public struct VoiceProfileInput: Sendable, Equatable {
    public var name = ""
    public var provider = ""
    public var model = ""
    public var voice = ""
    public var refAudioMode = RefAudioMode.path

    public init() {}

    /// Add voice needs a name, a provider and a model.
    public var isComplete: Bool {
        !name.trimmingCharacters(in: .whitespaces).isEmpty && !provider.isEmpty
            && !model.trimmingCharacters(in: .whitespaces).isEmpty
    }
}

public enum SpeechServerState: String, Codable, Sendable {
    case stopped, starting, running, external, occupied, failed
}

/// The local mlx-audio server that Yarvis runs (`GET /api/voice/server`).
public struct SpeechServerStatus: Codable, Sendable, Equatable {
    public var state: SpeechServerState
    /// The Yarvis instance that started an `external` server, or nil when Yarvis didn't.
    public var owner: String?
    public var port: Int
    public var baseUrl: String
    public var log: [String]
    public var error: String?
    /// Start with Yarvis and restart after a crash. Nil from a server too old to have the setting.
    public var autoStart: Bool?
    /// Why a server set to start automatically isn't running.
    public var notice: String?
}

/// One verified local model (`GET /api/voice/server/models`).
public struct LocalModelStatus: Codable, Sendable, Identifiable, Equatable {
    public enum State: String, Codable, Sendable {
        case absent, downloading, downloaded, failed
    }

    public var id: String
    /// `stt` or `tts`.
    public var kind: String
    public var cloning: Bool
    public var note: String
    public var state: State
    public var error: String?
}

/// One studio take (`/api/voice/studio/takes`).
public struct StudioTake: Codable, Sendable, Identifiable, Equatable {
    public var file: String
    public var voiceId: String
    public var voiceName: String
    public var text: String
    public var contentType: String
    /// Where Save copied it, on the server's machine.
    public var savedPath: String?
    public var createdAt: String

    public var id: String { file }
}

public struct StudioFailure: Codable, Sendable, Equatable, Identifiable {
    public var voiceId: String
    public var voiceName: String
    public var error: String

    public var id: String { voiceId }
}

/// What `POST /api/voice/studio/generate` answers.
public struct StudioResult: Codable, Sendable, Equatable {
    public var takes: [StudioTake]
    public var failures: [StudioFailure]
    public var translation: String?
}
