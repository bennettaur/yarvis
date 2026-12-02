import Foundation

/// How much output SwiftTerm parses in one go on the main thread. A catch-up
/// frame after a reconnect can hold 1 MiB of scrollback, which takes seconds
/// to parse in one call and freezes the app meanwhile; in slices this size the
/// app handles typing and drawing between them.
public let terminalFeedSliceBytes = 32 * 1024

/// The byte ranges to feed `count` bytes in, in order. SwiftTerm keeps its
/// parser state and any partial UTF-8 sequence between feeds, so a cut can
/// fall anywhere, even inside an escape sequence or a character.
public func terminalFeedSlices(count: Int, size: Int = terminalFeedSliceBytes) -> [Range<Int>] {
    precondition(size > 0)
    return stride(from: 0, to: count, by: size).map { $0..<min($0 + size, count) }
}
