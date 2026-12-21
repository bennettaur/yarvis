import Foundation

/// Cap on the screen context Omni Chat sends, as the web's
/// `omniChatContext.ts` keeps it: under the server's 8,000, so a large
/// snapshot is cut here instead of the server refusing the turn.
public let omniChatContextLimit = 7000

/// What Omni Chat says about the page the user is on, in the web's
/// `[source] summary` form. The Mac app's pages only name themselves, as
/// the web's tabs without a detailed description do.
public func omniChatTabContext(pageTitle: String) -> String? {
    formatOmniChatContext("[tab] Viewing the \(pageTitle) tab")
}

/// Cuts a rendered context to `omniChatContextLimit` characters, marking
/// the cut as the web does. Nil for an empty one, which sends no context.
public func formatOmniChatContext(_ rendered: String) -> String? {
    guard !rendered.isEmpty else { return nil }
    guard rendered.count > omniChatContextLimit else { return rendered }
    return String(rendered.prefix(omniChatContextLimit)) + "\n…[context truncated]"
}
