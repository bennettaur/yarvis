import Foundation

/// The page ids Cmd-1 to Cmd-9 open, in order, given the sidebar's top pages
/// in nav order. As the web's `tabShortcutDigit`: Review takes no digit, so
/// the pages after it keep their numbers, and only the first nine get one.
public func digitShortcutPageIds(_ topPageIds: [String]) -> [String] {
    Array(topPageIds.filter { $0 != "review" }.prefix(9))
}
