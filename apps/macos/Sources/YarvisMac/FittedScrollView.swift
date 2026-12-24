import AppKit
import SwiftUI

/// Room left in a sheet for its header and footer, outside the scrolling body.
private let sheetChromeAllowance: CGFloat = 200

/// The most a sheet's scrolling body may take: 85% of the screen, as the web
/// caps its dialogs, less room for the sheet's header and footer.
@MainActor
func sheetBodyMaxHeight() -> CGFloat {
    let screen = NSScreen.main?.visibleFrame.height ?? 800
    return max(200, screen * 0.85 - sheetChromeAllowance)
}

/// A vertical scroll view as tall as its content, up to `maxHeight`, so a
/// short sheet stays compact and a long one scrolls instead of being cut off.
struct FittedScrollView<Content: View>: View {
    var maxHeight: CGFloat
    /// Gives up height when its container is shorter, so what sits beside it stays on screen.
    var shrinks = false
    @ViewBuilder var content: Content
    @State private var contentHeight: CGFloat = 0

    var body: some View {
        ScrollView {
            content.onGeometryChange(for: CGFloat.self) { $0.size.height } action: { contentHeight = $0 }
        }
        .frame(minHeight: shrinks ? 0 : min(contentHeight, maxHeight), maxHeight: min(contentHeight, maxHeight))
    }
}
