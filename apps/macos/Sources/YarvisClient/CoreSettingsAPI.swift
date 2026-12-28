import Foundation

// The settings and secrets the server's core owns (`get_settings` and the
// `set_*` core commands), as the web's `lib/settings.ts`, `lib/keychain.ts`
// and `lib/database.ts` read them. Secret routes only ever report presence.

/// The fields of `get_settings` the Settings tabs use. Every field is
/// optional so a server that drops or adds one doesn't fail the whole read.
public struct CoreSettings: Codable, Sendable, Equatable {
    public var maxPtySessions: Int?
    public var defaultMaxPtySessions: Int?
    public var maxConfigurablePtySessions: Int?
    public var agentName: String?
    public var agentCommand: String?
    public var defaultAgentName: String?
    public var defaultAgentCommand: String?
    public var agentCommandOverriddenByEnv: Bool?
    public var agentHarnesses: [HarnessConfig]?
    public var defaultAgentHarness: String?
    public var azureDevopsOrgUrl: String?
    public var jiraBaseUrl: String?
    public var jiraEmail: String?
    public var googleClientId: String?
    /// `keychain` or `onepassword`; nil means the Keychain.
    public var secretBackend: String?
    /// What server.toml pins (`keychain`, `onepassword` or `vault`), or nil.
    public var configuredSecretBackend: String?
    public var onePasswordVault: String?
    public var onePasswordItem: String?
    public var allowedSlashCommands: [String]?
    public var defaultAllowedSlashCommands: [String]?
    public var channelMessaging: Bool?
    /// Whether the assistant may run programs it writes; nil means off.
    public var codeMode: Bool?
    /// Client ID of the GitHub App factory builds use on repos set to it.
    public var factoryGithubAppClientId: String?
    public var factoryLines: FactoryLineList?
    /// Runs building across every line past which the Factory page warns; nil
    /// means no warning.
    public var factoryInFlightWarning: Int?
    public var diskWarningFreeGb: Int?
    public var diskCriticalFreeGb: Int?
    public var defaultDiskWarningFreeGb: Int?
    public var defaultDiskCriticalFreeGb: Int?
    public var sharedCargoTargetDir: String?

    public init() {}
}

/// An agent harness as the core stores it (`harness.rs`). The workspace
/// page's `AgentHarness` is the short `{ id, name, kind }` form.
public struct HarnessConfig: Codable, Sendable, Equatable {
    public var id: String
    public var name: String
    /// `claude-code`, `pi`, `opencode` or `custom`.
    public var kind: String
    public var command: String
    public var promptArgs: String?
    public var env: [String: String]?
    public var secretEnv: [String]?
    public var assistantMayUse: Bool?

    public init(id: String, name: String, kind: String, command: String, promptArgs: String? = nil,
                env: [String: String] = [:], secretEnv: [String] = [], assistantMayUse: Bool = false) {
        self.id = id
        self.name = name
        self.kind = kind
        self.command = command
        self.promptArgs = promptArgs
        self.env = env
        self.secretEnv = secretEnv
        self.assistantMayUse = assistantMayUse
    }

    var json: JSONValue {
        .object([
            "id": .string(id),
            "name": .string(name),
            "kind": .string(kind),
            "command": .string(command),
            "promptArgs": promptArgs.map(JSONValue.string) ?? .null,
            "env": .object((env ?? [:]).mapValues(JSONValue.string)),
            "secretEnv": .array((secretEnv ?? []).map(JSONValue.string)),
            "assistantMayUse": .bool(assistantMayUse ?? false),
        ])
    }
}

public struct HarnessSecretStatus: Codable, Sendable, Equatable {
    public var harnessId: String
    public var key: String
    public var present: Bool
}

public struct SecretStatus: Codable, Sendable, Equatable {
    public var key: String
    public var present: Bool
}

/// Answer to `set_secret_backend`.
public struct BackendSwitch: Codable, Sendable, Equatable {
    public var settings: CoreSettings
    /// `unchanged`, `secrets`, `nothingToCopy` or `targetAlreadyHadSecrets`.
    public var copied: String
}

/// The database the server connected to (`get_database_info`).
public struct DatabaseInfo: Codable, Sendable, Equatable {
    /// With any password replaced by `****`.
    public var url: String
    /// `env`, `configFile`, `secretStore` or `default`.
    public var source: String
}

public struct CustomProviderSecretStatus: Codable, Sendable, Equatable {
    public var providerId: String
    public var apiKeyPresent: Bool
    public var headers: [String: Bool]?
}

public struct McpSecretStatus: Codable, Sendable, Equatable {
    public var serverId: String
    public var headers: [String: Bool]?
    public var env: [String: Bool]?
}

private func optionalString(_ s: String?) -> JSONValue { s.map(JSONValue.string) ?? .null }

extension YarvisClient {
    public func coreSettings() async throws -> CoreSettings {
        try Self.decode(CoreSettings.self, await core("get_settings"))
    }

    private func setting(_ command: String, _ args: [String: JSONValue]) async throws -> CoreSettings {
        try Self.decode(CoreSettings.self, await core(command, args))
    }

    // MARK: Secret store

    /// Switches the secret store, copying the secrets into it. Needs a fresh
    /// code. `vault` and `item` are for `onepassword` only.
    public func setSecretBackend(_ backend: String, vault: String?, item: String?) async throws -> BackendSwitch {
        try Self.decode(BackendSwitch.self, await core("set_secret_backend", [
            "backend": .string(backend), "vault": optionalString(vault), "item": optionalString(item),
        ]))
    }

    public func databaseInfo() async throws -> DatabaseInfo? {
        try Self.decode(DatabaseInfo?.self, await core("get_database_info"))
    }

    public func secretStatus() async throws -> [SecretStatus] {
        try Self.decode([SecretStatus].self, await core("list_secret_status"))
    }

    public func setSecret(_ key: String, value: String) async throws {
        _ = try await core("set_secret", ["key": .string(key), "value": .string(value)])
    }

    public func deleteSecret(_ key: String) async throws {
        _ = try await core("delete_secret", ["key": .string(key)])
    }

    // MARK: Integration settings

    /// Saves one of the plain integration settings (`set_jira_email` and its
    /// siblings); nil clears it.
    public func setIntegrationSetting(_ command: String, _ value: String?) async throws -> CoreSettings {
        try await setting(command, ["value": optionalString(value)])
    }

    // MARK: Agent and terminals

    public func setMaxPtySessions(_ value: Int?) async throws -> CoreSettings {
        try await setting("set_max_pty_sessions", ["value": value.map { .number(Double($0)) } ?? .null])
    }

    public func setAgent(name: String?, command: String?) async throws -> CoreSettings {
        try await setting("set_agent", ["name": optionalString(name), "command": optionalString(command)])
    }

    public func setAgentHarnesses(_ harnesses: [HarnessConfig], defaultHarness: String?) async throws -> CoreSettings {
        try await setting("set_agent_harnesses", [
            "harnesses": .array(harnesses.map(\.json)), "defaultHarness": optionalString(defaultHarness),
        ])
    }

    public func agentHarnessSecretStatus() async throws -> [HarnessSecretStatus] {
        try Self.decode([HarnessSecretStatus]?.self, await core("list_agent_harness_secret_status")) ?? []
    }

    /// Stores one harness secret, or removes it with nil.
    public func setAgentHarnessSecret(harnessId: String, key: String, value: String?) async throws {
        _ = try await core("set_agent_harness_secret", [
            "harnessId": .string(harnessId), "key": .string(key), "value": optionalString(value),
        ])
    }

    public func setAllowedSlashCommands(_ commands: [String]) async throws -> CoreSettings {
        try await setting("set_allowed_slash_commands", ["commands": .array(commands.map(JSONValue.string))])
    }

    public func setChannelMessaging(_ enabled: Bool) async throws -> CoreSettings {
        try await setting("set_channel_messaging", ["enabled": .bool(enabled)])
    }

    /// Turning it on is refused, with the reason, where the server can't run Monty.
    public func setCodeMode(_ enabled: Bool) async throws -> CoreSettings {
        try await setting("set_code_mode", ["enabled": .bool(enabled)])
    }

    // MARK: Disk space

    /// Free-space thresholds in GB; nil puts one back to its default.
    public func setDiskThresholds(warningGb: Int?, criticalGb: Int?) async throws -> CoreSettings {
        try await setting("set_disk_thresholds", [
            "warningGb": warningGb.map { .number(Double($0)) } ?? .null,
            "criticalGb": criticalGb.map { .number(Double($0)) } ?? .null,
        ])
    }

    public func setSharedCargoTargetDir(_ value: String?) async throws -> CoreSettings {
        try await setting("set_shared_cargo_target_dir", ["value": optionalString(value)])
    }

    // MARK: Custom provider and MCP secrets

    public func customProviderSecretStatus() async throws -> [CustomProviderSecretStatus] {
        try Self.decode([CustomProviderSecretStatus].self, await core("list_custom_provider_secret_status"))
    }

    /// `slot` is `apiKey` or `header:<name>`.
    public func setCustomProviderSecret(providerId: String, slot: String, value: String) async throws {
        _ = try await core("set_custom_provider_secret", [
            "providerId": .string(providerId), "slot": .string(slot), "value": .string(value),
        ])
    }

    public func deleteCustomProviderSecret(providerId: String, slot: String) async throws {
        _ = try await core("delete_custom_provider_secret", ["providerId": .string(providerId), "slot": .string(slot)])
    }

    public func deleteAllCustomProviderSecrets(providerId: String) async throws {
        _ = try await core("delete_custom_provider_all_secrets", ["providerId": .string(providerId)])
    }

    public func mcpSecretStatus() async throws -> [McpSecretStatus] {
        try Self.decode([McpSecretStatus].self, await core("list_mcp_secret_status"))
    }

    /// `slot` is `header:<name>` or `env:<name>`.
    public func setMcpSecret(serverId: String, slot: String, value: String) async throws {
        _ = try await core("set_mcp_secret", ["serverId": .string(serverId), "slot": .string(slot), "value": .string(value)])
    }

    public func deleteMcpSecret(serverId: String, slot: String) async throws {
        _ = try await core("delete_mcp_secret", ["serverId": .string(serverId), "slot": .string(slot)])
    }

    public func deleteAllMcpSecrets(serverId: String) async throws {
        _ = try await core("delete_mcp_all_secrets", ["serverId": .string(serverId)])
    }
}
