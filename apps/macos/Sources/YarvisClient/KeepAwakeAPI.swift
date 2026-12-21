import Foundation

/// Where the server's keep-awake stands (`/api/keep-awake`). The server holds
/// it with caffeinate, so every client shares one switch, and it ends when
/// the server stops.
public struct KeepAwakeStatus: Codable, Sendable, Equatable {
    /// Whether the server can keep its machine awake at all (it needs macOS).
    public var supported: Bool
    /// The switch in the sidebar.
    public var on: Bool
    /// Heads-down mode is running and the settings ask to stay awake for it.
    public var forHeadsDown: Bool
    /// Whether the machine is being kept awake right now.
    public var active: Bool

    public init(supported: Bool, on: Bool, forHeadsDown: Bool, active: Bool) {
        self.supported = supported
        self.on = on
        self.forHeadsDown = forHeadsDown
        self.active = active
    }

    /// What the switch's tooltip says after "Keep awake: ", as on the web.
    public var hint: String {
        if on { return "on: this Mac won't sleep while idle" }
        if forHeadsDown { return "on while heads-down mode runs" }
        return "off"
    }
}

public struct KeepAwakeConfig: Codable, Sendable, Equatable {
    public var keepDisplayOn: Bool
    public var duringHeadsDown: Bool

    public init(keepDisplayOn: Bool = false, duringHeadsDown: Bool = false) {
        self.keepDisplayOn = keepDisplayOn
        self.duringHeadsDown = duringHeadsDown
    }
}

extension YarvisClient {
    public func keepAwake() async throws -> KeepAwakeStatus {
        try await get(KeepAwakeStatus.self, Self.sidecar("/api/keep-awake"))
    }

    public func setKeepAwake(_ on: Bool) async throws -> KeepAwakeStatus {
        try Self.decode(KeepAwakeStatus.self,
                        await send("PUT", Self.sidecar("/api/keep-awake"), body: .object(["on": .bool(on)])))
    }

    public func keepAwakeConfig() async throws -> KeepAwakeConfig {
        try await get(KeepAwakeConfig.self, Self.sidecar("/api/keep-awake/config"))
    }

    public func saveKeepAwakeConfig(_ config: KeepAwakeConfig) async throws -> KeepAwakeConfig {
        let body: JSONValue = .object([
            "keepDisplayOn": .bool(config.keepDisplayOn),
            "duringHeadsDown": .bool(config.duringHeadsDown),
        ])
        return try Self.decode(KeepAwakeConfig.self, await send("PUT", Self.sidecar("/api/keep-awake/config"), body: body))
    }
}
