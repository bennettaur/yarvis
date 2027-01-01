import SwiftUI
import YarvisClient

/// The appearance choices the app applies. Both are server settings shared
/// with the web UI. The theme recolours the terminals; the rest of the app
/// follows macOS's own appearance.
@MainActor @Observable
final class AppearancePrefs {
    static let shared = AppearancePrefs()

    private(set) var colorTheme = "default"
    /// Whether the bell bounces while something is waiting.
    private(set) var attentionAnimation = true
    private var loadedFrom: ObjectIdentifier?
    /// Choices made while the load was in flight, which its answer mustn't undo.
    private var themePicked = false
    private var animationPicked = false
    /// Saves run one after another, so the server ends on the last choice
    /// even when two are made faster than a save completes.
    private var saving: Task<Void, Error>?

    /// Reads the saved choices once per signed-in client. A failed read is
    /// tried again on the next call.
    func load(client: YarvisClient) {
        let id = ObjectIdentifier(client)
        guard loadedFrom != id else { return }
        loadedFrom = id
        themePicked = false
        animationPicked = false
        Task {
            guard let saved = try? await client.appearanceSettings() else {
                if loadedFrom == id { loadedFrom = nil }
                return
            }
            guard loadedFrom == id else { return }
            if !themePicked { colorTheme = saved.colorTheme }
            if !animationPicked { attentionAnimation = saved.attentionAnimation }
        }
    }

    /// Applies the theme at once and saves it. Throws only when the save
    /// failed, in which case the theme holds until the app restarts.
    func setColorTheme(_ theme: String, client: YarvisClient) async throws {
        guard theme != colorTheme else { return }
        colorTheme = theme
        themePicked = true
        TerminalAppearance.shared.setTheme(TerminalTheme.named(theme))
        try await chain { try await client.setColorTheme(theme) }
    }

    func setAttentionAnimation(_ enabled: Bool, client: YarvisClient) async throws {
        guard enabled != attentionAnimation else { return }
        attentionAnimation = enabled
        animationPicked = true
        try await chain { try await client.setAttentionAnimation(enabled) }
    }

    private func chain(_ save: @escaping @Sendable () async throws -> Void) async throws {
        let previous = saving
        let next = Task {
            _ = await previous?.result
            try await save()
        }
        saving = next
        try await next.value
    }
}

/// Settings → Appearance: the colour theme, the terminal text size and the
/// attention animation, each saved as it is chosen.
struct SettingsAppearanceTab: View {
    let client: YarvisClient
    @Environment(AppModel.self) private var app
    private var prefs: AppearancePrefs { .shared }
    private var terminals: TerminalAppearance { .shared }
    @State private var themeError: String?
    @State private var animationError: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 24) {
            VStack(alignment: .leading, spacing: 10) {
                SettingsSectionHeader(title: "Color theme", blurb: "Colors for the whole app, terminals and code included. A change applies straight away and is kept after a restart.")
                SettingsHint("In this app, the theme colors the terminals; everything else follows macOS's light or dark appearance.")
                ErrorLine(text: themeError)
                Picker("Theme", selection: Binding(get: { prefs.colorTheme }, set: { theme in
                    themeError = nil
                    Task {
                        do { try await prefs.setColorTheme(theme, client: client) } catch {
                            themeError = "\(AppearanceSettings.saveFailed) \(error.localizedDescription)"
                        }
                    }
                })) {
                    ForEach(AppearanceSettings.themes, id: \.key) { Text($0.label).tag($0.key) }
                }
                .frame(maxWidth: 240)
            }
            VStack(alignment: .leading, spacing: 10) {
                SettingsSectionHeader(title: "Terminal text", blurb: "Text size in every terminal, from \(TerminalFontSize.range.lowerBound) to \(TerminalFontSize.range.upperBound). While a terminal is on screen, ⌘- and ⌘= change it and ⌘0 resets it.")
                ErrorLine(text: terminals.saveError)
                HStack {
                    Text("Size")
                    TextField("Size", value: textSize, format: .number)
                        .labelsHidden()
                        .frame(width: 56)
                    Stepper("Size", value: textSize, in: TerminalFontSize.range).labelsHidden()
                    Button("Reset to \(TerminalFontSize.defaultSize)") { textSize.wrappedValue = TerminalFontSize.defaultSize }
                        .disabled(terminals.size == TerminalFontSize.defaultSize)
                }
            }
            VStack(alignment: .leading, spacing: 10) {
                SettingsSectionHeader(title: "Attention")
                ErrorLine(text: animationError)
                Toggle(isOn: Binding(get: { prefs.attentionAnimation }, set: { on in
                    animationError = nil
                    Task {
                        do { try await prefs.setAttentionAnimation(on, client: client) } catch {
                            animationError = "\(AppearanceSettings.saveFailed) \(error.localizedDescription)"
                        }
                    }
                })) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("Animate the top bar while something needs attention")
                        Text("An amber band crosses the top bar and the bell shakes every few seconds while the bell has something pending. The bell shows its count either way.")
                            .font(.caption).foregroundStyle(.secondary)
                        Text("In this app, the toolbar bell bounces every few seconds instead.")
                            .font(.caption).foregroundStyle(.secondary)
                    }
                }
            }
        }
        .onAppear {
            prefs.load(client: client)
            terminals.load(client: client)
        }
    }

    private var textSize: Binding<Int> {
        Binding(get: { terminals.size }, set: { terminals.set($0, app: app, client: client) })
    }
}
