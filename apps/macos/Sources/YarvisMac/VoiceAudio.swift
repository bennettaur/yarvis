import AVFoundation
import Foundation
import Observation
import YarvisClient

/// Records one cloning clip from the default microphone. `ClipRecording`
/// keeps the samples and decides whether the clip is worth keeping; this only
/// feeds it buffers and stops at the cap.
@MainActor
final class ClipRecorder {
    private let engine = AVAudioEngine()
    private var recording: ClipRecording?
    private var onFinish: ((Data?) -> Void)?
    /// Bumped by every start and stop. A start still waiting on the
    /// permission prompt, or a buffer from an earlier tap, carries an older
    /// value and is dropped.
    private var generation = 0

    var isRecording: Bool { recording != nil }

    /// Starts recording. Answers the web's wording for why it couldn't, or
    /// nil once the microphone is open. `onFinish` gets the clip as 16 kHz
    /// mono WAV, or nil when there was nothing to keep. A `stop` while the
    /// permission prompt is up cancels the start and calls `onFinish(nil)`.
    func start(onFinish: @escaping (Data?) -> Void) async -> String? {
        guard recording == nil else { return nil }
        generation += 1
        let mine = generation
        let allowed = await Self.microphoneAllowed()
        guard mine == generation else {
            onFinish(nil)
            return nil
        }
        guard allowed else { return "microphone unavailable: Permission denied" }
        let input = engine.inputNode
        let format = input.outputFormat(forBus: 0)
        guard format.sampleRate > 0, format.channelCount > 0 else { return "microphone unavailable" }
        recording = ClipRecording(sampleRate: format.sampleRate)
        self.onFinish = onFinish
        input.installTap(onBus: 0, bufferSize: 4096, format: format, block: Self.tap { [weak self] samples in
            Task { @MainActor in self?.append(samples, generation: mine) }
        })
        do {
            try engine.start()
        } catch {
            input.removeTap(onBus: 0)
            recording = nil
            self.onFinish = nil
            return "microphone unavailable: \(error.localizedDescription)"
        }
        return nil
    }

    func stop(_ reason: ClipRecording.EndReason = .user) {
        generation += 1
        guard let recording else { return }
        engine.inputNode.removeTap(onBus: 0)
        engine.stop()
        self.recording = nil
        let finish = onFinish
        onFinish = nil
        finish?(recording.finish(reason))
    }

    private func append(_ samples: [Float], generation: Int) {
        guard recording != nil, generation == self.generation else { return }
        recording?.append(samples)
        if recording?.reachedCap == true { stop(.cap) }
    }

    /// Built outside the main actor: the engine calls it on its audio thread.
    private nonisolated static func tap(_ sink: @escaping @Sendable ([Float]) -> Void) -> AVAudioNodeTapBlock {
        { buffer, _ in sink(monoSamples(buffer)) }
    }

    private static func microphoneAllowed() async -> Bool {
        switch AVCaptureDevice.authorizationStatus(for: .audio) {
        case .authorized: return true
        case .notDetermined: return await AVCaptureDevice.requestAccess(for: .audio)
        default: return false
        }
    }
}

/// A float PCM buffer's frames averaged down to one channel.
nonisolated func monoSamples(_ buffer: AVAudioPCMBuffer) -> [Float] {
    guard let data = buffer.floatChannelData else { return [] }
    let frames = Int(buffer.frameLength)
    let channels = Int(buffer.format.channelCount)
    if buffer.format.isInterleaved {
        let all = UnsafeBufferPointer(start: data[0], count: frames * channels)
        return mixToMono((0..<channels).map { c in stride(from: c, to: all.count, by: channels).map { all[$0] } })
    }
    return mixToMono((0..<channels).map { Array(UnsafeBufferPointer(start: data[$0], count: frames)) })
}

/// Reads any audio file the system can decode and converts it to 16 kHz mono
/// WAV, as the web does for an uploaded clip. A file longer than the sidecar
/// would store is refused before it is read.
nonisolated func speechWav(fromFile url: URL) throws -> Data {
    let file = try AVAudioFile(forReading: url)
    let seconds = Double(file.length) / file.processingFormat.sampleRate
    if let refusal = clipUploadRefusal(bytes: nil, seconds: seconds) { throw ClipRefused(message: refusal) }
    guard let buffer = AVAudioPCMBuffer(pcmFormat: file.processingFormat,
                                        frameCapacity: AVAudioFrameCount(file.length)) else {
        throw CocoaError(.fileReadCorruptFile)
    }
    try file.read(into: buffer)
    return wavFromSamples(monoSamples(buffer), sampleRate: file.processingFormat.sampleRate)
}

struct ClipRefused: LocalizedError {
    let message: String
    var errorDescription: String? { message }
}

/// Plays one clip at a time. Starting another stops the one playing, and
/// stopping counts as finishing, not as an error.
@MainActor @Observable
final class ClipPlayer: NSObject, AVAudioPlayerDelegate {
    @ObservationIgnored private var player: AVAudioPlayer?
    @ObservationIgnored private var done: CheckedContinuation<Void, Error>?
    /// What is playing, so a row can show Stop for its own clip.
    private(set) var playing: String?

    struct PlaybackFailed: LocalizedError {
        var errorDescription: String? { "audio playback failed" }
    }

    /// Plays `audio` (wav, mp3 or flac, whatever the provider sent) to the end.
    func play(_ audio: Data, key: String) async throws {
        stop()
        let player: AVAudioPlayer
        do {
            player = try AVAudioPlayer(data: audio)
        } catch {
            throw PlaybackFailed()
        }
        player.delegate = self
        self.player = player
        playing = key
        try await withCheckedThrowingContinuation { continuation in
            done = continuation
            if !player.play() { finish(PlaybackFailed()) }
        }
    }

    func stop() {
        player?.stop()
        finish(nil)
    }

    private func finish(_ error: Error?) {
        player = nil
        playing = nil
        let continuation = done
        done = nil
        if let error { continuation?.resume(throwing: error) } else { continuation?.resume() }
    }

    /// Ignores a player that was already replaced, so its late callback
    /// doesn't end the clip playing now.
    private func finished(_ id: ObjectIdentifier, _ error: Error?) {
        guard let player, ObjectIdentifier(player) == id else { return }
        finish(error)
    }

    nonisolated func audioPlayerDidFinishPlaying(_ player: AVAudioPlayer, successfully flag: Bool) {
        let id = ObjectIdentifier(player)
        Task { @MainActor in self.finished(id, flag ? nil : PlaybackFailed()) }
    }

    nonisolated func audioPlayerDecodeErrorDidOccur(_ player: AVAudioPlayer, error: Error?) {
        let id = ObjectIdentifier(player)
        Task { @MainActor in self.finished(id, PlaybackFailed()) }
    }
}
