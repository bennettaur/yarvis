import Foundation

/// A workspace or review workspace the user has had open.
public struct RecentPlace: Codable, Sendable, Equatable, Hashable {
    public enum Kind: String, Codable, Sendable {
        case workspace, review
    }

    public var kind: Kind
    public var id: String

    public init(_ kind: Kind, id: String) {
        self.kind = kind
        self.id = id
    }
}

/// Enough to cover a working session's back-and-forth without growing forever.
public let maxRecentPlaces = 10

/// The places the user has had open, most recent first, so the quick switcher
/// can offer "back to where I just was" as its first row. As the web's
/// `recentPlaces.ts`.
public struct RecentPlaces: Sendable, Equatable {
    public private(set) var places: [RecentPlace] = []

    public init() {}

    /// Reads what `data` saved. An entry this build can't read is dropped.
    public init(data: Data?) {
        guard let data, let stored = try? JSONDecoder().decode([Entry].self, from: data) else { return }
        places = stored.compactMap(\.place)
    }

    public var data: Data? { try? JSONEncoder().encode(places) }

    public mutating func visit(_ place: RecentPlace) {
        places = Array(([place] + places.filter { $0 != place }).prefix(maxRecentPlaces))
    }

    /// Drops a place that no longer exists, such as an archived workspace.
    public mutating func forget(_ place: RecentPlace) {
        places.removeAll { $0 == place }
    }

    private struct Entry: Decodable {
        let place: RecentPlace?
        init(from decoder: Decoder) throws { place = try? RecentPlace(from: decoder) }
    }
}
