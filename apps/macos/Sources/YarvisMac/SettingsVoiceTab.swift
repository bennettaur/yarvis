import AppKit
import SwiftUI
import UniformTypeIdentifiers
import YarvisClient

/// Settings → Voice: which backends carry speech in and out, for every surface.
struct SettingsVoiceTab: View {
    let client: YarvisClient
    @State private var config = VoiceConfig()
    @State private var providers: [VoiceProviderInfo] = []
    @State private var extrasText = ""
    @State private var status: (ok: Bool, message: String)?
    @State private var testing = false
    @State private var player = ClipPlayer()
    @State private var showAdvanced = false

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            VStack(alignment: .leading, spacing: 4) {
                Text("Voice").font(.title2.bold())
                SettingsHint("Speech in and out, shared by every surface that uses it. The model that answers is whichever one the chat you spoke into is set to. Which models each backend offers here is set under LLM Providers — only models tagged for speech appear.")
                if !config.activeVoiceId.isEmpty {
                    Text("A saved voice is active on the Voice page, so replies are spoken in it rather than with the text-to-speech fields below.")
                        .font(.caption).foregroundStyle(.orange)
                }
            }
            MicrophoneSettings()
            SettingsCard {
                Grid(alignment: .leading, horizontalSpacing: 12, verticalSpacing: 10) {
                    GridRow {
                        field("Speech to text") { providerPicker("stt", \.sttProvider, model: "sttModel") }
                        field("STT model", hint: "Whatever the backend calls it.") {
                            textField(\.sttModel, key: "sttModel", prompt: "openai/whisper-large-v3-turbo",
                                      suggestions: VoiceSettingsRules.suggestions(providers, provider: config.sttProvider, capability: "stt"))
                        }
                        field("Spoken language", hint: "ISO-639-1, or blank to auto-detect.") {
                            textField(\.sttLanguage, key: "sttLanguage", prompt: "auto-detect", trim: true, maxLength: 5)
                        }
                    }
                    GridRow {
                        field("Text to speech") { providerPicker("tts", \.ttsProvider, model: "ttsModel") }
                        field("TTS model") {
                            textField(\.ttsModel, key: "ttsModel", prompt: "mlx-community/Soprano-1.1-80M-bf16",
                                      suggestions: VoiceSettingsRules.suggestions(providers, provider: config.ttsProvider, capability: "tts"))
                        }
                        field("Voice", hint: "Ignored by voice-cloning models.") {
                            textField(\.ttsVoice, key: "ttsVoice",
                                      prompt: config.ttsProvider == "gemini" ? "Kore" : "provider default",
                                      suggestions: config.ttsProvider == "gemini" ? VoiceSettingsRules.geminiVoices : [])
                        }
                    }
                }
            }
            DisclosureGroup("Voice cloning & server-specific fields", isExpanded: $showAdvanced) {
                HStack(alignment: .top, spacing: 16) {
                    field("Reference clip", hint: VoiceSettingsRules.referenceClipHint(config.ttsRefAudio)) {
                        HStack {
                            Button("Choose…", action: pickReferenceClip)
                            if !config.ttsRefAudio.isEmpty {
                                Button("Clear") { Task { await save(["ttsRefAudio": .string("")]) } }
                            }
                        }
                    }
                    field("Extra request fields (JSON)", hint: "Saved when you click away.") {
                        TextEditor(text: $extrasText)
                            .font(.system(.body, design: .monospaced))
                            .frame(height: 60)
                            .overlay(RoundedRectangle(cornerRadius: 5).strokeBorder(.quaternary))
                            .overlay(alignment: .topLeading) {
                                if extrasText.isEmpty {
                                    Text(#"{"speed": 1.1}"#).foregroundStyle(.tertiary).padding(.leading, 5)
                                        .allowsHitTesting(false)
                                }
                            }
                            .onSubmitOrBlur(extrasText) { Task { await saveExtras() } }
                    }
                }
                .padding(.top, 8)
            }
            HStack(spacing: 16) {
                Toggle("Speak replies by default", isOn: Binding(
                    get: { config.speakReplies }, set: { on in Task { await save(["speakReplies": .bool(on)]) } }))
                Toggle("Auto-stop by default", isOn: Binding(
                    get: { config.autoStop ?? false }, set: { on in Task { await save(["autoStop": .bool(on)]) } }))
                    .help("Click the mic once: your message is sent when you finish talking, and the mic closes. Continuous takes precedence.")
                Toggle("Continuous by default", isOn: Binding(
                    get: { config.continuous }, set: { on in Task { await save(["continuous": .bool(on)]) } }))
                    .help("Keeps the mic open and sends each turn when you finish talking. Anything audible in the room can become a turn you never addressed to the assistant.")
                Spacer()
                let ready = !config.ttsProvider.isEmpty && !config.ttsModel.isEmpty
                Button(testing ? "Testing…" : "Test voice") { Task { await testVoice() } }
                    .disabled(testing || !ready)
                    .help(ready ? "Play a sample phrase with the current text-to-speech settings."
                                : "Choose a text-to-speech provider and model first.")
            }
            if let status {
                Text(status.message).font(.callout).foregroundStyle(status.ok ? .green : .red).textSelection(.enabled)
            }
        }
        .task { await load() }
        .onDisappear { player.stop() }
    }

    private func field<Content: View>(_ label: String, hint: String? = nil,
                                      @ViewBuilder _ content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(label.uppercased()).font(.caption).foregroundStyle(.secondary)
            content()
            if let hint { SettingsHint(hint) }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    /// Only providers that serve this half; Hugging Face cannot speak.
    private func providerPicker(_ capability: String, _ key: WritableKeyPath<VoiceConfig, String>,
                                model: String) -> some View {
        Picker(capability, selection: Binding(
            get: { config[keyPath: key] },
            set: { picked in
                Task { await save([capability == "stt" ? "sttProvider" : "ttsProvider": .string(picked), model: .string("")]) }
            })) {
            Text("— provider —").tag("")
            ForEach(VoiceSettingsRules.providers(providers, serving: capability)) { p in
                Text(p.label + (p.available ? "" : " (no key)")).tag(p.id).selectionDisabled(!p.available)
            }
        }
        .labelsHidden()
    }

    /// A text field saved on Return or leaving it, with the backend's model names offered in a menu.
    private func textField(_ key: WritableKeyPath<VoiceConfig, String>, key name: String, prompt: String,
                           trim: Bool = false, maxLength: Int? = nil, suggestions: [String] = []) -> some View {
        HStack(spacing: 2) {
            TextField(name, text: Binding(
                get: { config[keyPath: key] },
                set: { v in
                    var value = trim ? v.trimmingCharacters(in: .whitespaces) : v
                    if let maxLength { value = String(value.prefix(maxLength)) }
                    config[keyPath: key] = value
                }), prompt: Text(prompt))
                .labelsHidden().textFieldStyle(.roundedBorder)
                .onSubmitOrBlur(config[keyPath: key]) { Task { await save([name: .string(config[keyPath: key])]) } }
            if !suggestions.isEmpty {
                Menu {
                    ForEach(suggestions, id: \.self) { s in
                        Button(s) {
                            config[keyPath: key] = s
                            Task { await save([name: .string(s)]) }
                        }
                    }
                } label: { Image(systemName: "chevron.down") }
                    .menuStyle(.borderlessButton).fixedSize()
            }
        }
    }

    private func load() async {
        do {
            async let saved = client.voiceConfig()
            async let catalog = client.voiceProviders()
            (config, providers) = try await (saved, catalog)
            extrasText = VoiceSettingsRules.extrasText(config.ttsExtras)
        } catch {
            status = (false, error.localizedDescription)
        }
    }

    private func save(_ patch: [String: JSONValue]) async {
        do {
            config = try await client.saveVoiceConfig(patch)
            status = nil
        } catch {
            status = (false, error.localizedDescription)
        }
    }

    private func saveExtras() async {
        switch VoiceSettingsRules.parseExtras(extrasText) {
        case .success(let extras): await save(["ttsExtras": .object(extras)])
        case .failure(let problem): status = (false, problem.message)
        }
    }

    private func pickReferenceClip() {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [.audio]
        panel.allowsMultipleSelection = false
        guard panel.runModal() == .OK, let url = panel.url else { return }
        guard let size = try? url.resourceValues(forKeys: [.fileSizeKey]).fileSize else {
            status = (false, "could not read that file")
            return
        }
        if let problem = VoiceSettingsRules.referenceClipSizeProblem(bytes: size) {
            status = (false, problem.message)
            return
        }
        guard let data = try? Data(contentsOf: url) else {
            status = (false, "could not read that file")
            return
        }
        let mime = UTType(filenameExtension: url.pathExtension)?.preferredMIMEType ?? "audio/wav"
        switch VoiceSettingsRules.referenceClip(data, mimeType: mime) {
        case .success(let uri): Task { await save(["ttsRefAudio": .string(uri)]) }
        case .failure(let problem): status = (false, problem.message)
        }
    }

    /// Speaks a fixed phrase with the fields on this screen, even while a
    /// saved voice is active: otherwise a wrong setting only shows as a reply
    /// that never gets read out.
    private func testVoice() async {
        testing = true
        status = nil
        defer { testing = false }
        do {
            let audio = try await client.speak(
                provider: config.ttsProvider, model: config.ttsModel, text: VoiceSettingsRules.testPhrase,
                voice: config.ttsVoice, refAudio: config.ttsRefAudio, extras: config.ttsExtras)
            try await player.play(audio, key: "test")
            status = (true, "Played the test phrase.")
        } catch {
            status = (false, error.localizedDescription)
        }
    }
}
