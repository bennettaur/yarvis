import Foundation

/// One thing an agent did, from the sidecar's `/api/activity/stream`. Mirrors
/// the sidecar's `ActivityEvent` and the web's `FieldEvent`.
public struct ActivityEvent: Codable, Sendable, Equatable {
    /// `claude` for a Claude Code session, `yarvis` for Yarvis's own work.
    public var origin: String
    public var type: String
    public var source: String
    public var label: String

    public init(origin: String, type: String, source: String, label: String = "") {
        self.origin = origin
        self.type = type
        self.source = source
        self.label = label
    }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        origin = try c.decode(String.self, forKey: .origin)
        type = try c.decode(String.self, forKey: .type)
        source = try c.decodeIfPresent(String.self, forKey: .source) ?? ""
        label = try c.decodeIfPresent(String.self, forKey: .label) ?? ""
    }
}

public enum ActivityStreamEvent: Sendable, Equatable {
    case event(ActivityEvent)
    /// A heartbeat, or a frame this build doesn't know. Either one means the
    /// stream is open.
    case ping

    static func decode(_ data: Data) throws -> ActivityStreamEvent {
        struct Raw: Decodable {
            var type: String?
            var event: ActivityEvent?
        }
        let raw = try JSONDecoder().decode(Raw.self, from: data)
        if raw.type == "event", let event = raw.event { return .event(event) }
        return .ping
    }
}

extension YarvisClient {
    /// The live activity feed behind the Agent Field page. It opens with a
    /// ping and replays nothing, so events missed while disconnected are gone.
    public func activityStream() throws -> AsyncThrowingStream<ActivityStreamEvent, Error> {
        decodedEventStream(try request("GET", Self.sidecar("/api/activity/stream")), ActivityStreamEvent.decode)
    }
}
