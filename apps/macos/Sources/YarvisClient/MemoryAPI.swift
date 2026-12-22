import Foundation

/// The Memory page's routes: memories, the activity log, the assistant's
/// todos, its artifacts and the projects it tracks.
extension YarvisClient {
    // MARK: Memories

    /// Memories newest first. An empty `kinds` lists every kind.
    public func memories(kinds: [String] = [], limit: Int, offset: Int) async throws -> ListPage<MemoryRecord> {
        let query = (kinds.map { "kind=\(encodeQueryValue($0))" } + ["limit=\(limit)", "offset=\(offset)"])
            .joined(separator: "&")
        return try await get(ListPage<MemoryRecord>.self, Self.sidecar("/api/memory?\(query)"))
    }

    /// The best matches for `query`, ranked by the server.
    public func searchMemories(_ query: String) async throws -> [MemoryRecord] {
        try await get([MemoryRecord].self, Self.sidecar("/api/memory/search?q=\(encodeQueryValue(query))"))
    }

    @discardableResult
    public func addMemoryNote(_ content: String) async throws -> MemoryRecord {
        try await post(MemoryRecord.self, Self.sidecar("/api/memory/notes"), body: .object(["content": .string(content)]))
    }

    public func deleteMemory(id: String) async throws {
        try await send("DELETE", Self.sidecar("/api/memory/\(encodePathSegment(id))"))
    }

    /// Stores a page's text (`url`) or pasted text as chunks of a document.
    public func ingestMemory(url: String? = nil, text: String? = nil) async throws -> IngestResult {
        var body: [String: JSONValue] = [:]
        if let url { body["url"] = .string(url) }
        if let text { body["text"] = .string(text) }
        return try await post(IngestResult.self, Self.sidecar("/api/memory/ingest"), body: .object(body))
    }

    /// Summarizes the tasks finished and notes saved in `range` with the
    /// given model, or returns the raw material when none is given.
    public func memoryRecap(_ range: RecapRange, provider: String?, model: String?) async throws -> RecapResult {
        var body: [String: JSONValue] = ["range": .string(range.rawValue)]
        if let provider { body["provider"] = .string(provider) }
        if let model { body["model"] = .string(model) }
        return try await post(RecapResult.self, Self.sidecar("/api/memory/recap"), body: .object(body))
    }

    // MARK: Activity

    /// The event types the server records, for the filter.
    public func eventTypes() async throws -> [String] {
        struct Answer: Decodable { var types: [String] }
        return try await get(Answer.self, Self.sidecar("/api/events/types")).types
    }

    /// A page of the activity log. `types` filters by exact type; nil asks
    /// for every type. `search` matches the type, source and payload.
    public func events(types: [String]?, search: String?, range: EventRange = EventRange(),
                       limit: Int, offset: Int) async throws -> ListPage<EventRecord> {
        var params = (types ?? []).map { "type=\(encodeQueryValue($0))" }
        if let search, !search.isEmpty { params.append("q=\(encodeQueryValue(search))") }
        if let since = range.since { params.append("since=\(encodeQueryValue(since))") }
        if let before = range.before { params.append("before=\(encodeQueryValue(before))") }
        params += ["limit=\(limit)", "offset=\(offset)"]
        return try await get(ListPage<EventRecord>.self, Self.sidecar("/api/events?\(params.joined(separator: "&"))"))
    }

    // MARK: Agent todos

    public func agentTodos(statuses: [TodoStatus]) async throws -> [AgentTodo] {
        let query = statuses.map { "status=\($0.rawValue)" }.joined(separator: "&")
        return try await get([AgentTodo].self, Self.sidecar("/api/todos\(query.isEmpty ? "" : "?\(query)")"))
    }

    public func setAgentTodoStatus(id: String, _ status: TodoStatus) async throws {
        try await send("PATCH", Self.sidecar("/api/todos/\(encodePathSegment(id))"),
                       body: .object(["status": .string(status.rawValue)]))
    }

    public func deleteAgentTodo(id: String) async throws {
        try await send("DELETE", Self.sidecar("/api/todos/\(encodePathSegment(id))"))
    }

    // MARK: Artifacts

    public func artifacts() async throws -> [ArtifactSummary] {
        try await get([ArtifactSummary].self, Self.sidecar("/api/artifacts"))
    }

    public func deleteArtifact(id: String) async throws {
        try await send("DELETE", Self.sidecar("/api/artifacts/\(encodePathSegment(id))"))
    }

    /// Deletes several at once. A POST, since some proxies drop a DELETE's body.
    public func deleteArtifacts(ids: [String]) async throws {
        try await send("POST", Self.sidecar("/api/artifacts/delete"),
                       body: .object(["ids": .array(ids.map(JSONValue.string))]))
    }

    // MARK: Projects

    public func projects() async throws -> [Project] {
        try await get([Project].self, Self.sidecar("/api/projects"))
    }

    public func project(id: String) async throws -> ProjectOverview {
        try await get(ProjectOverview.self, Self.sidecar("/api/projects/\(encodePathSegment(id))"))
    }

    public func setProjectStatus(id: String, _ status: ProjectStatus) async throws {
        try await send("PATCH", Self.sidecar("/api/projects/\(encodePathSegment(id))"),
                       body: .object(["status": .string(status.rawValue)]))
    }

    public func finishProjectItem(id: String) async throws {
        try await send("PATCH", Self.sidecar("/api/projects/items/\(encodePathSegment(id))"),
                       body: .object(["done": .bool(true)]))
    }
}
