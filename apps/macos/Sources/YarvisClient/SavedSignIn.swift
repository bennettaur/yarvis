import Foundation

/// The server and token to sign back in with at launch. Nil when nothing
/// usable is saved, or when a connection is already up: a second launch task
/// must not replace it and start a second set of event streams.
/// `token` reads the saved token for a server, and isn't called when connected.
public func savedSignInToRestore(connected: Bool, savedServer: String?,
                                 token: (URL) -> String?) -> (server: URL, token: String)? {
    guard !connected, let savedServer, let url = try? parseServerURL(savedServer),
          let saved = token(url) else { return nil }
    return (url, saved)
}
