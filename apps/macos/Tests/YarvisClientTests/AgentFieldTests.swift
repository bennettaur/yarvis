import Foundation
import Testing
@testable import YarvisClient

@Suite struct ActivityStreamTests {
    @Test func framesDecode() throws {
        let event = try ActivityStreamEvent.decode(json(
            #"{"type":"event","event":{"origin":"claude","type":"edit","source":"ws:abcd","label":"App.tsx"}}"#))
        #expect(event == .event(ActivityEvent(origin: "claude", type: "edit", source: "ws:abcd", label: "App.tsx")))
        #expect(try ActivityStreamEvent.decode(json(#"{"type":"ping"}"#)) == .ping)
        #expect(try ActivityStreamEvent.decode(json(#"{"type":"later"}"#)) == .ping)
    }

    @Test func anEventWithoutSourceOrLabelStillDecodes() throws {
        let event = try ActivityStreamEvent.decode(json(#"{"type":"event","event":{"origin":"yarvis","type":"done"}}"#))
        #expect(event == .event(ActivityEvent(origin: "yarvis", type: "done", source: "", label: "")))
        #expect(try ActivityStreamEvent.decode(json(#"{"type":"event"}"#)) == .ping)
    }

    @Test func theStreamReadsTheSidecarRoute() async throws {
        let body = """
        data: {"type":"ping"}

        data: {"type":"event","event":{"origin":"yarvis","type":"done","source":"chat","label":""}}


        """
        let (session, id) = StubProtocol.session { _, _ in (200, json(body)) }
        let client = YarvisClient(baseURL: base, token: "t", session: session)
        var frames: [ActivityStreamEvent] = []
        for try await frame in try client.activityStream() { frames.append(frame) }
        #expect(frames == [.ping, .event(ActivityEvent(origin: "yarvis", type: "done", source: "chat"))])
        #expect(StubProtocol.recorded(id).first?.0.url?.path == "/api/sidecar/api/activity/stream")
    }
}

@Suite struct AgentFieldTests {
    private func field() -> AgentField { AgentField(width: 320, random: FieldRandom(seed: 1)) }

    @Test func unknownTypesCountAsAToolCall() {
        #expect(FieldEventType(wire: "edit") == .edit)
        #expect(FieldEventType(wire: "subagent_done") == .subagentDone)
        #expect(FieldEventType(wire: "constructor") == .tool)
        #expect(fieldNodeKey(origin: "claude", source: "x") != fieldNodeKey(origin: "yarvis", source: "x"))
    }

    @Test func everyTypeKeepsItsWireNameAndTheWebsWeight() {
        let web: [String: Double] = [
            "prompt": 2, "tool": 1, "read": 0.6, "edit": 1.5, "bash": 1.2, "search": 1,
            "spawn": 3, "subagent_done": 2, "done": 2.5, "error": 4, "notify": 1,
        ]
        #expect(FieldEventType.allCases.count == web.count)
        for type in FieldEventType.allCases {
            #expect(FieldEventType(wire: type.rawValue) == type)
            #expect(web[type.rawValue] == type.weight)
        }
    }

    @Test func motifsMatchTheWebSeed() {
        var r = Mulberry32(7)
        #expect(abs(r.next() - 0.011704753153026104) < 1e-12)
        #expect(abs(r.next() - 0.06195825757458806) < 1e-12)
        #expect(abs(r.next() - 0.97690763277933) < 1e-12)
    }

    @Test func demoPlaysOnlyUntilTheFeedFirstOpens() {
        let f = field()
        f.setLive(false)
        #expect(f.demo && f.mode == "DEMO")
        f.setLive(true)
        #expect(!f.demo && f.mode == "LIVE")
        // The user's D survives the pings that follow.
        f.demo = true
        f.setLive(true)
        #expect(f.mode == "LIVE+DEMO")
        f.demo = false
        f.setLive(false)
        #expect(!f.demo && f.mode == "WAITING")
    }

    @Test func theFirstKeyStartsAudioAndEscapeDoesNot() {
        let f = field()
        #expect(f.key("escape", now: 0) == .ignored)
        #expect(f.key("s", now: 0) == .startAudio)
        #expect(!f.muted)
        f.start()
        #expect(f.key("s", now: 0) == .toggleMute && f.muted)
        #expect(f.key("f", now: 0) == .toggleFullscreen)
        #expect(f.key("a", now: 0) == .handled && f.manual)
        #expect(f.key("h", now: 0) == .handled && f.hudHidden)
        #expect(f.key("x", now: 0) == .ignored)
    }

    @Test func numberKeysFireTestEvents() {
        let f = field()
        f.start()
        #expect(f.key("8", now: 0) == .handled)
        f.frame(now: 0)
        #expect(f.hud.log.first == FieldLogLine(text: "error         claude/manual  test", tone: .error))
        #expect(f.hud.nodes.map(\.id) == ["claude:manual"])
    }

    @Test func eventsMakeNodesAndRaiseIntensity() {
        let f = field()
        f.setLive(true)
        for i in 0..<20 {
            f.push(ActivityEvent(origin: "claude", type: "edit", source: "coder", label: "App.tsx"), now: Double(i) * 0.05)
            f.push(ActivityEvent(origin: "yarvis", type: "done", source: "coder"), now: Double(i) * 0.05)
        }
        var t = 1.0
        while t < 4 {
            f.frame(now: t)
            t += 0.02
        }
        #expect(f.intensity > 0.5)
        #expect(f.hud.nodes.count == 2)
        #expect(f.hud.stats.hasPrefix("LIVE  "))
        #expect(f.hud.stats.contains("40 EVT/MIN  2 AGENTS"))
        #expect(f.hud.log.count == 7)
        #expect(f.hud.log.contains { $0.text == "edit          claude/coder  App.tsx" && $0.tone == .dim })
        #expect(f.hud.log.first?.tone == .bright)
        #expect(f.hud.meterLit == Int((f.intensity * 20).rounded()))
    }

    @Test func manualIntensityFollowsTheSlider() {
        let f = field()
        f.manual = true
        f.manualValue = 1
        var t = 0.0
        while t < 10 {
            f.frame(now: t)
            t += 0.05
        }
        #expect(f.intensity > 0.99)
        #expect(f.hud.stats.hasPrefix("MANUAL  OVERDRIVE"))
    }

    @Test func idleNodesExpireButNewOnesStay() {
        let f = field()
        f.push(ActivityEvent(origin: "claude", type: "read", source: "old"), now: 0)
        f.frame(now: 0)
        f.push(ActivityEvent(origin: "claude", type: "read", source: "new"), now: 89)
        f.frame(now: 89)
        // The HUD refreshes every 0.1 s.
        for t in [91, 91.05, 91.1] { f.frame(now: t) }
        #expect(f.hud.nodes.map(\.source) == ["new"])
        #expect(f.hud.stats.contains("1 AGENTS"))
    }

    @Test func aQuietFieldPlaysOnlyThePad() {
        let f = field()
        let synth = ChipSynth(sampleRate: 8000)
        f.synth = synth
        f.sched(now: 0)
        // One step is due: the pad's three voices, and nothing else at zero intensity.
        #expect(synth.voiceCount == 3)
    }

    @Test func eventsQueueTheirSoundForTheNextStep() {
        let f = field()
        let synth = ChipSynth(sampleRate: 8000)
        f.synth = synth
        f.push(ActivityEvent(origin: "claude", type: "error", source: "x"), now: 0)
        f.sched(now: 0)
        #expect(synth.voiceCount == 5)
    }

    @Test func drawingLeavesPixelsOnTheBuffer() {
        let f = field()
        f.push(ActivityEvent(origin: "claude", type: "spawn", source: "x"), now: 0)
        for i in 0..<30 { f.frame(now: Double(i) / 60) }
        let c = f.canvas
        var lit = 0
        for y in 0..<c.height { for x in 0..<c.width where c.pixel(x, y) != FieldColor(0) { lit += 1 } }
        #expect(lit > 50)
        #expect(c.width == 320 && c.height == 180)
        f.resize(width: 1600, height: 900)
        #expect(f.canvas.width == 320)
        f.resize(width: 1800, height: 900)
        #expect(f.canvas.width == 360)
    }
}

@Suite struct FieldCanvasTests {
    @Test func fillsBlendsShiftsAndInverts() {
        var c = FieldCanvas(width: 4, height: 2)
        c.fill(-1, 0, 2, 1, FieldColor(0xff0000))
        #expect(c.pixel(0, 0) == FieldColor(0xff0000))
        #expect(c.pixel(1, 0) == FieldColor(0))
        c.alpha = 0.5
        c.fill(0, 0, 1, 1, FieldColor(0x0000ff))
        #expect(c.pixel(0, 0) == FieldColor(0x800080))
        c.alpha = 1
        c.shiftRows(y: 0, h: 1, dx: 2)
        #expect(c.pixel(2, 0) == FieldColor(0x800080))
        #expect(c.pixel(0, 0) == FieldColor(0x800080)) // what didn't move stays put
        c.invert()
        #expect(c.pixel(3, 1) == FieldColor(0xffffff))
    }
}

@Suite struct ChipSynthTests {
    @Test func aToneSoundsAndEnds() {
        let synth = ChipSynth(sampleRate: 8000)
        synth.schedule(.tone(start: 0, midi: 69, dur: 0.1, wave: .p50, vol: 0.5, slide: 0, detune: 0,
                             attack: 0.004, hold: false, pad: false))
        var out = [Float](repeating: 0, count: 800)
        out.withUnsafeMutableBufferPointer { synth.render(into: $0.baseAddress!, count: 800) }
        #expect(out.prefix(400).contains { abs($0) > 0.1 })
        #expect(synth.voiceCount == 1)
        out.withUnsafeMutableBufferPointer { synth.render(into: $0.baseAddress!, count: 800) }
        #expect(synth.voiceCount == 0)
        #expect(abs(synth.time - 0.2) < 1e-9)
    }

    @Test func mutingFadesToSilence() {
        let synth = ChipSynth(sampleRate: 8000)
        synth.setMuted(true)
        synth.schedule(.noise(start: 0, dur: 2, vol: 0.5, highpass: 100, lowpass: 0))
        var out = [Float](repeating: 0, count: 8000)
        out.withUnsafeMutableBufferPointer { synth.render(into: $0.baseAddress!, count: 8000) }
        #expect(out.suffix(100).allSatisfy { abs($0) < 0.001 })
    }

    @Test func envelopesFollowTheWebRamps() {
        #expect(ChipSynth.envelope(0.05, dur: 0.1, vol: 0.5, attack: 0.01, hold: true) == 0.5)
        #expect(ChipSynth.envelope(0.1, dur: 0.1, vol: 0.5, attack: 0.01, hold: true) == 0)
        let mid = ChipSynth.envelope(0.055, dur: 0.1, vol: 0.5, attack: 0.01, hold: false)
        #expect(mid > 0.0001 && mid < 0.05)
        #expect(ChipSynth.envelope(0.002, dur: 0.1, vol: 0.5, attack: 0.004, hold: false) > 0.2)
    }
}
