import Foundation

/// The page ids Cmd-1 to Cmd-9 open, in order, given the sidebar's top pages
/// in nav order. As the web's `tabShortcutDigit`: Review, Reflect and Factory
/// take no digit, so the pages after them keep their numbers, and only the first nine
/// get one.
public func digitShortcutPageIds(_ topPageIds: [String]) -> [String] {
    Array(topPageIds.filter { !["review", "reflect", "factory"].contains($0) }.prefix(9))
}

/// One row of the keyboard shortcuts window: the chord as it reads on screen
/// (such as "⌘⇧]") and what it does.
public struct ShortcutRow: Sendable, Equatable {
    public let keys: String
    public let description: String

    public init(_ keys: String, _ description: String) {
        self.keys = keys
        self.description = description
    }
}

/// A titled section of the keyboard shortcuts window, such as "Terminal".
public struct ShortcutGroup: Sendable, Equatable {
    public let title: String
    public let shortcuts: [ShortcutRow]

    public init(title: String, shortcuts: [ShortcutRow]) {
        self.title = title
        self.shortcuts = shortcuts
    }
}

/// Every shortcut the Mac app answers to, grouped and worded as the web's
/// cheat sheet (`src/components/shell/shortcuts.ts`) and
/// `docs/features/keyboard-shortcuts.md`. The web's Find on page, hold-Cmd
/// rail labels and machine-wide hotkeys aren't in the Mac app, so they're
/// left out; ⌘⇧A, ⌘, ⌘⇧U and ⌘. are the Mac app's own menu shortcuts.
/// A shortcut added to a handler goes here too, or the Help menu's list
/// leaves it out.
public let macShortcutGroups: [ShortcutGroup] = [
    ShortcutGroup(title: "Navigation", shortcuts: [
        ShortcutRow("⌘1", "Jump to the first view in the rail (2…9 for the rest)"),
        ShortcutRow("⌘⇧]", "Next view"),
        ShortcutRow("⌘⇧[", "Previous view"),
        ShortcutRow("⌘K", "Quick switcher: find a workspace, review or view (Enter right away goes back)"),
        ShortcutRow("⌘⇧A", "Open or close the attention bar"),
        ShortcutRow("⌘,", "Open Settings"),
        ShortcutRow("⌘⇧U", "Show the web UI"),
        ShortcutRow("⌘/", "Show this cheat sheet"),
    ]),
    ShortcutGroup(title: "Terminal", shortcuts: [
        ShortcutRow("⌘T", "New terminal tab"),
        ShortcutRow("⌘W", "Close the tab (asks first if something is running)"),
        ShortcutRow("⌘D", "Split the pane to the right"),
        ShortcutRow("⌘⇧D", "Split the pane below"),
        ShortcutRow("⌘\\", "Show the workspace tab beside the others, or on the other side"),
        ShortcutRow("⌘=", "Larger terminal text"),
        ShortcutRow("⌘-", "Smaller terminal text"),
        ShortcutRow("⌘0", "Reset terminal text size"),
        ShortcutRow("⇧Return", "New line in Claude Code, instead of submitting"),
    ]),
    ShortcutGroup(title: "Review", shortcuts: [
        ShortcutRow("⌃Tab", "Next tab (⌃⇧Tab for the previous one)"),
        ShortcutRow("⌘⌥→", "Next tab (← for the previous one)"),
        ShortcutRow("⌘W", "Close the tab"),
        ShortcutRow("⌘\\", "Move the tab to the other side"),
        ShortcutRow("⌥J", "Next changed file (⌥K for the previous one)"),
        ShortcutRow("⌥N", "Next finding or draft (⌥P for the previous one)"),
        ShortcutRow("⌥A", "Accept the draft, or agree with the finding"),
        ShortcutRow("⌥X", "Drop the draft, or reject the finding"),
        ShortcutRow("⌥R", "Reword the draft, or change the finding's rating"),
        ShortcutRow("⌥V", "Mark the file viewed and open the next one"),
        ShortcutRow("⌥O", "Open the Decision"),
        ShortcutRow("⌘F", "Find in the diff or file tab"),
    ]),
    ShortcutGroup(title: "Chat and approvals", shortcuts: [
        ShortcutRow("Return", "Send, or queue the message while a reply is running"),
        ShortcutRow("⇧Return", "New line"),
        ShortcutRow("⌘.", "Stop the reply"),
        ShortcutRow("A / D", "Approve / deny the tool call in the approval bar"),
    ]),
    ShortcutGroup(title: "Editor", shortcuts: [
        ShortcutRow("⌘S", "Save the file back to the worktree"),
    ]),
]
