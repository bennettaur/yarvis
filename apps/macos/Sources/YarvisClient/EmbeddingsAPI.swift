import Foundation

/// Which model produced a stored vector.
public struct EmbedderIdentity: Codable, Sendable, Equatable {
    public var kind: String
    public var model: String
    public var dim: Int
}

/// Whether stored memories were all produced by the active embedder.
public struct EmbedderHealth: Codable, Sendable, Equatable {
    public var active: EmbedderIdentity
    public var mismatchedCount: Int
    public var ok: Bool
}

/// The embeddings endpoint's structure. Its API key and header values are
/// secrets, kept apart in the server's secret store.
public struct EmbeddingsConfig: Codable, Sendable, Equatable {
    public var baseUrl: String
    public var model: String
    public var apiKind: String
    public var dimensions: Int
    public var headerNames: [String]
}

public struct EmbeddingsConfigResult: Codable, Sendable, Equatable {
    public var config: EmbeddingsConfig?
    public var health: EmbedderHealth
}

public struct EmbeddingsSecretStatus: Codable, Sendable, Equatable {
    public var apiKeyPresent: Bool
    /// Header name → whether a value is stored.
    public var headers: [String: Bool]
}

/// The Embeddings settings' rules, matching the web's `EmbeddingsSection`.
public enum EmbeddingsRules {
    public struct Draft: Equatable, Sendable {
        public var baseUrl: String
        public var model: String
        public var dimensions: String
        public var headerNames: [String]

        public init(_ config: EmbeddingsConfig?) {
            baseUrl = config?.baseUrl ?? ""
            model = config?.model ?? ""
            dimensions = config.map { String($0.dimensions) } ?? "1536"
            headerNames = config?.headerNames ?? []
        }
    }

    /// The config a draft saves, or the web's message for what's missing.
    public static func validate(_ draft: Draft) -> Result<EmbeddingsConfig, Problem> {
        let baseUrl = draft.baseUrl.trimmingCharacters(in: .whitespaces)
        let model = draft.model.trimmingCharacters(in: .whitespaces)
        if baseUrl.isEmpty || model.isEmpty { return .failure(Problem(message: "Base URL and model are required.")) }
        guard let dimensions = Int(draft.dimensions.trimmingCharacters(in: .whitespaces)), dimensions > 0 else {
            return .failure(Problem(message: "Dimension must be a positive integer."))
        }
        let headers = draft.headerNames.map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
        return .success(EmbeddingsConfig(baseUrl: baseUrl, model: model, apiKind: "openai",
                                         dimensions: dimensions, headerNames: headers))
    }

    /// The status beside a header in the editor.
    public static func headerStatus(pending: String?, present: Bool) -> String {
        if let pending, !pending.isEmpty { return "value pending save" }
        return present ? "value set" : "no value"
    }

    public static func activeLine(_ active: EmbedderIdentity) -> String {
        let model = active.model == active.kind ? "" : " · \(active.model)"
        return "Active embedder: \(active.kind)\(model) · \(active.dim) dims"
    }

    public static func mismatchWarning(_ count: Int) -> String {
        "\(count) stored \(count == 1 ? "memory was" : "memories were") produced by a different embedder. "
            + "Recall mixes incomparable vectors until you re-embed."
    }

    public static func reembedded(_ n: Int) -> String {
        "Re-embedded \(n) \(n == 1 ? "memory" : "memories")."
    }

    public static func headerSlot(_ name: String) -> String { "header:\(name)" }

    public struct Problem: Error, Equatable {
        public var message: String
    }
}

extension YarvisClient {
    public func embeddingsConfig() async throws -> EmbeddingsConfigResult {
        try await get(EmbeddingsConfigResult.self, Self.sidecar("/api/memory/embeddings/config"))
    }

    public func saveEmbeddingsConfig(_ config: EmbeddingsConfig) async throws {
        try await send("PUT", Self.sidecar("/api/memory/embeddings/config"), body: .object([
            "baseUrl": .string(config.baseUrl),
            "model": .string(config.model),
            "apiKind": .string(config.apiKind),
            "dimensions": .number(Double(config.dimensions)),
            "headerNames": .array(config.headerNames.map(JSONValue.string)),
        ]))
    }

    public func deleteEmbeddingsConfig() async throws {
        try await send("DELETE", Self.sidecar("/api/memory/embeddings/config"))
    }

    /// Re-embeds every memory with the active embedder; returns how many.
    public func reembedMemories() async throws -> Int {
        struct Reembedded: Decodable { var reembedded: Int }
        return try await post(Reembedded.self, Self.sidecar("/api/memory/reembed")).reembedded
    }

    public func embeddingsSecretStatus() async throws -> EmbeddingsSecretStatus {
        try Self.decode(EmbeddingsSecretStatus.self, await core("get_embeddings_secret_status"))
    }

    /// `slot` is `apiKey` or `header:<name>`.
    public func setEmbeddingsSecret(slot: String, value: String) async throws {
        _ = try await core("set_embeddings_secret", ["slot": .string(slot), "value": .string(value)])
    }

    public func deleteEmbeddingsSecret(slot: String) async throws {
        _ = try await core("delete_embeddings_secret", ["slot": .string(slot)])
    }
}
