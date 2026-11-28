import SwiftUI
import YarvisClient

/// The Omni page: the canvas, and the Builder that describes it. The Builder
/// collapses to a rail to give the canvas the full width.
struct OmniView: View {
    @Bindable var model: OmniModel

    private static let examples = [
        "Show my tasks and calendar side by side, with a chat underneath",
        "Give me a dashboard of my PRs, tasks, and memory",
        "Just a big chat window next to my tasks",
    ]

    var body: some View {
        Group {
            if model.builderCollapsed {
                HStack(spacing: 0) {
                    canvas
                    Divider()
                    collapsedRail
                }
            } else {
                HSplitView {
                    canvas.frame(minWidth: 320)
                    OmniBuilder(model: model).frame(minWidth: 260, idealWidth: 360, maxWidth: 560)
                }
            }
        }
        .onAppear { model.appeared() }
    }

    private var canvas: some View {
        VStack(spacing: 0) {
            OmniBusyBar(busy: model.busy)
            if let spec = model.spec, spec.isOmniSpecWithContent, let root = spec.omniRoot {
                GeometryReader { geo in
                    ScrollView {
                        OmniNode(key: root, spec: spec, model: model)
                            .padding(4)
                            .frame(minHeight: geo.size.height, alignment: .top)
                    }
                }
            } else if model.busy {
                VStack(spacing: 12) {
                    ProgressView()
                    Text("Generating your layout…").font(.callout).foregroundStyle(.secondary)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                emptyCanvas
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private var emptyCanvas: some View {
        VStack(spacing: 24) {
            VStack(spacing: 4) {
                Text("Omni").font(.title3.weight(.semibold))
                Text("Ask the chat to build a view from your widgets — tasks, calendar, PRs, memory, sessions, "
                    + "alarms, and chat windows — in any layout.")
                    .font(.callout)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
            }
            .frame(maxWidth: 440)
            VStack(alignment: .leading, spacing: 8) {
                ForEach(Self.examples, id: \.self) { example in
                    Button { model.send(example) } label: {
                        Text(example)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .padding(.horizontal, 12)
                            .padding(.vertical, 8)
                            .overlay(Rectangle().stroke(.quaternary))
                            .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .disabled(!model.canBuild)
                }
            }
            .frame(maxWidth: 440)
        }
        .padding(20)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private var collapsedRail: some View {
        VStack(spacing: 12) {
            Button("‹") { model.builderCollapsed = false }
                .buttonStyle(.borderless)
                .help("Expand builder")
            Text("BUILDER")
                .font(.caption.weight(.medium))
                .foregroundStyle(.secondary)
                .fixedSize()
                .rotationEffect(.degrees(90))
                .frame(width: 20, height: 70)
            Spacer()
        }
        .padding(.vertical, 8)
        .frame(width: 36)
    }
}

/// A thin bar over the canvas that pulses while a build streams.
private struct OmniBusyBar: View {
    let busy: Bool
    @State private var dim = false

    var body: some View {
        Rectangle()
            .fill(busy ? Color.indigo.opacity(dim ? 0.35 : 1) : .clear)
            .frame(height: 2)
            .onChange(of: busy, initial: true) {
                dim = false
                guard busy else { return }
                withAnimation(.easeInOut(duration: 1).repeatForever(autoreverses: true)) { dim = true }
            }
    }
}

/// The side panel: the model pick, saved layouts, the conversation and the composer.
private struct OmniBuilder: View {
    @Bindable var model: OmniModel

    private static let providerHint =
        "Which provider answers your next message. One marked \"(no key)\" needs an API key in Settings first."
    private static let modelHint = "Model used for your next message."

    var body: some View {
        VStack(spacing: 0) {
            header
            Divider()
            modelPick
            Divider()
            savedLayouts
            Divider()
            OmniConversation(model: model)
            if let error = model.error {
                Text(error)
                    .font(.callout)
                    .foregroundStyle(.red)
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.horizontal, 16)
                    .padding(.bottom, 8)
            }
            Divider()
            OmniComposer(model: model)
        }
    }

    private var header: some View {
        HStack(spacing: 8) {
            Button("›") { model.builderCollapsed = true }
                .buttonStyle(.borderless)
                .help("Collapse builder")
            Text("BUILDER").font(.caption.weight(.medium)).foregroundStyle(.secondary)
            Spacer()
            Button("Clear") { model.reset() }
                .buttonStyle(.borderless)
                .font(.caption)
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 8)
    }

    private var modelPick: some View {
        HStack(spacing: 8) {
            Picker("Provider", selection: Binding(get: { model.provider }, set: { model.choose(provider: $0) })) {
                ForEach(model.providers) { p in
                    Text(p.available ? p.label : "\(p.label) (no key)").tag(p.id).disabled(!p.available)
                }
            }
            .labelsHidden()
            .help(Self.providerHint)
            Picker("Model", selection: Binding(get: { model.model }, set: { model.choose(model: $0) })) {
                ForEach(model.models(for: model.provider), id: \.self) { Text($0).tag($0) }
            }
            .labelsHidden()
            .help(Self.modelHint)
        }
        .controlSize(.small)
        .padding(.horizontal, 16)
        .padding(.vertical, 8)
    }

    private var savedLayouts: some View {
        VStack(spacing: 8) {
            HStack(spacing: 8) {
                Picker("Layout", selection: Binding(get: { model.loadedId }, set: { model.load($0) })) {
                    Text("— load layout —").tag("")
                    ForEach(model.layouts) { Text($0.name).tag($0.id) }
                }
                .labelsHidden()
                Button("Delete") { model.deleteLoaded() }
                    .disabled(model.loadedId.isEmpty)
                    .help("Delete the selected layout")
            }
            HStack(spacing: 8) {
                TextField("Save current layout as…", text: $model.layoutName)
                    .textFieldStyle(.roundedBorder)
                    .disabled(!model.hasContent)
                    .onSubmit { model.save() }
                Button("Save") { model.save() }
                    .buttonStyle(.borderedProminent)
                    .disabled(!model.hasContent || model.layoutName.trimmingCharacters(in: .whitespaces).isEmpty)
            }
        }
        .controlSize(.small)
        .padding(.horizontal, 16)
        .padding(.vertical, 8)
    }
}

/// The Builder's turns, in the chat's message layout. Plain text rather than
/// markdown: replies are short notes on what changed, and the layout itself
/// is the real answer.
private struct OmniConversation: View {
    let model: OmniModel

    var body: some View {
        ScrollViewReader { proxy in
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    if model.messages.isEmpty && model.streaming.isEmpty {
                        VStack(spacing: 6) {
                            Image(systemName: "rectangle.3.group").font(.title2).foregroundStyle(.secondary)
                            Text("No layout yet").font(.headline)
                            Text("Describe the layout you want. Follow-ups refine the current view.")
                                .font(.callout)
                                .foregroundStyle(.secondary)
                                .multilineTextAlignment(.center)
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.top, 40)
                    }
                    ForEach(Array(model.messages.enumerated()), id: \.offset) { turn($0.element.role, $0.element.content) }
                    if !model.streaming.isEmpty { turn("assistant", model.streaming) }
                    if model.busy && model.streaming.isEmpty {
                        HStack(spacing: 6) {
                            ProgressView().controlSize(.small)
                            Text("Thinking…").font(.callout).foregroundStyle(.secondary)
                        }
                    }
                    Color.clear.frame(height: 1).id("end")
                }
                .padding(16)
            }
            .onChange(of: model.messages.count) { proxy.scrollTo("end", anchor: .bottom) }
            .onChange(of: model.streaming) { proxy.scrollTo("end", anchor: .bottom) }
        }
        .frame(maxHeight: .infinity)
    }

    private func turn(_ role: String, _ content: String) -> some View {
        VStack(alignment: role == "user" ? .trailing : .leading, spacing: 4) {
            Text(role.uppercased()).font(.caption).foregroundStyle(.secondary)
            Text(content)
                .textSelection(.enabled)
                .padding(role == "user" ? 8 : 0)
                .background(role == "user" ? Color.secondary.opacity(0.15) : .clear,
                            in: RoundedRectangle(cornerRadius: 8))
        }
        .frame(maxWidth: .infinity, alignment: role == "user" ? .trailing : .leading)
    }
}

/// Return builds, Shift-Return starts a new line, as in the chat composer.
private struct OmniComposer: View {
    @Bindable var model: OmniModel
    @FocusState private var focused: Bool

    private var hasText: Bool { !model.input.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }

    var body: some View {
        HStack(alignment: .bottom, spacing: 8) {
            ZStack(alignment: .topLeading) {
                Text(model.input.isEmpty ? " " : model.input + " ")
                    .font(.body).padding(.horizontal, 5).padding(.vertical, 8)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .hidden()
                if model.input.isEmpty {
                    Text("Describe a layout...").foregroundStyle(.tertiary).padding(.horizontal, 5).padding(.vertical, 8)
                        .allowsHitTesting(false)
                }
                TextEditor(text: $model.input)
                    .font(.body)
                    .scrollContentBackground(.hidden)
                    .padding(.vertical, 8)
                    .focused($focused)
                    .onKeyPress(.return, phases: .down) { press in
                        if press.modifiers.contains(.shift) { return .ignored }
                        model.send(model.input)
                        return .handled
                    }
            }
            .frame(minHeight: 36, maxHeight: 140)
            .fixedSize(horizontal: false, vertical: true)
            .background(RoundedRectangle(cornerRadius: 8).fill(.background))
            .overlay(RoundedRectangle(cornerRadius: 8).stroke(.quaternary))
            .help("Enter sends, Shift+Enter inserts a newline.")
            Button("Build") { model.send(model.input) }
                .buttonStyle(.borderedProminent)
                .disabled(!hasText || !model.canBuild)
        }
        .padding(12)
    }
}
