import SwiftUI
import YarvisClient

// Pieces the Credentials, LLM Providers, Tools & MCP and Repositories tabs
// share, after the web's section card, `MaskedInput`, `StatusDot` and the
// list editors the provider and MCP forms use.

/// A titled section with its help line, like the web's bordered cards.
struct SettingsCard<Content: View, Accessory: View>: View {
    let title: String
    var help: String?
    @ViewBuilder var accessory: () -> Accessory
    @ViewBuilder var content: () -> Content

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text(title).font(.headline)
                Spacer()
                accessory()
            }
            if let help {
                Text(.init(help)).font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            }
            content()
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: 10))
    }
}

extension SettingsCard where Accessory == EmptyView {
    init(title: String, help: String? = nil, @ViewBuilder content: @escaping () -> Content) {
        self.init(title: title, help: help, accessory: { EmptyView() }, content: content)
    }
}

/// `● set` or `● not set`, beside a secret's label.
struct PresenceLabel: View {
    let present: Bool

    var body: some View {
        HStack(spacing: 5) {
            StatusDot(state: present)
            Text(present ? "set" : "not set").font(.caption).foregroundStyle(.secondary)
        }
    }
}

/// A secret field, masked until Show is pressed. It never shows a stored
/// value: the server only reports whether one is set.
struct MaskedField: View {
    let placeholder: String
    @Binding var text: String
    @State private var revealed = false

    var body: some View {
        HStack(spacing: 4) {
            Group {
                if revealed {
                    TextField("", text: $text, prompt: Text(placeholder))
                } else {
                    SecureField("", text: $text, prompt: Text(placeholder))
                }
            }
            .textFieldStyle(.roundedBorder)
            Button(revealed ? "Hide" : "Show") { revealed.toggle() }
                .buttonStyle(.borderless)
                .font(.caption)
                .accessibilityLabel(revealed ? "Hide value" : "Show value")
        }
    }
}

/// A secret's row: label and presence, help, then a field with Save and Clear.
struct SecretRow: View {
    let label: String
    let help: String
    let present: Bool
    var placeholder: String?
    @Binding var value: String
    var busy = false
    let onSave: () -> Void
    let onClear: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack {
                Text(label).bold()
                Spacer()
                PresenceLabel(present: present)
            }
            Text(.init(help)).font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            HStack {
                MaskedField(placeholder: placeholder ?? (present ? "Enter a new value to replace" : ""), text: $value)
                    .onSubmit(onSave)
                Button("Save", action: onSave).buttonStyle(.borderedProminent).disabled(busy)
                Button("Clear", action: onClear).disabled(!present || busy)
            }
        }
    }
}

/// A list edited as removable chips plus an Add field, as the web's `ListEditor`.
struct ChipListEditor: View {
    let title: String
    let placeholder: String
    var helper: String?
    /// The custom provider form refuses a duplicate; the MCP form doesn't.
    var allowDuplicates = false
    @Binding var items: [String]
    @State private var pending = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(title.uppercased()).font(.caption.weight(.medium)).foregroundStyle(.secondary)
            if let helper { Text(helper).font(.caption).foregroundStyle(.secondary) }
            if !items.isEmpty {
                HStack {
                    ForEach(Array(items.enumerated()), id: \.offset) { i, item in
                        HStack(spacing: 2) {
                            Text(item).font(.caption)
                            Button { items.remove(at: i) } label: { Image(systemName: "xmark").font(.caption2) }
                                .buttonStyle(.borderless)
                                .accessibilityLabel("Remove \(item)")
                        }
                        .padding(.horizontal, 6)
                        .padding(.vertical, 2)
                        .background(.quaternary, in: RoundedRectangle(cornerRadius: 4))
                    }
                }
            }
            HStack {
                TextField("", text: $pending, prompt: Text(placeholder))
                    .textFieldStyle(.roundedBorder)
                    .onSubmit(add)
                Button("Add", action: add)
            }
        }
    }

    private func add() {
        let v = pending.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !v.isEmpty, allowDuplicates || !items.contains(v) else { return }
        items.append(v)
        pending = ""
    }
}

/// A field's label above it, as the web's `Labeled`.
struct LabeledField<Content: View>: View {
    let label: String
    @ViewBuilder var content: () -> Content

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(label.uppercased()).font(.caption).foregroundStyle(.secondary)
            content()
        }
    }
}

struct ErrorLine: View {
    let text: String?

    var body: some View {
        if let text { Text(text).foregroundStyle(.red).textSelection(.enabled) }
    }
}

struct NoticeLine: View {
    let text: String?
    var color: Color = .green

    var body: some View {
        if let text { Text(text).foregroundStyle(color) }
    }
}

/// A multi-line field with a border, for scripts, playbooks and env lines.
struct BorderedEditor: View {
    @Binding var text: String
    var placeholder: String?
    var monospaced = false
    var minHeight: CGFloat = 54

    var body: some View {
        TextEditor(text: $text)
            .font(font)
            .frame(minHeight: minHeight)
            .scrollContentBackground(.hidden)
            .padding(4)
            .background(.background, in: RoundedRectangle(cornerRadius: 5))
            .overlay(RoundedRectangle(cornerRadius: 5).stroke(.quaternary))
            .overlay(alignment: .topLeading) {
                if text.isEmpty, let placeholder {
                    Text(placeholder).font(font).foregroundStyle(.tertiary)
                        .padding(.horizontal, 9).padding(.vertical, 4).allowsHitTesting(false)
                }
            }
    }

    private var font: Font { monospaced ? .system(.caption, design: .monospaced) : .body }
}

extension Binding {
    /// The same binding, calling `onEdit` when the user changes it, and not
    /// when the model sets it, so adopting a save doesn't clear its "Saved.".
    @MainActor
    func onEdit(_ onEdit: @escaping @MainActor () -> Void) -> Binding<Value> {
        Binding(get: { wrappedValue }, set: {
            wrappedValue = $0
            onEdit()
        })
    }
}
