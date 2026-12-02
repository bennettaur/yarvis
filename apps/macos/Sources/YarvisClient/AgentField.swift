import Foundation

// AGENT//FIELD: the Agent Field page's 8-bit visualizer and chiptune
// sequencer, ported from the web's `components/field/engine.ts`. More events
// means more shapes, a faster warp and harder music. It draws into a small
// pixel buffer (`FieldCanvas`) that the page scales up without smoothing, and
// schedules notes on a `ChipSynth` once audio is unlocked.

public enum FieldEventType: String, Sendable, CaseIterable {
    case prompt, tool, read, edit, bash, search, spawn
    case subagentDone = "subagent_done"
    case done, error, notify

    /// How much one event of this type adds to the activity level.
    var weight: Double {
        switch self {
        case .prompt: return 2
        case .tool: return 1
        case .read: return 0.6
        case .edit: return 1.5
        case .bash: return 1.2
        case .search: return 1
        case .spawn: return 3
        case .subagentDone: return 2
        case .done: return 2.5
        case .error: return 4
        case .notify: return 1
        }
    }

    /// Unknown event types count as a generic tool call.
    public init(wire: String) {
        self = FieldEventType(rawValue: wire) ?? .tool
    }

    /// What keys 1 to 8 fire.
    public static let testEvents: [FieldEventType] = [.read, .edit, .bash, .search, .spawn, .subagentDone, .done, .error]
}

/// One node per origin and source: a Claude session and a Yarvis job may share a name.
public func fieldNodeKey(origin: String, source: String) -> String { "\(origin):\(source)" }

// MARK: - Tuning

enum FieldTuning {
    static let halfLife = 10.0 // seconds for activity to halve
    static let saturation = 12.0 // activity needed for ~63% intensity
    static let climaxIn = 0.55 // crossing this upward fires the big burst and crash
    static let climaxOut = 0.4 // re-arms once intensity falls below this
    static let logicalHeight = 180
    static let maxShapes = 450
    static let maxParticles = 1000
    // Effects are pushed by events but expire only in the render pass, which
    // stops while the page is hidden. Past a cap the oldest go first.
    static let maxStreams = 250
    static let maxPackets = 200
    static let maxRings = 100
    static let maxRockets = 20
    static let maxBeats = 200
    static let eventRateWindow = 60.0 // the HUD's EVT/MIN
    // A node with no events for this long spirals away, unless it was only just made.
    static let nodeIdleExpiry = 90.0
    static let nodeMinAge = 5.0
}

public struct FieldColor: Sendable, Equatable {
    public var r: UInt8, g: UInt8, b: UInt8
    public init(_ hex: UInt32) {
        r = UInt8((hex >> 16) & 0xff)
        g = UInt8((hex >> 8) & 0xff)
        b = UInt8(hex & 0xff)
    }

    static let red = FieldColor(0xff2a3a)
    static let dred = FieldColor(0x7a0f18)
    static let white = FieldColor(0xffffff)
    static let gray = FieldColor(0x8a8a8a)
    static let pink = FieldColor(0xff6b78)
    static let blush = FieldColor(0xffb3b8)
}

/// Seedable, so tests get the same field every run.
public struct FieldRandom: Sendable {
    private var state: UInt64

    public init(seed: UInt64 = UInt64.random(in: 0...UInt64.max)) { state = seed }

    /// In [0, 1).
    public mutating func next() -> Double {
        state &+= 0x9E37_79B9_7F4A_7C15
        var z = state
        z = (z ^ (z >> 30)) &* 0xBF58_476D_1CE4_E5B9
        z = (z ^ (z >> 27)) &* 0x94D0_49BB_1331_11EB
        z ^= z >> 31
        return Double(z >> 11) / Double(1 << 53)
    }

    mutating func range(_ a: Double, _ b: Double) -> Double { a + next() * (b - a) }
    mutating func upTo(_ a: Double) -> Double { next() * a }
    mutating func chance(_ p: Double) -> Bool { next() < p }
    mutating func pick<T>(_ list: [T]) -> T { list[min(list.count - 1, Int(next() * Double(list.count)))] }
}

/// The web's `mulberry32`, so a motif's seed gives the same tune on both.
struct Mulberry32 {
    private var a: UInt32
    init(_ seed: UInt32) { a = seed }

    mutating func next() -> Double {
        a = a &+ 0x6D2B_79F5
        var t = (a ^ (a >> 15)) &* (1 | a)
        t = (t &+ ((t ^ (t >> 7)) &* (61 | t))) ^ t
        return Double(t ^ (t >> 14)) / 4_294_967_296
    }
}

// MARK: - Pixels

/// An RGBA pixel buffer with the few canvas operations the field draws with.
/// Coordinates truncate toward zero, as the web's `| 0` does.
public struct FieldCanvas: Sendable {
    public private(set) var width: Int
    public let height: Int
    public private(set) var pixels: [UInt8]
    var alpha = 1.0
    var offset = (x: 0, y: 0)

    init(width: Int, height: Int) {
        self.width = width
        self.height = height
        pixels = [UInt8](repeating: 0, count: width * height * 4)
        for i in stride(from: 3, to: pixels.count, by: 4) { pixels[i] = 255 }
    }

    mutating func resize(width: Int) {
        guard width != self.width, width > 0 else { return }
        self = FieldCanvas(width: width, height: height)
    }

    public func pixel(_ x: Int, _ y: Int) -> FieldColor {
        let i = (y * width + x) * 4
        return FieldColor(UInt32(pixels[i]) << 16 | UInt32(pixels[i + 1]) << 8 | UInt32(pixels[i + 2]))
    }

    mutating func fill(_ x: Int, _ y: Int, _ w: Int, _ h: Int, _ c: FieldColor) {
        let x0 = max(0, x + offset.x), y0 = max(0, y + offset.y)
        let x1 = min(width, x + offset.x + w), y1 = min(height, y + offset.y + h)
        guard x0 < x1, y0 < y1, alpha > 0 else { return }
        let a = Int(min(1, alpha) * 256)
        let keep = 256 - a
        let (r, g, b) = (Int(c.r) * a + 128, Int(c.g) * a + 128, Int(c.b) * a + 128)
        pixels.withUnsafeMutableBufferPointer { p in
            for yy in y0..<y1 {
                var i = (yy * width + x0) * 4
                for _ in x0..<x1 {
                    if keep == 0 {
                        p[i] = c.r
                        p[i + 1] = c.g
                        p[i + 2] = c.b
                    } else {
                        p[i] = UInt8((r + Int(p[i]) * keep) >> 8)
                        p[i + 1] = UInt8((g + Int(p[i + 1]) * keep) >> 8)
                        p[i + 2] = UInt8((b + Int(p[i + 2]) * keep) >> 8)
                    }
                    i += 4
                }
            }
        }
    }

    mutating func fillRect(_ x: Double, _ y: Double, _ w: Double, _ h: Double, _ c: FieldColor) {
        fill(Int(x), Int(y), Int(w), Int(h), c)
    }

    mutating func px(_ x: Double, _ y: Double, _ c: FieldColor) {
        guard x.isFinite, y.isFinite, abs(x) < 1e6, abs(y) < 1e6 else { return }
        fill(Int(x), Int(y), 1, 1, c)
    }

    /// Moves rows `y..<y+h` sideways by `dx`, as the web's glitch does with
    /// `getImageData` and `putImageData`. What slides off is lost.
    mutating func shiftRows(y: Int, h: Int, dx: Int) {
        guard dx != 0 else { return }
        for row in max(0, y)..<min(height, y + h) {
            let base = row * width * 4
            let line = Array(pixels[base..<(base + width * 4)])
            for x in 0..<width {
                let src = x - dx
                guard src >= 0, src < width else { continue }
                for c in 0..<4 { pixels[base + x * 4 + c] = line[src * 4 + c] }
            }
        }
    }

    mutating func invert() {
        for i in stride(from: 0, to: pixels.count, by: 4) {
            pixels[i] = 255 - pixels[i]
            pixels[i + 1] = 255 - pixels[i + 1]
            pixels[i + 2] = 255 - pixels[i + 2]
        }
    }
}

// MARK: - Sprites and shapes

enum FieldSprite: String, CaseIterable {
    case robot, term, spark, node, brace, brain

    var rows: [String] {
        switch self {
        case .robot: return ["..XXXXX..", ".X.....X.", ".X.R.R.X.", ".X.....X.", ".X.XXX.X.", "..XXXXX..", "XXXXXXXXX", "X.XXXXX.X", "..X...X.."]
        case .term: return ["XXXXXXXXXXX", "X.........X", "X.R.......X", "X..R......X", "X.R..WWW..X", "X.........X", "XXXXXXXXXXX"]
        case .spark: return ["...W...", ".W.W.W.", "..WWW..", "WWWRWWW", "..WWW..", ".W.W.W.", "...W..."]
        case .node: return [".XXX.", "XRRRX", "XRWRX", "XRRRX", ".XXX."]
        case .brace: return ["..XX.....XX..", ".X.........X.", ".X...R.R...X.", "X...........X", ".X...WWW...X.", ".X.........X.", "..XX.....XX.."]
        case .brain: return ["...XXXX.XXXX...", ".XXX..X.X..XXX.", "X..YY.X.X.YY..X", "X.Y...X.X...Y.X", "XY..YYX.XYY..YX", "X..Y..X.X..Y..X", "X.Y..YX.XY..Y.X", ".XX.Y.X.X.Y.XX.", "..X..YX.XY..X..", "...XXX...XXX..."]
        }
    }

    static let flyers: [FieldSprite] = [.robot, .term, .spark, .brace, .brain]

    /// A robot marks a Claude Code session, a brain Yarvis's own work.
    static func node(origin: String) -> FieldSprite { origin == "yarvis" ? .brain : .robot }
}

enum FieldGeom: CaseIterable {
    case square, tri, diamond, hex, circle, cross, bit, chevron
    // "bit" twice, as on the web, so it turns up twice as often.
    static let weighted: [FieldGeom] = [.square, .tri, .diamond, .hex, .circle, .cross, .bit, .bit, .chevron]
}

enum FieldKind {
    case geom(FieldGeom)
    case sprite(FieldSprite)
}

enum FieldPath { case line, sine, spiralIn, spiralOut, orbit }

struct FieldShape {
    var p: FieldPath
    var t = 0.0, delay = 0.0, rot = 0.0, vrot = 0.0
    var size = 3.0
    var kind: FieldKind = .geom(.square)
    var color = FieldColor.white
    var head = 0.0, x = 0.0, y = 0.0, vx = 0.0, vy = 0.0
    var y0 = 0.0, amp = 0.0, f = 0.0, ph = 0.0
    var cx = 0.0, cy = 0.0, r = 0.0, r0 = 0.0, a = 0.0, va = 0.0, vr = 0.0, rmax = 0.0, life = 0.0
}

struct FieldParticle { var x, y, vx, vy, life, max: Double; var color: FieldColor; var sz: Int }
struct FieldRocket { var x, y, vy, ty: Double; var color: FieldColor }
struct FieldRing { var x, y, r, vr, life: Double; var color: FieldColor }
struct FieldPacket { var x0, y0, x1, y1, p, sp: Double; var color: FieldColor }
struct FieldStream { var x, y, vx, len: Double; var color: FieldColor; var w: Int }
struct FieldStar { var x, y, z: Double }

struct FieldNode {
    var source: String
    var origin: String
    var a: Double
    var x: Double
    var y: Double
    var heat = 0.0
    var count = 0
    var last: Double
    var born: Double
    var grow = 0.0
}

enum FieldBeat {
    case kick, snare, roll, bar, drop
    case lead(Int)
    case wub(Int)
}

// MARK: - HUD

public enum FieldLogTone: Sendable, Equatable { case error, bright, dim }

public struct FieldLogLine: Sendable, Equatable {
    public var text: String
    public var tone: FieldLogTone
}

public struct FieldHudNode: Sendable, Equatable, Identifiable {
    public var id: String
    public var origin: String
    public var source: String
    public var hot: Bool
    /// Points, as the web's bar width in CSS pixels.
    public var barWidth: Double
}

public struct FieldHud: Sendable, Equatable {
    /// Of 20 meter cells; the last four of those lit are white.
    public var meterLit = 0
    public var stats = ""
    public var nodes: [FieldHudNode] = []
    public var log: [FieldLogLine] = []

    public init() {}

    init(meterLit: Int, stats: String, nodes: [FieldHudNode], log: [FieldLogLine]) {
        self.meterLit = meterLit
        self.stats = stats
        self.nodes = nodes
        self.log = log
    }
}

/// What a key asked for that the page itself has to do.
public enum FieldKeyAction: Sendable, Equatable {
    /// Not one of the field's keys; let it through.
    case ignored
    case handled
    case startAudio
    case toggleMute
    case toggleFullscreen
}

// MARK: - Engine

public final class AgentField {
    // Live state. `intensity` (0 to 1) eases each frame toward `target`.
    public private(set) var intensity = 0.0
    var target = 0.0
    var activity = 0.0
    public var manual = false
    /// The manual slider, 0 to 1.
    public var manualValue = 0.4
    public var demo = false
    public private(set) var live = false
    private var liveEverOpen = false
    public var muted = false
    public private(set) var started = false
    public var hudHidden = false
    var climax = false
    var transpose = 0
    var shake = 0.0
    var flash = 0.0
    var flashColor = FieldColor.white
    var warp = 0.0
    var warpDir = 1.0
    var eventTimes: [Double] = []

    public let reducedMotion: Bool
    private var random: FieldRandom
    public private(set) var canvas: FieldCanvas
    public private(set) var hud = FieldHud()
    public var synth: ChipSynth? {
        didSet {
            nextT = 0
            beatQ.removeAll()
        }
    }

    var W: Double { Double(canvas.width) }
    var H: Double { Double(canvas.height) }
    var core: (x: Double, y: Double) { (W * 0.5, H * 0.5) }

    var shapes: [FieldShape] = []
    var particles: [FieldParticle] = []
    var rockets: [FieldRocket] = []
    var rings: [FieldRing] = []
    var packets: [FieldPacket] = []
    var streams: [FieldStream] = []
    var stars: [FieldStar] = []
    /// Insertion order is the orbit order, as a JS `Map` keeps it.
    var nodeOrder: [String] = []
    var nodes: [String: FieldNode] = [:]
    var coreSpin = 0.0
    var corePulse = 0.0
    var glitchFrames = 0
    var orbitPhase = 0.0
    var breathPhase = 0.0
    var spawnAcc = 0.0
    var hudT = 0.0
    var demoT = 0.0
    var logLines: [FieldLogLine] = []
    /// The time of the last frame, or nil before the first.
    private var lastFrame: Double?
    /// The page's clock for the last frame or event, which the sequencer uses
    /// before audio is unlocked.
    private var wallNow = 0.0

    // Sequencer
    var motif: [[(n: Int, len: Int)?]] = []
    var seed: UInt32 = 7
    var nextT = 0.0
    var step = 0
    var bar = 0
    public private(set) var bpm = 96.0
    var beatQ: [(t: Double, k: FieldBeat)] = []
    var pendingSfx: [FieldEventType] = []

    public init(width: Int = 320, reducedMotion: Bool = false, random: FieldRandom = FieldRandom()) {
        self.reducedMotion = reducedMotion
        self.random = random
        canvas = FieldCanvas(width: max(1, width), height: FieldTuning.logicalHeight)
        genMotif(Self.progA)
        initStars()
    }

    /// Sizes the buffer to the page's aspect ratio at a fixed 180-pixel height.
    public func resize(width: Double, height: Double) {
        guard width > 0, height > 0 else { return }
        canvas.resize(width: Int((Double(FieldTuning.logicalHeight) * width / height).rounded()))
    }

    /// Marks audio as unlocked; the page attaches the synth.
    public func start() {
        started = true
    }

    /// Called on every stream frame: a ping must not undo the user's D.
    public func setLive(_ connected: Bool) {
        if connected && live { return }
        live = connected
        if connected {
            // The automatic fallback demo gives way to the real feed.
            liveEverOpen = true
            demo = false
        } else if !liveEverOpen {
            demo = true
        }
    }

    /// A key press with no modifiers held. `key` is the character typed,
    /// `"escape"` for Escape.
    public func key(_ key: String, now: Double) -> FieldKeyAction {
        if !started {
            // Escape is how a dialog closes, not a request for sound.
            return key == "escape" ? .ignored : .startAudio
        }
        switch key.lowercased() {
        case "s":
            muted.toggle()
            return .toggleMute
        case "d": demo.toggle()
        case "a": manual.toggle()
        case "h": hudHidden.toggle()
        case "f": return .toggleFullscreen
        case "1", "2", "3", "4", "5", "6", "7", "8":
            let index = Int(key)! - 1
            push(ActivityEvent(origin: "claude", type: FieldEventType.testEvents[index].rawValue, source: "manual", label: "test"), now: now)
        default: return .ignored
        }
        return .handled
    }

    // MARK: Sequencer

    static let scale = [0, 2, 3, 5, 7, 8, 11]
    static let root = 62 // D harmonic minor
    static let chords = (dm: [50, 53, 57], bb: [46, 50, 53], gm: [43, 46, 50], a: [45, 49, 52], eb: [51, 55, 58])
    static let progA = [chords.dm, chords.bb, chords.gm, chords.a]
    static let progB = [chords.dm, chords.bb, chords.eb, chords.a]

    private var clock: Double { synth?.time ?? wallNow }
    private var stepDur: Double { 60 / bpm / 4 }

    func genMotif(_ prog: [[Int]]) {
        var r = Mulberry32(seed)
        seed &+= 1
        motif = []
        for b in 0..<4 {
            let ch = prog[b]
            var notes: [(n: Int, len: Int)?] = Array(repeating: nil, count: 16)
            var s = 0
            while s < 16 {
                let strong = s % 4 == 0 ? 0.85 : s % 2 == 0 ? 0.45 : 0.22
                if r.next() < strong {
                    let n = r.next() < 0.7
                        ? ch[Int(r.next() * 3)] + 24
                        : Self.root + Self.scale[Int(r.next() * 7)] + (r.next() < 0.5 ? 0 : 12)
                    let len = r.next() < 0.35 ? 2 : 1
                    notes[s] = (n, len)
                    if len == 2 { s += 1 }
                }
                s += 1
            }
            motif.append(notes)
        }
    }

    /// Schedules the steps due in the next 120 ms. The page calls this on a
    /// timer that keeps running when frames don't, since the beat queue drives
    /// the visuals with or without sound.
    public func sched(now: Double) {
        wallNow = now
        let t = clock
        if nextT < t { nextT = t + 0.05 }
        while nextT < t + 0.12 {
            playStep(nextT)
            nextT += stepDur
            step = (step + 1) % 16
            if step == 0 {
                bar += 1
                onBar()
            }
        }
        if beatQ.count > FieldTuning.maxBeats { beatQ.removeFirst(beatQ.count - FieldTuning.maxBeats) }
    }

    private var curProg: [[Int]] { intensity > 0.5 && (bar / 8) % 2 == 1 ? Self.progB : Self.progA }

    private func onBar() {
        if bar % 8 == 0 { genMotif(curProg) }
        let I = intensity
        if !climax && I > FieldTuning.climaxIn {
            climax = true
            crash(nextT)
            beatQ.append((nextT, .drop))
        } else if climax && I < FieldTuning.climaxOut {
            climax = false
        }
        if I > 0.8 && bar % 8 == 0 { warpDir *= -1 }
        if bar % 4 == 0 { transpose = I > 0.88 ? 2 : 0 } // key lift into overdrive
    }

    private func tone(_ t: Double, _ midi: Int, _ dur: Double, _ wave: ChipWave, _ vol: Double,
                      slide: Double = 0, detune: Double = 0, a: Double = 0.004, hold: Bool = false, pad: Bool = false) {
        synth?.schedule(.tone(start: t, midi: Double(midi), dur: dur, wave: wave, vol: vol,
                              slide: slide, detune: detune, attack: a, hold: hold, pad: pad))
    }

    private func noiseHit(_ t: Double, _ dur: Double, _ vol: Double, _ hp: Double = 1000, _ lp: Double = 0) {
        synth?.schedule(.noise(start: t, dur: dur, vol: vol, highpass: hp, lowpass: lp))
    }

    private func kick(_ t: Double, _ v: Double = 1) { synth?.schedule(.kick(start: t, vol: v)) }

    private func snare(_ t: Double, _ v: Double = 1) {
        noiseHit(t, 0.16, 0.45 * v, 1200)
        tone(t, 52, 0.08, .triangle, 0.25 * v, slide: -7)
    }

    private func hat(_ t: Double, open: Bool) { noiseHit(t, open ? 0.12 : 0.035, open ? 0.12 : 0.09, 7000) }

    private func crash(_ t: Double) {
        noiseHit(t, 1.1, 0.35, 400)
        kick(t, 1)
        tone(t, 74, 0.5, .p50, 0.06, slide: -24)
    }

    private func clamp(_ v: Double, _ a: Double, _ b: Double) -> Double { max(a, min(b, v)) }

    private func playStep(_ t: Double) {
        let I = intensity
        let s = step
        let pb = bar % 4
        let tr = transpose
        let ch = curProg[pb].map { $0 + tr }
        let sd = stepDur
        let over = I > 0.88
        synth?.setMix(dry: 1 - clamp((I - 0.55) * 0.8, 0, 0.35), wet: clamp((I - 0.55) * 1.6, 0, 0.75), padCutoff: 300 + I * 1800)
        // dark pad, always
        if s == 0 {
            tone(t, ch[0] - 24, sd * 16, .triangle, 0.14, a: 0.1, hold: true, pad: true)
            tone(t, ch[0] - 12, sd * 16, .sawtooth, 0.05, detune: -8, a: 0.2, hold: true, pad: true)
            tone(t, ch[2] - 12, sd * 16, .p50, 0.03, detune: 7, a: 0.25, pad: true)
        }
        // arpeggio: 8ths, then 16ths, then octave-jumping chaos
        if I > 0.08 && (s % 2 == 0 || I > 0.45) {
            let i = I > 0.45 ? s : s / 2
            var n = ch[i % 3] + 12 + 12 * ((i / 3) % 2)
            if I > 0.85 && random.chance(0.18) { n += random.pick([12, 24, -12, 1, 6]) }
            let dive: Double = over && pb == 3 && s >= 12 ? -12 : 0
            tone(t, n, sd * 0.9, .p125, 0.05 + 0.04 * I, slide: dive)
            if I > 0.9 { tone(t + sd / 2, ch[(i + 1) % 3] + 24, sd * 0.45, .p125, 0.04, slide: dive) } // 32nd-note doubles
        }
        // bass: octave pump, driving 16ths when busy
        if I > 0.28 {
            let drive = I > 0.6
            if drive || s % 2 == 0 {
                let bn = ch[0] - 12 + (s % 4 == 2 ? 12 : 0)
                let bd = sd * (drive ? 0.8 : 1.6)
                tone(t, bn, bd, .p25, 0.11)
                if I > 0.8 { tone(t, bn + 7, bd, .p50, 0.05) } // power-chord fifth
                if over && s % 4 == 0 { tone(t, bn - 12, sd * 1.8, .triangle, 0.18) } // low triangle thump
            }
        }
        // kick
        var k = I > 0.2 && s % 4 == 0
        if I > 0.65 && (s == 10 || s == 7) { k = true }
        if I > 0.85 && s % 2 == 0 && random.chance(0.5) { k = true }
        if I > 0.93 && s % 2 == 0 { k = true }
        if over && pb == 3 && s >= 12 { k = true } // kick run into each phrase
        if k {
            kick(t, 0.7 + 0.3 * I)
            beatQ.append((t, .kick))
        }
        // snare and fills
        if I > 0.4 && (s == 4 || s == 12) {
            snare(t)
            beatQ.append((t, .snare))
        }
        if I > 0.78 && pb == 3 && s >= 12 {
            snare(t, 0.5 + Double(s - 12) * 0.15)
            beatQ.append((t, .roll))
            if over { snare(t + sd / 2, 0.45 + Double(s - 12) * 0.15) }
        }
        if I > 0.93 && s % 4 == 2 { // blast: snare between every kick
            snare(t, 0.55)
            beatQ.append((t, .snare))
        }
        if over && s == 0 && pb == 0 { noiseHit(t, 0.6, 0.22, 3000) } // crash on each phrase
        // hats
        if I > 0.3 && (s % 4 == 2 || (I > 0.55 && s % 2 == 1) || I > 0.75) { hat(t, open: I > 0.6 && s % 8 == 6) }
        // lead
        if I > 0.55, pb < motif.count, let note = motif[pb][s] {
            let ln = note.n + tr + (I > 0.9 && random.chance(0.1) ? 12 : 0)
            let ld = sd * Double(note.len) * 0.95
            tone(t, ln, ld, .p25, 0.06 + 0.03 * I, detune: I > 0.85 ? random.range(-25, 25) : 0)
            if I > 0.82 { tone(t, ln + 12, ld, .p125, 0.035) } // octave double
            if over { tone(t + sd * 1.5, ln + 12, ld, .p125, 0.022) } // chip echo
            beatQ.append((t, .lead(note.n)))
        }
        // visual pulse for squads on the bass grid
        if I > 0.5 && s % 8 == 0 { beatQ.append((t, .wub(4 + Int(I * 4)))) }
        if s == 0 { beatQ.append((t, .bar)) }
        for _ in 0..<4 where !pendingSfx.isEmpty {
            sfx(pendingSfx.removeFirst(), t, ch)
        }
        if pendingSfx.count > 12 { pendingSfx.removeLast(pendingSfx.count - 12) }
    }

    private func sfx(_ type: FieldEventType, _ t: Double, _ ch: [Int]) {
        switch type {
        case .spawn:
            tone(t, 62, 0.28, .p50, 0.06, slide: 24)
        case .subagentDone:
            tone(t, ch[0] + 36, 0.12, .p125, 0.06)
            tone(t + 0.06, ch[2] + 36, 0.16, .p125, 0.05)
        case .done:
            for (i, n) in (ch + [ch[0] + 12]).enumerated() { tone(t + Double(i) * 0.045, n + 24, 0.2, .p25, 0.055) }
        case .error:
            tone(t, 50, 0.45, .sawtooth, 0.09, slide: -24)
            noiseHit(t, 0.25, 0.25, 300)
        case .prompt:
            tone(t, 86, 0.22, .p50, 0.05, slide: -12)
            noiseHit(t, 0.08, 0.12, 3000)
        case .notify:
            tone(t, 93, 0.18, .triangle, 0.07)
        default:
            let n = Self.root + 12 + Self.scale[Int(random.upTo(7))] + (random.chance(0.4) ? 12 : 0)
            tone(t, n, 0.05, .p125, 0.04)
        }
    }

    // MARK: Spawners

    private var spd: Double { 1 + 1.6 * intensity }
    private var aspect: (Double, Double) { (W / H * 0.62, 1) } // stretch spirals to the screen shape

    private func mk(_ shape: FieldShape) {
        guard shapes.count <= FieldTuning.maxShapes else { return }
        shapes.append(shape)
    }

    /// A shape with the web's random defaults, before a spawner's overrides.
    private func base(_ p: FieldPath) -> FieldShape {
        var m = FieldShape(p: p)
        m.rot = random.upTo(6.28)
        m.vrot = random.range(-4, 4)
        m.size = Double(Int(random.range(2, 6)))
        m.kind = .geom(random.pick(FieldGeom.weighted))
        m.color = random.pick([.white, .red, .pink])
        return m
    }

    private func fromEdge() -> (x: Double, y: Double, a: Double) {
        // A random edge point and a heading across the screen.
        let side = Int(random.upTo(4))
        let (x, y): (Double, Double)
        switch side {
        case 0: (x, y) = (-10, random.upTo(H))
        case 1: (x, y) = (W + 10, random.upTo(H))
        case 2: (x, y) = (random.upTo(W), -10)
        default: (x, y) = (random.upTo(W), H + 10)
        }
        let tx = random.range(W * 0.2, W * 0.8)
        let ty = random.range(H * 0.2, H * 0.8)
        return (x, y, atan2(ty - y, tx - x))
    }

    /// A straight line, `n` shapes in single file.
    private func squad(_ n: Int = 1, kind: FieldKind? = nil, color: FieldColor? = nil, gap: Double = 0.09) {
        let e = fromEdge()
        let v = random.range(50, 110) * spd
        let kind = kind ?? .geom(random.pick(FieldGeom.weighted))
        let color = color ?? random.pick([.white, .red, .pink, .gray])
        let size = Double(Int(random.range(2, 5)))
        for i in 0..<n {
            var m = base(.line)
            m.x = e.x; m.y = e.y
            m.vx = cos(e.a) * v; m.vy = sin(e.a) * v
            m.head = e.a
            m.delay = Double(i) * gap
            m.kind = kind; m.color = color; m.size = size
            mk(m)
        }
    }

    /// `n` shapes abreast, moving together.
    private func wall(_ n: Int = 5) {
        let fromLeft = random.chance(0.5)
        let v = (fromLeft ? 1 : -1) * random.range(60, 120) * spd
        let kind = FieldKind.geom(random.pick(FieldGeom.weighted))
        let color = random.pick([FieldColor.white, .red])
        let y0 = random.range(H * 0.1, H * 0.5)
        let gap = random.range(8, 16)
        for i in 0..<n {
            var m = base(.line)
            m.x = fromLeft ? -10 : W + 10
            m.y = y0 + Double(i) * gap
            m.vx = v
            m.head = fromLeft ? 0 : .pi
            m.kind = kind; m.color = color; m.size = 3
            m.delay = abs(Double(i) - Double(n - 1) / 2) * 0.06
            mk(m)
        }
    }

    /// A sine train.
    private func wave(_ n: Int = 8) {
        let fromLeft = random.chance(0.5)
        let v = (fromLeft ? 1 : -1) * random.range(50, 90) * spd
        let kind = FieldKind.geom(random.pick(FieldGeom.weighted))
        let color = random.pick([FieldColor.pink, .white, .red])
        let y0 = random.range(H * 0.2, H * 0.8)
        let amp = random.range(10, 35)
        let f = random.range(2, 4)
        for i in 0..<n {
            var m = base(.sine)
            m.x = fromLeft ? -10 : W + 10
            m.y0 = y0; m.vx = v; m.amp = amp; m.f = f
            m.delay = Double(i) * 0.08
            m.kind = kind; m.color = color; m.size = Double(2 + i % 2)
            mk(m)
        }
    }

    /// Converges onto a point, spinning faster as the shapes close in.
    private func spiralIn(_ cx: Double, _ cy: Double, _ n: Int = 8, r0: Double? = nil, kind: FieldKind? = nil,
                          color: FieldColor? = nil, arms: Int = 1, gap: Double = 0.1, size: Double = 3) {
        let r0 = r0 ?? hypot(W, H) * 0.55
        let kind = kind ?? .geom(random.pick(FieldGeom.weighted))
        let color = color ?? random.pick([.white, .red, .pink])
        let arms = max(1, arms)
        let dir: Double = random.chance(0.5) ? 1 : -1
        for i in 0..<n {
            var m = base(.spiralIn)
            m.cx = cx; m.cy = cy; m.r = r0; m.r0 = r0
            m.a = Double(i % arms) / Double(arms) * 6.28
            m.va = dir * random.range(1.2, 1.8)
            m.vr = random.range(55, 85) * spd
            m.delay = Double(i / arms) * gap
            m.kind = kind; m.color = color; m.size = size
            mk(m)
        }
    }

    /// Unwinds outward from a point.
    private func spiralOut(_ cx: Double, _ cy: Double, _ n: Int = 8, kind: FieldKind? = nil,
                           color: FieldColor? = nil, arms: Int = 1, size: Double = 3) {
        let kind = kind ?? .geom(random.pick(FieldGeom.weighted))
        let color = color ?? random.pick([.white, .red, .pink])
        let arms = max(1, arms)
        let dir: Double = random.chance(0.5) ? 1 : -1
        for i in 0..<n {
            var m = base(.spiralOut)
            m.cx = cx; m.cy = cy; m.r = 1
            m.a = Double(i % arms) / Double(arms) * 6.28
            m.va = dir * random.range(1.4, 2.2)
            m.vr = random.range(35, 60) * spd
            m.rmax = hypot(W, H) * 0.6
            m.delay = Double(i / arms) * 0.08
            m.kind = kind; m.color = color; m.size = size
            mk(m)
        }
    }

    /// Straight rays out of a point.
    private func radial(_ cx: Double, _ cy: Double, _ n: Int = 10, kind: FieldKind? = nil,
                        color: FieldColor = .white, v: Double = 90, size: Double = 2) {
        let kind = kind ?? .geom(random.pick(FieldGeom.weighted))
        let v = v * spd
        let a0 = random.upTo(6.28)
        for i in 0..<n {
            let a = a0 + Double(i) / Double(n) * 6.28
            var m = base(.line)
            m.x = cx; m.y = cy
            m.vx = cos(a) * v; m.vy = sin(a) * v
            m.head = a
            m.kind = kind; m.color = color; m.size = size
            mk(m)
        }
    }

    /// Circles a point, then flings off tangentially.
    private func orbit(_ cx: Double, _ cy: Double, _ n: Int = 6) {
        let kind = FieldKind.geom(random.pick(FieldGeom.weighted))
        let color = random.pick([FieldColor.white, .pink])
        let r = random.range(18, 40)
        let dir: Double = random.chance(0.5) ? 1 : -1
        let life = random.range(1.5, 3)
        for i in 0..<n {
            var m = base(.orbit)
            m.cx = cx; m.cy = cy; m.r = r
            m.a = Double(i) / Double(n) * 6.28
            m.va = dir * random.range(2, 3) * spd
            m.life = life
            m.kind = kind; m.color = color; m.size = 2
            mk(m)
        }
    }

    private func flyer(_ sprite: FieldSprite) {
        let e = fromEdge()
        let v = random.range(45, 90) * spd
        var m = base(.line)
        m.x = e.x; m.y = e.y
        m.vx = cos(e.a) * v; m.vy = sin(e.a) * v
        m.kind = .sprite(sprite)
        m.color = .white
        m.size = random.chance(0.35) ? 6 : 3
        m.vrot = 0
        mk(m)
    }

    private func ambientSpawn() {
        let I = intensity
        let r = random.next()
        let c = core
        if I < 0.25 {
            if r < 0.6 { squad(1) } else if r < 0.85 { wave(4) } else { flyer(random.pick(FieldSprite.flyers)) }
            return
        }
        if r < 0.22 {
            squad(1 + Int(random.upTo(5 * I)))
        } else if r < 0.36 {
            wall(3 + Int(I * 5))
        } else if r < 0.5 {
            wave(5 + Int(I * 6))
        } else if r < 0.64 {
            let x = random.chance(0.5) ? c.x : random.range(W * 0.2, W * 0.8)
            let y = random.chance(0.5) ? c.y : random.range(H * 0.2, H * 0.8)
            spiralIn(x, y, 6 + Int(I * 10), arms: 1 + Int(random.upTo(3 * I)))
        } else if r < 0.78 {
            spiralOut(c.x, c.y, 6 + Int(I * 10), arms: 1 + Int(random.upTo(4 * I)))
        } else if r < 0.88 {
            orbit(random.range(W * 0.2, W * 0.8), random.range(H * 0.2, H * 0.8), 4 + Int(I * 6))
        } else {
            flyer(random.pick(FieldSprite.flyers))
        }
    }

    /// Moves a shape one step; false once it is gone.
    private func updShape(_ m: inout FieldShape, _ dt: Double) -> Bool {
        if m.delay > 0 {
            m.delay -= dt
            return true
        }
        m.t += dt
        m.rot += m.vrot * dt
        let (sx, sy) = aspect
        switch m.p {
        case .line:
            m.x += m.vx * dt
            m.y += m.vy * dt
        case .sine:
            m.x += m.vx * dt
            m.y = m.y0 + sin(m.t * m.f + m.ph) * m.amp
            m.head = m.vx > 0 ? 0 : .pi
        case .spiralIn:
            let k = m.r / m.r0
            m.r -= m.vr * dt * (0.35 + k)
            m.a += m.va * dt * (1 + (1 - k) * 3)
            if m.r <= 1.5 {
                burst(m.cx, m.cy, 3, [m.color])
                return false
            }
            m.x = m.cx + cos(m.a) * m.r * sx
            m.y = m.cy + sin(m.a) * m.r * sy
            m.head = m.a + .pi / 2 * sign(m.va)
        case .spiralOut:
            m.r += m.vr * dt * (1 + m.r / 120)
            m.a += m.va * dt
            if m.r > m.rmax { return false }
            m.x = m.cx + cos(m.a) * m.r * sx
            m.y = m.cy + sin(m.a) * m.r * sy
            m.head = m.a
        case .orbit:
            m.a += m.va * dt
            m.x = m.cx + cos(m.a) * m.r * sx
            m.y = m.cy + sin(m.a) * m.r * sy
            if m.t > m.life {
                let tang = m.a + .pi / 2 * sign(m.va)
                let v = abs(m.va) * m.r * 1.2
                m.p = .line
                m.vx = cos(tang) * v
                m.vy = sin(tang) * v
                m.head = tang
            }
        }
        return m.x > -60 && m.x < W + 60 && m.y > -60 && m.y < H + 60
    }

    private func sign(_ v: Double) -> Double { v > 0 ? 1 : v < 0 ? -1 : 0 }

    private func capped<T>(_ list: inout [T], _ item: T, _ max: Int) {
        list.append(item)
        if list.count > max { list.removeFirst(list.count - max) }
    }

    private func spawnStream(_ color: FieldColor, y: Double? = nil, w: Int = 1) {
        let dir: Double = random.chance(0.85) ? -1 : 1
        let stream = FieldStream(
            x: dir < 0 ? W + random.range(0, 20) : -random.range(0, 20),
            y: y ?? random.range(6, H - 6),
            vx: dir * random.range(120, 240) * (1 + intensity),
            len: random.range(10, 30) * (1 + intensity * 0.6),
            color: color, w: w)
        capped(&streams, stream, FieldTuning.maxStreams)
    }

    private func burst(_ x: Double, _ y: Double, _ n: Int, _ colors: [FieldColor]) {
        for _ in 0..<max(0, n) {
            let a = random.upTo(6.28)
            let sp = random.range(10, 60)
            particles.append(FieldParticle(x: x, y: y, vx: cos(a) * sp, vy: sin(a) * sp, life: 0,
                                           max: random.range(0.4, 1.1), color: random.pick(colors),
                                           sz: random.chance(0.12) ? 2 : 1))
        }
        if particles.count > FieldTuning.maxParticles { particles.removeFirst(particles.count - FieldTuning.maxParticles) }
    }

    private func firework() {
        capped(&rockets, FieldRocket(x: random.range(W * 0.15, W * 0.85), y: H + 2, vy: -random.range(110, 150),
                                     ty: random.range(20, H * 0.45), color: random.pick([.white, .red, .pink])),
               FieldTuning.maxRockets)
    }

    private func ring(_ x: Double, _ y: Double, _ color: FieldColor, _ vr: Double = 90) {
        capped(&rings, FieldRing(x: x, y: y, r: 1, vr: vr, life: 1, color: color), FieldTuning.maxRings)
    }

    private func packet(_ x0: Double, _ y0: Double, _ x1: Double, _ y1: Double, _ color: FieldColor) {
        capped(&packets, FieldPacket(x0: x0, y0: y0, x1: x1, y1: y1, p: 0,
                                     sp: random.range(1.2, 2.2) * (1 + intensity), color: color),
               FieldTuning.maxPackets)
    }

    private func initStars() {
        stars = (0..<160).map { _ in FieldStar(x: random.range(-1, 1), y: random.range(-1, 1), z: random.range(0.05, 1)) }
    }

    // MARK: Nodes

    private func ensureNode(origin: String, source: String, now: Double) -> String {
        let key = fieldNodeKey(origin: origin, source: source)
        if nodes[key] == nil {
            let c = core
            nodes[key] = FieldNode(source: source, origin: origin, a: random.upTo(6.28), x: c.x, y: c.y, last: 0, born: now)
            nodeOrder.append(key)
            ring(c.x, c.y, .white, 60)
        }
        return key
    }

    private func layoutNodes(_ dt: Double, now: Double) {
        let c = core
        let R = min(W * 0.32, H * 0.3)
        let I = intensity
        orbitPhase += dt * (0.12 + 4.2 * pow(I, 1.6)) // rad/s: lazy drift to fast whirl
        breathPhase += dt * .pi * (bpm / 60) * (I > 0.6 ? 1 : 0.5) // one in/out per 2 beats, per beat when busy
        let amp = 0.06 + 0.42 * pow(I, 1.3) // in/out depth grows with chaos
        let count = Double(nodeOrder.count)
        for (i, key) in nodeOrder.enumerated() {
            guard var n = nodes[key] else { continue }
            let ta = Double(i) / count * .pi * 2 + orbitPhase
            let diff = (ta - n.a + .pi * 3).truncatingRemainder(dividingBy: .pi * 2) - .pi
            n.a += diff * min(1, dt * 6)
            n.grow = min(1, n.grow + dt * 1.5)
            // Alternate nodes breathe in opposite phase, a star pattern; kicks punch outward.
            let breath = 1 + amp * sin(breathPhase + (i % 2 == 1 ? .pi : 0) + Double(i) * 0.4) + corePulse * 0.18 * I
            let r = R * n.grow * max(0.25, breath)
            n.x = c.x + cos(n.a) * r * 1.35
            n.y = c.y + sin(n.a) * r * 0.85
            n.heat *= exp(-dt * 1.2)
            nodes[key] = n
        }
        for key in nodeOrder {
            guard let n = nodes[key] else { continue }
            if now - n.last > FieldTuning.nodeIdleExpiry && now - n.born > FieldTuning.nodeMinAge {
                spiralOut(n.x, n.y, 6, color: .gray)
                nodes[key] = nil
            }
        }
        nodeOrder.removeAll { nodes[$0] == nil }
    }

    // MARK: Events

    /// `now` is the page's clock in seconds, the same one `frame` gets.
    public func push(_ ev: ActivityEvent, now: Double) {
        wallNow = now
        let type = FieldEventType(wire: ev.type)
        let src = ev.source.isEmpty ? "agent" : ev.source
        activity += type.weight
        eventTimes.append(now)
        eventTimes.removeAll { now - $0 >= FieldTuning.eventRateWindow }
        pendingSfx.append(type)
        let key = ensureNode(origin: ev.origin, source: src, now: now)
        nodes[key]!.heat = min(1, nodes[key]!.heat + 0.25)
        nodes[key]!.count += 1
        nodes[key]!.last = now
        let n = nodes[key]!
        let c = core
        switch type {
        case .read:
            squad(1, kind: .geom(.bit), color: .gray)
            packet(c.x, c.y, n.x, n.y, .gray)
        case .edit:
            squad(3, kind: .geom(.diamond), color: .red)
            spawnStream(.red, w: 2)
            packet(n.x, n.y, c.x, c.y, .red)
        case .bash:
            squad(2, kind: .geom(.cross), color: .white, gap: 0.05)
            spawnStream(.white)
            packet(n.x, n.y, c.x, c.y, .white)
        case .search:
            wave(6)
        case .tool:
            squad(1, kind: .geom(random.pick([.tri, .chevron, .hex])), color: .blush)
            packet(n.x, n.y, c.x, c.y, .blush)
        case .spawn:
            spiralIn(n.x, n.y, 8, r0: hypot(W, H) * 0.4, kind: .geom(.square), color: .white)
            flyer(FieldSprite.node(origin: ev.origin))
            ring(n.x, n.y, .red, 80)
        case .subagentDone:
            spiralOut(n.x, n.y, 10, kind: .geom(.diamond), color: .white, arms: 2)
            burst(n.x, n.y, 16, [.white, .red])
        case .done:
            spiralOut(c.x, c.y, 18, kind: .geom(random.pick([.square, .hex, .tri])), arms: 3)
            firework()
            if intensity > 0.6 { firework() }
            ring(c.x, c.y, .white, 140)
        case .error:
            flash = 0.5
            flashColor = .red
            shake = max(shake, 6)
            glitchFrames = 8
            radial(n.x, n.y, 10, kind: .geom(.tri), color: .red, v: 110)
        case .prompt:
            flyer(.term)
            spiralIn(c.x, c.y, 12, kind: .geom(.chevron), color: .white, arms: 3)
            ring(c.x, c.y, .white, 120)
            for k in nodeOrder { if let m = nodes[k] { packet(c.x, c.y, m.x, m.y, .white) } }
        case .notify:
            flyer(.spark)
            orbit(c.x, c.y, 5)
        }
        let tone: FieldLogTone = type == .error ? .error : [.done, .spawn, .prompt].contains(type) ? .bright : .dim
        let name = type.rawValue.padding(toLength: max(13, type.rawValue.count), withPad: " ", startingAt: 0)
        logLines.insert(FieldLogLine(text: "\(name) \(ev.origin)/\(src)\(ev.label.isEmpty ? "" : "  \(ev.label)")", tone: tone), at: 0)
        if logLines.count > 7 { logLines.removeLast(logLines.count - 7) }
    }

    static let demoAgents: [(origin: String, source: String)] = [
        ("claude", "orchestrator"), ("yarvis", "researcher"), ("claude", "enricher"),
        ("yarvis", "router"), ("claude", "coder"), ("yarvis", "reviewer"),
    ]

    private func demoTick(_ dt: Double, now: Double) {
        demoT += dt
        let w = 0.5 + 0.5 * sin(demoT / 22)
        let rate = 0.25 + 7 * w * w * w
        var k = rate * dt
        while k > 0 {
            if random.next() < min(1, k) {
                let r = random.next()
                let type: FieldEventType =
                    r < 0.28 ? .read : r < 0.46 ? .edit : r < 0.6 ? .bash : r < 0.7 ? .search : r < 0.8 ? .tool
                    : r < 0.86 ? .spawn : r < 0.91 ? .subagentDone : r < 0.94 ? .done : r < 0.97 ? .error
                    : r < 0.985 ? .prompt : .notify
                let agent = random.pick(Array(Self.demoAgents.prefix(2 + Int(w * 4))))
                push(ActivityEvent(origin: agent.origin, type: type.rawValue, source: agent.source), now: now)
            }
            k -= 1
        }
    }

    // MARK: Frame

    /// Advances and draws one frame. `now` is in seconds on any steady clock.
    public func frame(now: Double) {
        let dt = min(0.05, max(0, now - (lastFrame ?? now)))
        lastFrame = now
        wallNow = now
        if demo { demoTick(dt, now: now) }
        activity *= exp(-dt * M_LN2 / FieldTuning.halfLife)
        target = manual ? manualValue : 1 - exp(-activity / FieldTuning.saturation)
        intensity += (target - intensity) * min(1, dt * 1.2)
        let bt = 100 + 95 * intensity
        bpm += (bt - bpm) * min(1, dt * 0.8)

        draw(now: now, dt: dt)

        hudT += dt
        if hudT > 0.1 || hud.stats.isEmpty {
            hudT = 0
            updateHud(now: now)
        }
    }

    private func draw(now: Double, dt: Double) {
        let I = intensity
        let c = core

        // beat sync
        let t = clock
        while let b = beatQ.first, b.t <= t {
            beatQ.removeFirst()
            switch b.k {
            case .kick:
                corePulse = 1
                warp = max(warp, 0.6 + I * 1.5)
                shake = max(shake, 0.4 + I * 2.2)
                flash = max(flash, 0.03 + 0.1 * I)
                flashColor = .white
            case .snare:
                ring(c.x, c.y, .red, 100 + I * 80)
                if I > 0.5 {
                    radial(c.x, c.y, 6 + Int(I * 8), kind: .geom(random.pick(FieldGeom.weighted)), color: random.pick([.white, .red]))
                }
            case .roll:
                ring(c.x, c.y, .red, 60)
            case .wub(let len):
                if I > 0.5 && random.chance(0.7) { squad(min(8, len), gap: 0.06) }
            case .lead(let n):
                if I > 0.72 { spawnStream(.red, y: H * 0.85 - Double((n - 60) % 24) * 5) }
            case .bar:
                if I > 0.35 { ambientSpawn() }
            case .drop:
                flash = 0.45
                flashColor = .white
                shake = 6
                warp = 4
                spiralOut(c.x, c.y, 24, kind: .geom(.square), color: .white, arms: 6)
                spiralOut(c.x, c.y, 12, kind: .geom(.tri), color: .red, arms: 4)
                ring(c.x, c.y, .white, 200)
            }
        }
        // ambient shapes
        spawnAcc += dt * (0.5 + 5 * pow(I, 1.4))
        while spawnAcc > 1 {
            spawnAcc -= 1
            ambientSpawn()
        }
        if random.next() < dt * (0.8 + I * 7) { spawnStream(random.pick([.red, .white, .gray])) }

        // Trails: each frame paints a translucent dark wash over the last.
        if shake > 0.1 {
            canvas.offset = (Int(random.range(-shake, shake).rounded()), Int(random.range(-shake, shake).rounded()))
        }
        shake *= exp(-dt * 9)
        canvas.alpha = 0.55 - 0.17 * I
        canvas.fill(-10, -10, canvas.width + 20, canvas.height + 20, FieldColor(0x040002))
        canvas.alpha = 1

        // starfield warp (outward, flips inward every 8 bars at high intensity)
        warp *= exp(-dt * 3)
        let zs = (0.06 + 0.7 * I + warp * 0.3) * dt * warpDir
        for i in stars.indices {
            var s = stars[i]
            let ox = c.x + s.x / s.z * W * 0.5
            let oy = c.y + s.y / s.z * H * 0.5
            s.z -= zs
            if s.z < 0.03 || s.z > 1.05 {
                s.x = random.range(-1, 1)
                s.y = random.range(-1, 1)
                s.z = warpDir > 0 ? random.range(0.8, 1) : random.range(0.05, 0.2)
                stars[i] = s
                continue
            }
            let nx = c.x + s.x / s.z * W * 0.5
            let ny = c.y + s.y / s.z * H * 0.5
            if nx < 0 || nx > W || ny < 0 || ny > H {
                s.z = warpDir > 0 ? random.range(0.8, 1) : random.range(0.05, 0.2)
                s.x = random.range(-1, 1)
                s.y = random.range(-1, 1)
                stars[i] = s
                continue
            }
            stars[i] = s
            let b = 1 - s.z
            let color = b > 0.8 ? FieldColor.white : b > 0.5 ? FieldColor(0x6a6a6a) : FieldColor(0x2e1014)
            if abs(zs) > 0.012 { line(ox, oy, nx, ny, color) } else { canvas.px(nx, ny, color) }
        }

        // core and node graph
        layoutNodes(dt, now: now)
        coreSpin += dt * (0.4 + I * 4)
        corePulse *= exp(-dt * 6)
        let ph = Int(floor(now * 1000 / 120))
        for key in nodeOrder {
            guard let n = nodes[key] else { continue }
            let steps = max(4, Int(hypot(n.x - c.x, n.y - c.y) / 4))
            let color = n.heat > 0.5 ? FieldColor.red : FieldColor(0x3a0c12)
            for i in 0..<steps where (i + ph) % 2 == 0 {
                let f = Double(i) / Double(steps)
                canvas.px(c.x + (n.x - c.x) * f, c.y + (n.y - c.y) * f, color)
            }
        }
        let cr = 6 + corePulse * 4 + I * 3
        for i in 0..<8 {
            let a = coreSpin + Double(i) * .pi / 4
            let r2 = cr + 3 + corePulse * 3
            canvas.px(c.x + cos(a) * r2, c.y + sin(a) * r2, .white)
        }
        var a = 0.0
        while a < 6.28 {
            canvas.px(c.x + cos(a) * cr, c.y + sin(a) * cr, .red)
            a += .pi / (10 + cr)
        }
        drawSprite(.node, c.x, c.y, x: .red, r: .dred, w: .white)
        for key in nodeOrder {
            guard let n = nodes[key] else { continue }
            drawSprite(FieldSprite.node(origin: n.origin), n.x, n.y, x: n.heat > 0.4 ? .white : .gray, r: .red, y: .red)
            canvas.fill(Int(n.x - 4), Int(n.y + 6), Int((9 * n.heat).rounded()), 1, .red)
        }
        var arrived: [FieldPacket] = []
        packets = packets.compactMap { p in
            var p = p
            p.p += p.sp * dt
            let f = min(1, p.p)
            for k in 0..<4 {
                let ff = max(0, f - Double(k) * 0.03)
                canvas.alpha = 1 - Double(k) * 0.25
                canvas.px(p.x0 + (p.x1 - p.x0) * ff, p.y0 + (p.y1 - p.y0) * ff, p.color)
            }
            canvas.alpha = 1
            if p.p >= 1 {
                arrived.append(p)
                return nil
            }
            return p
        }
        for p in arrived { burst(p.x1, p.y1, 3, [p.color]) }

        // streams
        streams = streams.compactMap { s in
            var s = s
            s.x += s.vx * dt
            let dir = sign(s.vx)
            var i = 0.0
            while i < s.len {
                canvas.alpha = 1 - i / s.len
                canvas.fillRect(s.x - dir * i, s.y, 2, Double(s.w), i < 2 ? .white : s.color)
                i += 2
            }
            canvas.alpha = 1
            return s.x > -80 && s.x < W + 80 ? s : nil
        }

        // shapes
        var kept: [FieldShape] = []
        kept.reserveCapacity(shapes.count)
        for var m in shapes where updShape(&m, dt) {
            if m.delay <= 0 { drawShape(m) }
            kept.append(m)
        }
        shapes = kept

        // rockets and particles (only from completions)
        var exploded: [FieldRocket] = []
        rockets = rockets.compactMap { r in
            var r = r
            r.y += r.vy * dt
            canvas.fill(Int(r.x), Int(r.y), 1, 2, r.color)
            if r.y <= r.ty {
                exploded.append(r)
                return nil
            }
            return r
        }
        for r in exploded {
            burst(r.x, r.y, Int(28 + I * 24), [r.color, .white])
            ring(r.x, r.y, r.color, 50)
        }
        particles = particles.compactMap { p in
            var p = p
            p.life += dt
            p.vy += 25 * dt
            p.x += p.vx * dt
            p.y += p.vy * dt
            let k = 1 - p.life / p.max
            if k <= 0 { return nil }
            canvas.alpha = k < 0.3 ? (random.chance(0.5) ? k * 2 : 0) : 1
            canvas.fill(Int(p.x), Int(p.y), p.sz, p.sz, p.color)
            return p
        }
        canvas.alpha = 1
        rings = rings.compactMap { r in
            var r = r
            r.r += r.vr * dt
            r.life -= dt * 1.3
            if r.life <= 0 { return nil }
            canvas.alpha = r.life
            let st = .pi / max(8, r.r * 1.2)
            var a = 0.0
            while a < 6.28 {
                canvas.px(r.x + cos(a) * r.r, r.y + sin(a) * r.r, r.color)
                a += st
            }
            canvas.alpha = 1
            return r
        }

        // Photosensitivity: a full-screen flash on every kick (kicks start above 0.2
        // intensity, alpha 0.03 + 0.1 * I), on every error (0.5, red, at any intensity)
        // and on the climax drop (0.45, when intensity crosses 0.55). Off for reduced motion.
        if flash > 0.01 && !reducedMotion {
            canvas.alpha = flash
            canvas.fill(-10, -10, canvas.width + 20, canvas.height + 20, flashColor)
            canvas.alpha = 1
        }
        flash *= exp(-dt * 10)
        canvas.offset = (0, 0)

        // Glitch post-process: random above 0.65 intensity, and 8 frames on every error.
        // Above 0.92, each glitch frame has a 3% chance to invert the whole frame.
        // Reduced motion keeps only the red scanline.
        if I > 0.65 && random.next() < (I - 0.65) * 1.1 { glitchFrames = max(glitchFrames, 2) }
        if glitchFrames > 0 {
            glitchFrames -= 1
            let slices = 2 + Int(I * 6)
            if !reducedMotion {
                for _ in 0..<slices {
                    let y = Int(random.upTo(H))
                    let h = Int(random.range(2, 14))
                    let dx = Int(random.range(-20, 20))
                    canvas.shiftRows(y: y, h: h, dx: dx)
                }
            }
            canvas.alpha = 0.5
            canvas.fill(0, Int(random.upTo(H)), canvas.width, 1, .red)
            canvas.alpha = 1
            if I > 0.92 && random.chance(0.03) && !reducedMotion { canvas.invert() }
        }
    }

    private func line(_ x0: Double, _ y0: Double, _ x1: Double, _ y1: Double, _ color: FieldColor) {
        let n = Int(max(abs(x1 - x0), abs(y1 - y0)))
        guard n < 4096 else { return }
        for i in 0...n {
            let f = n > 0 ? Double(i) / Double(n) : 0
            canvas.px(x0 + (x1 - x0) * f, y0 + (y1 - y0) * f, color)
        }
    }

    private func poly(_ x: Double, _ y: Double, _ r: Double, _ k: Int, _ rot: Double, _ color: FieldColor) {
        var last = (0.0, 0.0)
        for i in 0...k {
            let a = rot + Double(i) / Double(k) * .pi * 2
            let p = (x + cos(a) * r, y + sin(a) * r)
            if i > 0 { line(last.0, last.1, p.0, p.1, color) }
            last = p
        }
    }

    private func drawSprite(_ sprite: FieldSprite, _ x0: Double, _ y0: Double, x: FieldColor,
                            r: FieldColor? = nil, w: FieldColor? = nil, y: FieldColor? = nil, scale: Int = 1) {
        let rows = sprite.rows
        let width = rows[0].count * scale
        let height = rows.count * scale
        let left = Int((x0 - Double(width) / 2).rounded())
        let top = Int((y0 - Double(height) / 2).rounded())
        for (ri, row) in rows.enumerated() {
            for (ci, ch) in row.enumerated() where ch != "." {
                let color: FieldColor
                switch ch {
                case "R": color = r ?? x
                case "W": color = w ?? x
                case "Y": color = y ?? x
                default: color = x
                }
                canvas.fill(left + ci * scale, top + ri * scale, scale, scale, color)
            }
        }
    }

    private func drawShape(_ m: FieldShape) {
        let s = m.size, x = m.x, y = m.y, r = m.rot, c = m.color
        switch m.kind {
        case .geom(.square): poly(x, y, s, 4, r, c)
        case .geom(.tri): poly(x, y, s, 3, r, c)
        case .geom(.diamond):
            poly(x, y, s, 4, .pi / 4 + r * 0.2, c)
            canvas.px(x, y, c)
        case .geom(.hex): poly(x, y, s, 6, r, c)
        case .geom(.circle):
            var a = 0.0
            while a < 6.28 {
                canvas.px(x + cos(a) * s, y + sin(a) * s, c)
                a += 1 / s
            }
        case .geom(.cross):
            line(x - s, y, x + s, y, c)
            line(x, y - s, x, y + s, c)
        case .geom(.bit):
            let side = Int(max(1, s * 0.66))
            canvas.fill(Int(x - s / 3), Int(y - s / 3), side, side, c)
        case .geom(.chevron):
            let co = cos(m.head), sn = sin(m.head)
            line(x + co * s, y + sn * s, x - co * s - sn * s, y - sn * s + co * s, c)
            line(x + co * s, y + sn * s, x - co * s + sn * s, y - sn * s - co * s, c)
        case .sprite(let sprite):
            drawSprite(sprite, x, y, x: c, r: .red, w: .white, y: .red, scale: m.size > 4 ? 2 : 1)
        }
    }

    // MARK: HUD

    /// The feed the HUD names: what the field is listening to.
    public var mode: String {
        let feed = live ? (demo ? "LIVE+DEMO" : "LIVE") : demo ? "DEMO" : "WAITING"
        return manual ? "MANUAL" : feed
    }

    public var section: String {
        intensity < 0.2 ? "IDLE" : intensity < 0.55 ? "BUILD" : intensity < 0.85 ? "RUSH" : "OVERDRIVE"
    }

    private func updateHud(now: Double) {
        eventTimes.removeAll { now - $0 >= FieldTuning.eventRateWindow }
        let percent = String(Int((intensity * 100).rounded()))
        let padded = String(repeating: " ", count: max(0, 3 - percent.count)) + percent
        let stats = "\(mode)  \(section)  \(Int(bpm.rounded())) BPM  \(padded)%\n"
            + "\(eventTimes.count) EVT/MIN  \(nodes.count) AGENTS\(muted ? "  [MUTED]" : "")"
        let rows = nodeOrder.compactMap { nodes[$0] }
            .sorted { $0.last > $1.last }
            .prefix(8)
            .map { n in
                FieldHudNode(id: fieldNodeKey(origin: n.origin, source: n.source), origin: n.origin, source: n.source,
                             hot: n.heat > 0.4, barWidth: (4 + n.heat * 40).rounded())
            }
        hud = FieldHud(meterLit: Int((intensity * 20).rounded()), stats: stats, nodes: Array(rows), log: logLines)
    }
}
