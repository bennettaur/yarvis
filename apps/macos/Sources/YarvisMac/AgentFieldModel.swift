import AppKit
import AVFoundation
import Foundation
import Observation
import YarvisClient

/// The Agent Field page. The field, its music and the activity stream run
/// only while the page is on screen; leaving it stops all three, as on the web.
@MainActor @Observable
final class AgentFieldModel {
    private let client: YarvisClient

    private(set) var frame: CGImage?
    private(set) var hud = FieldHud()
    private(set) var started = false
    private(set) var manual = false
    private(set) var hudHidden = false
    /// The intensity slider, 0 to 100, as on the web.
    var slider = 40.0 {
        didSet { field?.manualValue = slider / 100 }
    }

    @ObservationIgnored private var field: AgentField?
    @ObservationIgnored private var audio: FieldAudio?
    @ObservationIgnored private var frameTask: Task<Void, Never>?
    @ObservationIgnored private var streamTask: Task<Void, Never>?
    @ObservationIgnored private var size = CGSize(width: 320, height: 180)

    private static let reconnectDelay: Duration = .seconds(2)
    private static let frameInterval: Duration = .milliseconds(16)

    init(client: YarvisClient) {
        self.client = client
    }

    private var now: Double { ProcessInfo.processInfo.systemUptime }

    /// A fresh field each time the page opens, with the start prompt up.
    func open() {
        close()
        let field = AgentField(reducedMotion: NSWorkspace.shared.accessibilityDisplayShouldReduceMotion)
        field.manualValue = slider / 100
        field.resize(width: size.width, height: size.height)
        self.field = field
        frameTask = Task { [weak self] in
            while !Task.isCancelled {
                self?.tick()
                try? await Task.sleep(for: Self.frameInterval)
            }
        }
        streamTask = Task { [weak self] in await self?.follow(field) }
    }

    func close() {
        frameTask?.cancel()
        frameTask = nil
        streamTask?.cancel()
        streamTask = nil
        audio?.stop()
        audio = nil
        field = nil
        frame = nil
        started = false
        manual = false
        hudHidden = false
    }

    func resize(_ size: CGSize) {
        self.size = size
        field?.resize(width: size.width, height: size.height)
    }

    /// Unlocks sound. Without an audio device the field still runs silent.
    func start() {
        guard let field, !field.started else { return }
        field.start()
        started = true
        do {
            let audio = try FieldAudio { [weak self, weak field] in
                // The output changed and the engine wouldn't restart: the
                // field falls back to wall-clock time and runs silent.
                guard let self, let field, self.field === field else { return }
                field.synth = nil
                self.audio = nil
            }
            audio.synth.setMuted(field.muted)
            field.synth = audio.synth
            self.audio = audio
        } catch {
            // No output device: the field runs silent.
        }
    }

    /// A key with no modifiers held. False when the key isn't one of the field's.
    func key(_ key: String) -> Bool {
        guard let field else { return false }
        switch field.key(key, now: now) {
        case .ignored: return false
        case .startAudio: start()
        case .toggleMute: audio?.synth.setMuted(field.muted)
        case .toggleFullscreen: NSApp.keyWindow?.toggleFullScreen(nil)
        case .handled: break
        }
        manual = field.manual
        hudHidden = field.hudHidden
        return true
    }

    private func tick() {
        guard let field else { return }
        let t = now
        field.sched(now: t)
        field.frame(now: t)
        frame = Self.image(field.canvas)
        if field.hud != hud { hud = field.hud }
    }

    /// Follows the activity stream, reconnecting when it drops. The stream
    /// opens with a ping, so the first frame of either kind means it is live.
    /// Takes the field it opened with, so a frame that lands after the page
    /// reopens can't reach the new one.
    private func follow(_ field: AgentField) async {
        while !Task.isCancelled {
            do {
                for try await frame in try client.activityStream() {
                    if Task.isCancelled { return }
                    field.setLive(true)
                    if case .event(let event) = frame { field.push(event, now: now) }
                }
            } catch YarvisError.unauthorized {
                field.setLive(false)
                return
            } catch {
                // Dropped or never connected: retried below.
            }
            if Task.isCancelled { return }
            field.setLive(false)
            try? await Task.sleep(for: Self.reconnectDelay)
        }
    }

    private static func image(_ canvas: FieldCanvas) -> CGImage? {
        let data = canvas.pixels.withUnsafeBufferPointer { Data(buffer: $0) }
        guard let provider = CGDataProvider(data: data as CFData) else { return nil }
        return CGImage(width: canvas.width, height: canvas.height, bitsPerComponent: 8, bitsPerPixel: 32,
                       bytesPerRow: canvas.width * 4, space: CGColorSpaceCreateDeviceRGB(),
                       bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.noneSkipLast.rawValue),
                       provider: provider, decode: nil, shouldInterpolate: false, intent: .defaultIntent)
    }
}

/// Plays a `ChipSynth` through the default output. Unchecked because the
/// engine is only restarted from the main queue, where the model also stops it.
private final class FieldAudio: @unchecked Sendable {
    let synth: ChipSynth
    private let engine = AVAudioEngine()
    private var observer: NSObjectProtocol?

    /// `onFailure` runs on the main actor when the output changed and the
    /// engine wouldn't start again.
    init(onFailure: @escaping @MainActor () -> Void) throws {
        let rate = engine.outputNode.outputFormat(forBus: 0).sampleRate
        let synth = ChipSynth(sampleRate: rate > 0 ? rate : 48000)
        self.synth = synth
        guard let format = AVAudioFormat(standardFormatWithSampleRate: synth.sampleRate, channels: 1) else {
            throw CocoaError(.featureUnsupported)
        }
        let source = AVAudioSourceNode(format: format) { _, _, frames, list -> OSStatus in
            let buffers = UnsafeMutableAudioBufferListPointer(list)
            guard let first = buffers.first?.mData else { return noErr }
            synth.render(into: first.assumingMemoryBound(to: Float.self), count: Int(frames))
            for i in buffers.indices.dropFirst() {
                buffers[i].mData?.copyMemory(from: first, byteCount: Int(buffers[0].mDataByteSize))
            }
            return noErr
        }
        engine.attach(source)
        engine.connect(source, to: engine.mainMixerNode, format: format)
        try engine.start()
        // A change of output device stops the engine, which would freeze the
        // synth's clock and with it the field's music and beat.
        observer = NotificationCenter.default.addObserver(
            forName: .AVAudioEngineConfigurationChange, object: engine, queue: .main
        ) { [weak self] _ in
            do { try self?.engine.start() } catch { MainActor.assumeIsolated { onFailure() } }
        }
    }

    func stop() {
        if let observer { NotificationCenter.default.removeObserver(observer) }
        observer = nil
        engine.stop()
    }
}
