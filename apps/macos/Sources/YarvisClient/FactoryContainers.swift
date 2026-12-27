import Foundation

// The factory's container runtime, as the web's `lib/factoryContainers.ts`:
// whether this Mac can run container builders, and the images they run from.

public struct ContainerRuntime: Codable, Sendable, Equatable {
    public var architecture: String?
    public var macosVersion: String?
    public var containerVersion: String?
    public var systemRunning: Bool
    /// The host's Claude Code version, which the base image pins.
    public var claudeVersion: String?
    /// Empty when container builders can run here.
    public var problems: [String]

    public var facts: [(label: String, value: String)] {
        [
            ("Architecture", architecture ?? "unknown"),
            ("macOS", macosVersion ?? "unknown"),
            ("container CLI", containerVersion ?? "not installed"),
            ("container service", systemRunning ? "running" : "not running"),
            ("Claude Code", claudeVersion ?? "not found"),
        ]
    }
}

public struct ContainerImage: Codable, Sendable, Equatable {
    /// `base`, or `repo:<repoId>`.
    public var key: String
    /// `building`, `ready` or `failed`.
    public var status: String
    /// The last image that built, kept while a rebuild runs or after one fails.
    public var tag: String?
    /// The default-branch commit a repo layer was built from.
    public var baseCommit: String?
    public var finishedAt: String?

    public var isBuilding: Bool { status == "building" }

    public static func statusText(_ image: ContainerImage?) -> String {
        guard let image else { return "Not built yet" }
        switch image.status {
        case "building": return "Building…"
        case "failed": return image.tag == nil ? "Build failed" : "Last rebuild failed"
        default: return "Built"
        }
    }
}

public struct ContainerStatus: Codable, Sendable, Equatable {
    public var runtime: ContainerRuntime
    public var images: [ContainerImage]

    public var isBuilding: Bool { images.contains(where: \.isBuilding) }

    /// A repo's layer, or the base image for nil.
    public func image(repoId: String?) -> ContainerImage? {
        let key = repoId.map { "repo:\($0)" } ?? "base"
        return images.first { $0.key == key }
    }
}

/// The last build's output tail and error, both redacted. Needs the admin scope.
public struct ContainerImageOutput: Codable, Sendable, Equatable {
    public var output: String
    public var error: String?
}

public struct ContainerImageFreshness: Codable, Sendable, Equatable {
    /// `current`, `stale`, `missing` or `not_built`.
    public var state: String
    /// The default-branch commit a repo layer would build from now.
    public var commit: String?

    public var text: String {
        let label: String
        switch state {
        case "current": label = "Up to date"
        case "stale": label = "Out of date: its inputs changed since it was built"
        case "missing": label = "Built, but the container runtime no longer has it"
        case "not_built": label = "Not built yet"
        default: label = state
        }
        return label + (commit.map { " (default branch at \($0.prefix(12)))" } ?? "") + "."
    }
}

extension YarvisClient {
    /// `repoId` nil names the base image.
    private static func containerPath(_ repoId: String?, _ action: String) -> String {
        sidecar("/api/factory/containers/\(repoId.map { "repos/\(encodePathSegment($0))" } ?? "base")/\(action)")
    }

    public func containerStatus() async throws -> ContainerStatus {
        try await get(ContainerStatus.self, Self.sidecar("/api/factory/containers"))
    }

    public func rebuildContainerImage(repoId: String?) async throws {
        try await send("POST", Self.containerPath(repoId, "rebuild"))
    }

    public func checkContainerImage(repoId: String?) async throws -> ContainerImageFreshness {
        try await post(ContainerImageFreshness.self, Self.containerPath(repoId, "check"))
    }

    public func containerImageOutput(repoId: String?) async throws -> ContainerImageOutput {
        try await get(ContainerImageOutput.self, Self.containerPath(repoId, "output"))
    }
}
