import SwiftUI
import YarvisClient

/// AGENT//FIELD: a chiptune visualizer of agent activity, filling the page.
struct AgentFieldView: View {
    let model: AgentFieldModel
    @FocusState private var focused: Bool

    var body: some View {
        // Beside the field rather than in it, so keys typed in a prompt never reach the field's.
        ZStack {
            field
            FieldPromptsView { focused = true }
        }
        .font(.system(size: 12, design: .monospaced))
        .foregroundStyle(.white)
        .onAppear {
            model.open()
            focused = true
        }
        .onDisappear { model.close() }
    }

    private var field: some View {
        GeometryReader { geo in
            ZStack {
                Color.black
                FieldPicture(model: model)
                ScanLines()
                EllipticalGradient(stops: [.init(color: .clear, location: 0.55),
                                           .init(color: .black.opacity(0.75), location: 1)])
                    .allowsHitTesting(false)
                if !model.hudHidden { FieldHudView(hud: model.hud) }
                if model.manual { manualSlider }
                if !model.started { startOverlay }
            }
            .onAppear { model.resize(geo.size) }
            .onChange(of: geo.size) { model.resize(geo.size) }
        }
        // Focusable so the page's keys work right after its page is picked.
        .focusable()
        .focusEffectDisabled()
        .focused($focused)
        .onKeyPress(phases: .down) { press in
            // Cmd/Ctrl-digit switches pages, so a held modifier is never the field's.
            guard press.modifiers.isDisjoint(with: [.command, .control, .option, .shift]) else { return .ignored }
            // Tab moves to a prompt, so it doesn't start the audio.
            guard press.key != .tab else { return .ignored }
            let key = press.key == .escape ? "escape" : press.characters
            return model.key(key) ? .handled : .ignored
        }
    }

    private var manualSlider: some View {
        VStack {
            Spacer()
            HStack(spacing: 8) {
                Spacer()
                Text("intensity")
                Slider(value: Binding(get: { model.slider }, set: { model.slider = $0 }), in: 0...100)
                    .frame(width: 180)
                    .tint(Color(fieldHex: 0xff2a3a))
            }
            .font(.system(size: 11, design: .monospaced))
            .textCase(.uppercase)
            .foregroundStyle(Color(fieldHex: 0xff8a94))
            .padding(.trailing, 16)
            .padding(.bottom, 96)
        }
    }

    private var startOverlay: some View {
        Button {
            model.start()
            focused = true
        } label: {
            ZStack {
                Color.black.opacity(0.72)
                VStack(spacing: 14) {
                    Blinking {
                        Text("> jack in_")
                            .font(.system(size: 26, weight: .bold, design: .monospaced))
                            .fieldGlow()
                    }
                    Text("click or press any key to start audio")
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(Color(fieldHex: 0x8a8a8a))
                }
                .textCase(.uppercase)
                .tracking(2.6)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }
}

/// The field's pixel buffer, scaled up without smoothing. Its own view, so a
/// new frame redraws only the picture.
private struct FieldPicture: View {
    let model: AgentFieldModel

    var body: some View {
        if let frame = model.frame {
            Image(decorative: frame, scale: 1)
                .resizable()
                .interpolation(.none)
                .allowsHitTesting(false)
        }
    }
}

private struct FieldHudView: View {
    let hud: FieldHud

    var body: some View {
        ZStack {
            VStack(alignment: .leading, spacing: 0) {
                Text("AGENT//FIELD")
                    .font(.system(size: 18, weight: .bold, design: .monospaced))
                    .fieldGlow()
                HStack(spacing: 2) {
                    ForEach(0..<20, id: \.self) { i in
                        let on = i < hud.meterLit
                        let hot = on && i >= 16
                        Rectangle()
                            .fill(hot ? Color.white : on ? Color(fieldHex: 0xff2a3a) : Color(fieldHex: 0x2a0a0e))
                            .frame(width: 9, height: 12)
                            .shadow(color: hot ? .white : on ? Color(fieldHex: 0xff2a3a) : .clear, radius: hot ? 4 : 3)
                    }
                }
                .padding(.top, 8)
                Text(hud.stats)
                    .font(.system(size: 11, design: .monospaced))
                    .foregroundStyle(Color(fieldHex: 0xff8a94))
                    .padding(.top, 6)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
            .padding(.top, 14)
            .padding(.leading, 16)

            VStack(alignment: .trailing, spacing: 2) {
                ForEach(hud.nodes) { node in
                    HStack(spacing: 0) {
                        Text("\(node.origin)/").opacity(0.6)
                        Text(node.source)
                        Rectangle()
                            .fill(Color(fieldHex: 0xff2a3a))
                            .frame(width: node.barWidth, height: 6)
                            .shadow(color: Color(fieldHex: 0xff2a3a), radius: 2)
                            .padding(.leading, 6)
                    }
                    .foregroundStyle(node.hot ? Color.white : Color(fieldHex: 0x8a8a8a))
                    .modifier(GlowIf(on: node.hot))
                }
            }
            .font(.system(size: 11, design: .monospaced))
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topTrailing)
            .padding(.top, 14)
            .padding(.trailing, 16)

            GeometryReader { geo in
                VStack(alignment: .leading, spacing: 2) {
                    ForEach(Array(hud.log.enumerated()), id: \.offset) { _, line in
                        Text("> \(line.text)")
                            .lineLimit(1)
                            .truncationMode(.tail)
                            .foregroundStyle(line.tone == .error ? Color(fieldHex: 0xff3344)
                                : line.tone == .bright ? .white : Color(fieldHex: 0x8a8a8a))
                    }
                }
                .font(.system(size: 11, design: .monospaced))
                .frame(maxWidth: geo.size.width * 0.6, alignment: .leading)
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottomLeading)
            }
            .padding(.bottom, 14)
            .padding(.leading, 16)

            VStack(alignment: .trailing, spacing: 2) {
                Text("[S] sound  [D] demo  [A] manual")
                Text("[1-8] test events  [H] hud  [F] fullscreen")
                Text("[Tab] answer a prompt")
            }
            .font(.system(size: 10, design: .monospaced))
            .foregroundStyle(Color(fieldHex: 0x6a6a6a))
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .bottomTrailing)
            .padding(.bottom, 14)
            .padding(.trailing, 16)
        }
        .textCase(.uppercase)
        .tracking(1)
        .allowsHitTesting(false)
    }
}

/// The web's CRT scanlines: a dark line every third point.
private struct ScanLines: View {
    var body: some View {
        Canvas { context, size in
            var y = 2.0
            while y < size.height {
                context.fill(Path(CGRect(x: 0, y: y, width: size.width, height: 1)), with: .color(.black.opacity(0.28)))
                y += 3
            }
        }
        .allowsHitTesting(false)
    }
}

private struct Blinking<Content: View>: View {
    @ViewBuilder let content: Content

    var body: some View {
        TimelineView(.periodic(from: .now, by: 0.5)) { context in
            let on = Int(context.date.timeIntervalSinceReferenceDate * 2) % 2 == 0
            content.opacity(on ? 1 : 0.25)
        }
    }
}

private struct GlowIf: ViewModifier {
    let on: Bool
    func body(content: Content) -> some View {
        if on { content.fieldGlow() } else { content }
    }
}

private extension View {
    /// The web's `agent-field-glow` text shadow.
    func fieldGlow() -> some View {
        shadow(color: Color(fieldHex: 0xff2a3a), radius: 2)
            .shadow(color: Color(fieldHex: 0xff2a3a).opacity(0.5), radius: 5)
    }
}

extension Color {
    init(fieldHex hex: UInt32) {
        self.init(red: Double((hex >> 16) & 0xff) / 255, green: Double((hex >> 8) & 0xff) / 255,
                  blue: Double(hex & 0xff) / 255)
    }
}
