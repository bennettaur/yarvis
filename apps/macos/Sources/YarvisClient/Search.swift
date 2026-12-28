// The client-side search the Automations and Sessions lists share.

/// True when every whitespace-separated word of `query` appears, ignoring case,
/// in one of `fields`. An empty query matches everything.
func searchMatches(_ query: String, _ fields: [String?]) -> Bool {
    let words = query.split(whereSeparator: \.isWhitespace)
    guard !words.isEmpty else { return true }
    let haystack = fields.compactMap { $0 }
    return words.allSatisfy { word in haystack.contains { $0.localizedCaseInsensitiveContains(word) } }
}
