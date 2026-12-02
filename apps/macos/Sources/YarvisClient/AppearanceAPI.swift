import Foundation

/// The colour theme and the attention animation, both kept in `settings.json`
/// and shared with the web UI.
public struct AppearanceSettings: Sendable, Equatable {
    /// `default` or `palenight`.
    public var colorTheme: String
    public var attentionAnimation: Bool

    public init(colorTheme: String = "default", attentionAnimation: Bool = true) {
        self.colorTheme = colorTheme
        self.attentionAnimation = attentionAnimation
    }

    public static let themes: [(key: String, label: String)] = [("default", "Default"), ("palenight", "Palenight")]

    /// A stored value from another build, or a hand edit, is the default.
    public static func parseTheme(_ raw: String?) -> String {
        themes.contains { $0.key == raw } ? raw! : "default"
    }

    /// The prefix the web puts before a failed save's error.
    public static let saveFailed = "Applied, but couldn't be saved, so it won't survive a restart:"
}

extension YarvisClient {
    public func appearanceSettings() async throws -> AppearanceSettings {
        let settings = try Self.decode(JSONValue.self, await core("get_settings"))
        // Only an explicit `false` turns the animation off.
        return AppearanceSettings(colorTheme: AppearanceSettings.parseTheme(settings["colorTheme"]?.stringValue),
                                  attentionAnimation: settings["attentionAnimation"] != .bool(false))
    }

    /// Saves the theme; `default` is stored as nil, so it tracks the app's default.
    public func setColorTheme(_ theme: String) async throws {
        _ = try await core("set_color_theme", ["value": theme == "default" ? .null : .string(theme)])
    }

    /// Saves the animation switch; on is stored as nil.
    public func setAttentionAnimation(_ enabled: Bool) async throws {
        _ = try await core("set_attention_animation", ["value": enabled ? .null : .bool(false)])
    }
}
