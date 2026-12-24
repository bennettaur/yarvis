import AppKit
import SwiftUI
import UniformTypeIdentifiers
import YarvisClient

/// The Voice page: run the local speech server, save voices, and hear text in
/// several voices at once.
struct VoiceView: View {
    @Bindable var model: VoiceModel

    var body: some View {
        Form {
            SwiftUI.Section {
                Text("Run the local speech server, save voices to speak in, and try text in several voices at once.")
                    .foregroundStyle(.secondary)
                // Without a config the failure shows below, beside Retry.
                if model.config != nil, let error = model.error {
                    Text(error).foregroundStyle(.red)
                }
            }
            SpeechServerSection(model: model)
            if model.config != nil {
                VoicesSection(model: model)
                StudioSection(model: model)
            } else if !model.loading, let error = model.configError {
                SwiftUI.Section {
                    HStack {
                        Text(error).foregroundStyle(.red).textSelection(.enabled)
                        Spacer()
                        Button("Retry") { Task { await model.load() } }
                    }
                }
            } else {
                SwiftUI.Section {
                    HStack(spacing: 6) {
                        ProgressView().controlSize(.small)
                        Text("Loading…").foregroundStyle(.secondary)
                    }
                }
            }
        }
        .formStyle(.grouped)
        .task { await model.load() }
        .task { await model.followServer() }
        .onDisappear { model.leave() }
    }
}

private func noticeText(_ notice: VoiceNotice) -> some View {
    Text(notice.text).foregroundStyle(notice.ok ? .green : .red)
}

/// A labelled field with an optional hint under it, as the web's `Field`.
private struct VoiceField<Content: View>: View {
    let label: String
    var hint: String?
    @ViewBuilder let content: Content

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(label.uppercased()).font(.caption).foregroundStyle(.secondary)
            content
            if let hint {
                Text(hint).font(.caption).foregroundStyle(.tertiary)
            }
        }
    }
}

// MARK: Local speech server

private struct SpeechServerSection: View {
    @Bindable var model: VoiceModel
    @FocusState private var portFocused: Bool

    var body: some View {
        let status = model.server
        SwiftUI.Section {
            HStack(alignment: .bottom, spacing: 12) {
                VoiceField(label: "Port") {
                    TextField("Port", text: $model.portText)
                        .labelsHidden()
                        .frame(width: 80)
                        .focused($portFocused)
                        .disabled(status?.isOwnedAndLive ?? false)
                        .onChange(of: model.portText) { _, text in
                            let digits = portDigits(text)
                            if digits != text { model.portText = digits }
                        }
                        .onSubmit { Task { await model.commitPort() } }
                        .onChange(of: portFocused) { _, focused in
                            if !focused { Task { await model.commitPort() } }
                        }
                }
                if status?.isOwnedAndLive == true {
                    Button("Stop") { Task { await model.stopServer() } }
                        .disabled(model.serverBusy)
                } else {
                    Button("Start") { Task { await model.startServer() } }
                        .buttonStyle(.borderedProminent)
                        .disabled(model.serverBusy || status?.canStart == false)
                        .help(status?.startHint ?? "Start the server. The first start downloads its Python packages.")
                }
                Button("Use for voice") { Task { await model.useForVoice() } }
                    .disabled(model.serverBusy || !model.serverCheck.offersUseForVoice)
                    .help("Add the server under LLM Providers and tag its models for speech.")
                Spacer()
            }
            Toggle("Start automatically with Yarvis, and restart after a crash", isOn: Binding(
                get: { status?.autoStart ?? false },
                set: { on in Task { await model.setAutoStart(on) } }
            ))
            .toggleStyle(.checkbox)
            .disabled(model.serverBusy || status?.autoStart == nil)
            if model.serverCheck.error == nil, let notice = status?.notice {
                Text(notice).foregroundStyle(.orange)
            }
            if let error = model.serverCheck.error {
                Text("Couldn't check the speech server: \(error)").foregroundStyle(.red)
            } else if let error = status?.error {
                Text(error).foregroundStyle(.red)
            }
            if let notice = model.serverNotice {
                noticeText(notice)
            }
            VStack(alignment: .leading, spacing: 6) {
                Text("MODELS").font(.caption).foregroundStyle(.secondary)
                ForEach(model.localModels) { local in
                    LocalModelRow(model: local) { Task { await model.download(local) } }
                    if local.id != model.localModels.last?.id { Divider() }
                }
                Text("Models download into the Hugging Face cache. A model you don't download here downloads on its first use instead.")
                    .font(.caption).foregroundStyle(.tertiary)
            }
            if let log = status?.log, !log.isEmpty {
                DisclosureGroup("Server output") {
                    ScrollView {
                        Text(log.joined(separator: "\n"))
                            .font(.system(.caption, design: .monospaced))
                            .foregroundStyle(.secondary)
                            .textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .frame(maxHeight: 192)
                }
            }
        } header: {
            HStack(spacing: 10) {
                Text("Local speech server")
                if let pill = model.serverCheck.pill {
                    StatePill(label: pill)
                }
                Text("mlx-audio on Apple Silicon. Needs `uv` (`brew install uv`).")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
    }
}

private struct StatePill: View {
    let label: (text: String, tone: SpeechServerTone)

    var body: some View {
        let color: Color = switch label.tone {
        case .neutral: .gray
        case .pending: .orange
        case .good: .green
        case .bad: .red
        }
        Text(label.text)
            .font(.caption)
            .padding(.horizontal, 8)
            .padding(.vertical, 2)
            .background(color.opacity(0.25), in: Capsule())
    }
}

private struct LocalModelRow: View {
    let model: LocalModelStatus
    let download: () -> Void

    var body: some View {
        HStack(spacing: 10) {
            Text(model.kind.uppercased())
                .font(.caption2)
                .padding(.horizontal, 5)
                .padding(.vertical, 1)
                .background(.quaternary, in: RoundedRectangle(cornerRadius: 3))
            Text(model.id).font(.system(.caption, design: .monospaced))
            if model.cloning {
                Text("clones voices").font(.caption).foregroundStyle(.cyan)
            }
            Text(model.note).font(.caption).foregroundStyle(.secondary)
            Spacer()
            switch model.state {
            case .downloaded: Text("Downloaded").font(.caption).foregroundStyle(.green)
            case .downloading: Text("Downloading…").font(.caption).foregroundStyle(.orange)
            case .absent, .failed:
                Button(model.state == .failed ? "Retry download" : "Download", action: download)
                    .controlSize(.small)
                    .help(model.error ?? "")
            }
        }
    }
}

// MARK: Voices

private struct VoicesSection: View {
    @Bindable var model: VoiceModel

    var body: some View {
        SwiftUI.Section {
            if model.voices.isEmpty {
                Text("No saved voices yet.").foregroundStyle(.secondary)
            }
            ForEach(model.voices) { voice in
                VoiceRow(model: model, voice: voice)
            }
            if let error = model.recorderError {
                Text(error).foregroundStyle(.red)
            }
            NewVoiceForm(model: model)
        } header: {
            VStack(alignment: .leading, spacing: 2) {
                Text("Voices")
                Text("A saved voice is a text-to-speech setup with an optional clip to clone. Activate one to speak replies in it; with none active, replies use Settings → Voice.")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
    }
}

private struct VoiceRow: View {
    let model: VoiceModel
    let voice: VoiceProfile

    var body: some View {
        let active = model.config?.activeVoiceId == voice.id
        let busy = model.busyVoice == voice.id
        let recording = model.recordingFor == voice.id
        HStack(spacing: 8) {
            Text(voice.name)
            if active {
                Text("Active")
                    .font(.caption)
                    .padding(.horizontal, 8)
                    .padding(.vertical, 2)
                    .background(Color.green.opacity(0.25), in: Capsule())
            }
            Text(voice.model).font(.system(.caption, design: .monospaced)).foregroundStyle(.secondary)
            Text(voice.hasClip ? "Clip saved" : "No clip").font(.caption).foregroundStyle(.secondary)
            Spacer()
            if recording { LevelBar(recorder: model.recorder) }
            Group {
                Button(recording ? "Stop recording" : "Record clip") { Task { await model.toggleRecording(voice.id) } }
                    .disabled(busy || (model.recordingFor != nil && !recording))
                Button("Upload clip") { pickClip() }
                if voice.hasClip {
                    Button(model.player.playing == model.clipKey(voice) ? "Stop clip" : "Play clip") {
                        Task { await model.toggleClip(voice) }
                    }
                    .disabled(busy || model.recordingFor != nil)
                    Button("Remove clip") { Task { await model.removeClip(voice) } }
                        .disabled(busy)
                }
                Button(model.player.playing == model.testKey(voice) ? "Stop test" : "Test") {
                    Task { await model.toggleTest(voice) }
                }
                .disabled(busy || model.recordingFor != nil)
                Button(active ? "Deactivate" : "Activate") { Task { await model.toggleActive(voice) } }
                Button("Delete", role: .destructive) { Task { await model.delete(voice) } }
                    .disabled(busy)
            }
            .controlSize(.small)
        }
    }

    private func pickClip() {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [.audio]
        panel.allowsMultipleSelection = false
        guard panel.runModal() == .OK, let url = panel.url else { return }
        Task { await model.upload(url, for: voice.id) }
    }
}

private struct NewVoiceForm: View {
    @Bindable var model: VoiceModel

    var body: some View {
        let suggestions = ttsModelSuggestions(model.providers, provider: model.form.provider)
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .top, spacing: 12) {
                VoiceField(label: "Name") {
                    TextField("Name", text: $model.form.name, prompt: Text("My voice")).labelsHidden()
                }
                VoiceField(label: "Provider") {
                    Picker("Provider", selection: $model.form.provider) {
                        Text("— provider —").tag("")
                        ForEach(ttsProviders(model.providers)) { p in
                            Text(p.label).tag(p.id).selectionDisabled(!p.available)
                        }
                    }
                    .labelsHidden()
                    .onChange(of: model.form.provider) { model.form.model = "" }
                }
                VoiceField(label: "Model") {
                    HStack(spacing: 4) {
                        TextField("Model", text: $model.form.model, prompt: Text("mlx-community/MOSS-TTS-Nano-100M"))
                            .labelsHidden()
                        if !suggestions.isEmpty {
                            Menu {
                                ForEach(suggestions, id: \.self) { m in
                                    Button(m) { model.form.model = m }
                                }
                            } label: {
                                Image(systemName: "chevron.down")
                            }
                            .menuStyle(.borderlessButton)
                            .fixedSize()
                        }
                    }
                }
                VoiceField(label: "Voice", hint: "Ignored by cloning models.") {
                    TextField("Voice", text: $model.form.voice, prompt: Text("provider default")).labelsHidden()
                }
                VoiceField(label: "Clip sent as",
                           hint: "Path for a local mlx-audio, inline for vLLM. A remote server always gets the audio.") {
                    Picker("Clip sent as", selection: $model.form.refAudioMode) {
                        Text("File path").tag(RefAudioMode.path)
                        Text("Inline audio").tag(RefAudioMode.inline)
                    }
                    .labelsHidden()
                }
            }
            HStack(spacing: 12) {
                Button("Add voice") { Task { await model.addVoice() } }
                    .buttonStyle(.borderedProminent)
                    .disabled(!model.form.isComplete || model.busyVoice != nil)
                if let notice = model.voicesNotice {
                    noticeText(notice)
                }
            }
        }
        .padding(.top, 6)
    }
}

// MARK: Studio

private struct StudioSection: View {
    @Bindable var model: VoiceModel

    var body: some View {
        let config = model.config ?? VoiceConfig()
        SwiftUI.Section {
            ZStack(alignment: .topLeading) {
                TextEditor(text: $model.studioText)
                    .font(.body)
                    .frame(minHeight: 80)
                if model.studioText.isEmpty {
                    Text("Type what the voices should say.")
                        .foregroundStyle(.tertiary)
                        .padding(.leading, 5)
                        .allowsHitTesting(false)
                }
            }
            HStack(spacing: 14) {
                ForEach(model.studioOptions) { option in
                    Toggle(option.name, isOn: Binding(get: { model.selectedVoices.contains(option.id) },
                                                      set: { _ in model.toggleStudioVoice(option.id) }))
                        .toggleStyle(.checkbox)
                }
                Spacer()
            }
            HStack(alignment: .top, spacing: 12) {
                VoiceField(label: "Translate to", hint: "Blank speaks the text as typed.") {
                    TextField("Translate to", text: $model.studioLanguageText, prompt: Text("e.g. French")).labelsHidden()
                }
                VoiceField(label: "Translation provider") {
                    Picker("Translation provider", selection: Binding(
                        get: { config.translationProvider },
                        set: { value in
                            Task {
                                await model.changeConfig(["translationProvider": .string(value),
                                                          "translationModel": .string("")])
                            }
                        })) {
                        Text("— provider —").tag("")
                        ForEach(model.chatProviders) { p in
                            Text(p.label).tag(p.id).selectionDisabled(!p.available)
                        }
                    }
                    .labelsHidden()
                }
                VoiceField(label: "Translation model") {
                    Picker("Translation model", selection: Binding(
                        get: { config.translationModel },
                        set: { value in Task { await model.changeConfig(["translationModel": .string(value)]) } })) {
                        Text("— model —").tag("")
                        ForEach(model.translationModels, id: \.id) { m in
                            Text(m.id).tag(m.id)
                        }
                    }
                    .labelsHidden()
                }
            }
            HStack {
                Button(model.generating ? "Generating…" : "Generate") { Task { await model.generate() } }
                    .buttonStyle(.borderedProminent)
                    .disabled(!canGenerateTakes(text: model.studioText, selected: model.selectedVoices,
                                                generating: model.generating))
                Spacer()
            }
            if let error = model.studioError {
                Text(error).foregroundStyle(.red)
            }
            if let translation = model.translation {
                Text(translation).textSelection(.enabled)
            }
            ForEach(model.failures) { failure in
                Text("\(failure.voiceName): \(failure.error)").foregroundStyle(.red)
            }
            ForEach(model.takes) { take in
                TakeRow(model: model, take: take)
            }
        } header: {
            VStack(alignment: .leading, spacing: 2) {
                Text("Studio")
                Text("Generating clears the previous takes. Save a take to keep it: it is copied to Downloads/Yarvis Voice.")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
    }
}

private struct TakeRow: View {
    let model: VoiceModel
    let take: StudioTake
    @State private var saveError: String?
    @State private var revealError: String?

    var body: some View {
        let playing = model.player.playing == "take:\(take.file)"
        HStack(spacing: 10) {
            Text(take.voiceName).lineLimit(1).truncationMode(.tail).frame(width: 160, alignment: .leading)
            if model.takeAudio[take.file] != nil {
                Button { Task { await model.togglePlay(take) } } label: {
                    Label(playing ? "Stop" : "Play", systemImage: playing ? "stop.fill" : "play.fill")
                }
                .controlSize(.small)
            }
            if let error = model.takeErrors[take.file] {
                Text(error).font(.caption).foregroundStyle(.red)
            } else if model.takeAudio[take.file] == nil {
                Text("Loading…").font(.caption).foregroundStyle(.secondary)
            }
            if let saveError { Text(saveError).font(.caption).foregroundStyle(.red) }
            if let revealError { Text(revealError).font(.caption).foregroundStyle(.red) }
            Spacer()
            if let path = take.savedPath {
                // The file is on the server's machine, which only a server on this Mac shares.
                if model.canRevealTakes {
                    Button("Show in Finder") {
                        revealError = model.reveal(path)
                    }
                    .controlSize(.small)
                    .help(path)
                } else {
                    Text("Saved").font(.caption).foregroundStyle(.secondary).help(path)
                }
            } else {
                Button("Save") {
                    Task {
                        saveError = nil
                        saveError = await model.save(take)
                    }
                }
                .controlSize(.small)
            }
        }
        .task(id: take.file) { await model.loadTake(take) }
    }
}
