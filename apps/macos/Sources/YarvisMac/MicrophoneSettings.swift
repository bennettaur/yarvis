import AVFoundation
import SwiftUI
import YarvisClient

/// Picks the microphone this Mac records from, and tests it by playing a
/// recording back, as the web's `MicrophoneSettings`.
struct MicrophoneSettings: View {
    @State private var microphones: [Microphones.Microphone] = []
    @State private var picked = Microphones.picked
    @State private var recorder = ClipRecorder()
    @State private var player = ClipPlayer()
    @State private var recording = false
    @State private var error: String?

    var body: some View {
        SettingsCard {
            VStack(alignment: .leading, spacing: 8) {
                HStack {
                    Picker("Microphone", selection: $picked) {
                        Text("System default").tag("")
                        if !picked.isEmpty, !microphones.contains(where: { $0.id == picked }) {
                            Text("Saved microphone (not found)").tag(picked)
                        }
                        ForEach(microphones) { Text($0.name).tag($0.id) }
                    }
                    .disabled(recording)
                    .onChange(of: picked) { Microphones.picked = picked }
                    Button(label) { Task { await toggleTest() } }
                }
                if recording {
                    HStack {
                        LevelBar(recorder: recorder)
                        SettingsHint("Listening. Say something: the bar should move.")
                    }
                } else {
                    SettingsHint("Saved on this Mac only. The test records up to 15 seconds and plays it back; nothing is sent anywhere.")
                }
                if let error { Text(error).font(.callout).foregroundStyle(.red) }
            }
        }
        .onAppear { microphones = Microphones.all() }
        .onReceive(NotificationCenter.default.publisher(for: AVCaptureDevice.wasConnectedNotification)) { _ in
            microphones = Microphones.all()
        }
        .onReceive(NotificationCenter.default.publisher(for: AVCaptureDevice.wasDisconnectedNotification)) { _ in
            microphones = Microphones.all()
        }
        .onDisappear {
            recorder.stop(.discard)
            player.stop()
        }
    }

    private var label: String {
        if recording { return "Stop and play back" }
        return player.playing == nil ? "Test microphone" : "Stop playback"
    }

    private func toggleTest() async {
        if recording {
            recorder.stop(.user)
        } else if player.playing != nil {
            player.stop()
        } else {
            error = nil
            recording = true
            if let refusal = await recorder.start(onFinish: finished) {
                recording = false
                error = refusal
            }
        }
    }

    private func finished(_ outcome: ClipRecording.Outcome) {
        recording = false
        switch outcome {
        case .clip(let wav):
            Task {
                do {
                    try await player.play(wav, key: "test")
                } catch {
                    self.error = error.localizedDescription
                }
            }
        case .silent: error = noSpeechMessage
        case .discarded: break
        }
    }
}
