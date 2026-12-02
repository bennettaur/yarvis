import Foundation

// The Agent Field's chiptune voice, standing in for the web's Web Audio graph:
// oscillators, noise hits and a kick, a lowpassed pad, a bitcrush send and a
// limiter. Notes are scheduled ahead on the synth's own clock, as Web Audio's
// are, and rendered sample by sample by whatever audio output pulls `render`.

public enum ChipWave: Sendable, Equatable {
    case sine, triangle, sawtooth
    /// Pulse waves with a 12.5%, 25% and 50% duty cycle, the NES's three.
    case p125, p25, p50
}

public enum ChipVoice: Sendable, Equatable {
    /// `slide` is semitones reached by the end, `detune` is cents, `attack`
    /// is seconds. `hold` keeps full volume until just before the end instead
    /// of decaying, and `pad` routes through the pad's lowpass filter.
    case tone(start: Double, midi: Double, dur: Double, wave: ChipWave, vol: Double,
              slide: Double, detune: Double, attack: Double, hold: Bool, pad: Bool)
    /// White noise through a highpass, and a lowpass when `lowpass` is above 0.
    case noise(start: Double, dur: Double, vol: Double, highpass: Double, lowpass: Double)
    case kick(start: Double, vol: Double)

    var start: Double {
        switch self {
        case .tone(let s, _, _, _, _, _, _, _, _, _), .noise(let s, _, _, _, _), .kick(let s, _): return s
        }
    }

    var end: Double {
        switch self {
        case .tone(let s, _, let d, _, _, _, _, _, _, _): return s + d + 0.05
        case .noise(let s, let d, _, _, _): return s + d + 0.02
        case .kick(let s, _): return s + 0.45
        }
    }
}

public func midiToHz(_ m: Double) -> Double { 440 * pow(2, (m - 69) / 12) }

public final class ChipSynth: @unchecked Sendable {
    public let sampleRate: Double
    private let lock = NSLock()
    private var frame: Int64 = 0
    private var voices: [Playing] = []
    private var pending: [ChipVoice] = []
    private var params = Params()
    private var targets = Params()
    private var smoothing = Params(master: 0.05, dry: 0.2, wet: 0.2, padCutoff: 0.3)
    private var padState = 0.0
    private var noiseSeed: UInt32 = 0x1234_5678

    struct Params {
        var master = 0.6
        var dry = 1.0
        var wet = 0.0
        var padCutoff = 400.0
    }

    private struct Playing {
        var voice: ChipVoice
        var phase = 0.0
        var hp = (x: 0.0, y: 0.0)
        var lp = 0.0
    }

    public init(sampleRate: Double) {
        self.sampleRate = sampleRate
    }

    /// Seconds on the synth's clock: how much it has rendered.
    public var time: Double { lock.withLock { Double(frame) / sampleRate } }

    public func schedule(_ voice: ChipVoice) {
        lock.withLock { pending.append(voice) }
    }

    /// Voices scheduled and not yet finished, for tests.
    public var voiceCount: Int { lock.withLock { pending.count + voices.count } }

    /// Eases toward these the way Web Audio's `setTargetAtTime` does.
    public func setMix(dry: Double, wet: Double, padCutoff: Double) {
        lock.withLock {
            targets.dry = dry
            targets.wet = wet
            targets.padCutoff = padCutoff
        }
    }

    public func setMuted(_ muted: Bool) {
        lock.withLock { targets.master = muted ? 0 : 0.6 }
    }

    /// Fills `count` mono samples. Called from the audio thread.
    public func render(into out: UnsafeMutablePointer<Float>, count: Int) {
        lock.lock()
        defer { lock.unlock() }
        if !pending.isEmpty {
            voices.append(contentsOf: pending.map { Playing(voice: $0) })
            pending.removeAll(keepingCapacity: true)
        }
        let dt = 1 / sampleRate
        let k = (master: 1 - exp(-dt / smoothing.master), dry: 1 - exp(-dt / smoothing.dry),
                 wet: 1 - exp(-dt / smoothing.wet), pad: 1 - exp(-dt / smoothing.padCutoff))
        for i in 0..<count {
            let t = Double(frame) * dt
            params.master += (targets.master - params.master) * k.master
            params.dry += (targets.dry - params.dry) * k.dry
            params.wet += (targets.wet - params.wet) * k.wet
            params.padCutoff += (targets.padCutoff - params.padCutoff) * k.pad
            var bus = 0.0
            var pad = 0.0
            for v in voices.indices where t >= voices[v].voice.start && t < voices[v].voice.end {
                let (sample, toPad) = next(&voices[v], t: t, dt: dt)
                if toPad { pad += sample } else { bus += sample }
            }
            let a = 1 - exp(-2 * Double.pi * params.padCutoff * dt)
            padState += (pad - padState) * a
            bus += padState
            let crushed = (tanh(bus * 2.4) * 6).rounded() / 6
            // tanh stands in for the web's compressor: it keeps a dense mix from clipping.
            let mixed = tanh(bus * params.dry + crushed * params.wet)
            out[i] = Float(mixed * params.master)
            frame += 1
        }
        let now = Double(frame) * dt
        voices.removeAll { $0.voice.end <= now }
    }

    private func noise() -> Double {
        noiseSeed ^= noiseSeed << 13
        noiseSeed ^= noiseSeed >> 17
        noiseSeed ^= noiseSeed << 5
        return Double(noiseSeed) / Double(UInt32.max) * 2 - 1
    }

    private func next(_ p: inout Playing, t: Double, dt: Double) -> (Double, Bool) {
        switch p.voice {
        case let .tone(start, midi, dur, wave, vol, slide, detune, attack, hold, pad):
            let e = t - start
            let f0 = midiToHz(midi)
            var f = slide == 0 ? f0 : f0 * pow(midiToHz(midi + slide) / f0, min(1, e / dur))
            if detune != 0 { f *= pow(2, detune / 1200) }
            p.phase = (p.phase + f * dt).truncatingRemainder(dividingBy: 1)
            return (Self.wave(wave, p.phase) * Self.envelope(e, dur: dur, vol: vol, attack: attack, hold: hold), pad)
        case let .noise(start, dur, vol, highpass, lowpass):
            let e = t - start
            let x = noise()
            // One-pole highpass, then an optional one-pole lowpass.
            let rc = 1 / (2 * Double.pi * highpass)
            let alpha = rc / (rc + dt)
            let y = alpha * (p.hp.y + x - p.hp.x)
            p.hp = (x, y)
            var s = y
            if lowpass > 0 {
                p.lp += (s - p.lp) * (1 - exp(-2 * Double.pi * lowpass * dt))
                s = p.lp
            }
            return (s * vol * pow(0.0001 / vol, min(1, e / dur)), false)
        case let .kick(start, vol):
            let e = t - start
            let f = 160 * pow(38.0 / 160, min(1, e / 0.13))
            p.phase = (p.phase + f * dt).truncatingRemainder(dividingBy: 1)
            let g = 0.95 * vol
            return (sin(2 * .pi * p.phase) * g * pow(0.0001 / g, min(1, e / 0.28)), false)
        }
    }

    static func wave(_ wave: ChipWave, _ phase: Double) -> Double {
        switch wave {
        case .sine: return sin(2 * .pi * phase)
        case .triangle: return 1 - 4 * abs(phase - 0.5)
        case .sawtooth: return 2 * phase - 1
        case .p125: return phase < 0.125 ? 1 : -1
        case .p25: return phase < 0.25 ? 1 : -1
        case .p50: return phase < 0.5 ? 1 : -1
        }
    }

    /// The web's gain ramps: up from silence over `attack`, then either an
    /// exponential fall to silence at `dur` or, with `hold`, flat until 30 ms
    /// before the end.
    static func envelope(_ e: Double, dur: Double, vol: Double, attack: Double, hold: Bool) -> Double {
        if e < 0 || e >= dur { return 0 }
        if e < attack { return 0.0001 + (vol - 0.0001) * e / attack }
        if hold {
            let release = max(attack, dur - 0.03)
            if e < release { return vol }
            return vol * (1 - (e - release) / max(dur - release, 1e-6))
        }
        return vol * pow(0.0001 / vol, (e - attack) / max(dur - attack, 1e-6))
    }
}
