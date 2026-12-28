import CoreGraphics
import Foundation

// MARK: - Agent team teammates (server `workspaces/teammates.rs`)

/// An agent team's teammate in a tmux pane. A nil field is one nothing has
/// reported. The rules and wording match the web's `WorkspaceTeammates.tsx`.
public struct Teammate: Decodable, Sendable, Equatable, Identifiable {
    /// Its terminal's session id.
    public var id: String
    public var name: String?
    /// Someone has it scrolled back in tmux, where typing here does nothing.
    public var scrolledInTmux: Bool
    /// Nil for a kind this build doesn't know.
    public var work: WorkKind?
    public var lastAction: String?
    public var model: String?

    private enum CodingKeys: String, CodingKey { case id, name, scrolledInTmux, work, lastAction, model }

    public init(from decoder: Decoder) throws {
        let values = try decoder.container(keyedBy: CodingKeys.self)
        id = try values.decode(String.self, forKey: .id)
        name = try values.decodeIfPresent(String.self, forKey: .name)
        scrolledInTmux = try values.decode(Bool.self, forKey: .scrolledInTmux)
        work = try values.decodeIfPresent(String.self, forKey: .work).flatMap(WorkKind.init(rawValue:))
        lastAction = try values.decodeIfPresent(String.self, forKey: .lastAction)
        model = try values.decodeIfPresent(String.self, forKey: .model)
    }

    public var displayName: String { name ?? "Teammate" }

    public var status: String {
        [work?.label ?? "No activity reported yet", lastAction, model]
            .compactMap(\.self).filter { !$0.isEmpty }.joined(separator: " · ")
    }
}

public struct Teammates: Decodable, Sendable, Equatable {
    public var teammates: [Teammate]
    /// A team is running, but the server has no tmux to show it with.
    public var tmuxMissing: Bool

    /// What to say when there is no one to show.
    public var emptyMessage: String {
        tmuxMissing
            ? "An agent team is running, but the Yarvis server can't find tmux to show it with. Install tmux on the server's machine."
            : "No agent team found in this workspace. Teammates that Claude Code starts in split panes show up here. That takes \"teammateMode\": \"tmux\" in its settings."
    }
}

extension YarvisClient {
    public func workspaceTeammates(_ id: String) async throws -> Teammates {
        try await get(Teammates.self, Self.sidecar("/api/workspaces/\(encodePathSegment(id))/teammates"))
    }
}

/// True for a teammate's terminal. tmux decides its size, so a client shows the
/// size the server sends and never asks for one.
public func isTeammateSession(_ id: String) -> Bool { id.hasPrefix("ws-teammate:") }

/// How a card is shown when it isn't its usual size.
public enum TeammateCardState: Sendable, Equatable {
    /// Only its header.
    case folded
    /// Across the whole tab.
    case wide

    /// The state after pressing the button for `to`: pressed again, it goes back.
    public static func toggled(_ current: TeammateCardState?, to: TeammateCardState) -> TeammateCardState? {
        current == to ? nil : to
    }
}

/// Where the teammates' cards go.
public struct TeammateCardLayout: Sendable, Equatable {
    public static let widthRange: ClosedRange<Double> = 280...1200
    public static let widthStep = 20.0
    public static let defaultWidth = 520.0
    static let gap: CGFloat = 12

    public var frames: [CGRect]
    public var size: CGSize

    /// `cardWidth` is each card's width in a row, and the narrowest one may get
    /// in the grid. `height` measures a card at the width it is given.
    public init(count: Int, width: CGFloat, cardWidth: CGFloat, row: Bool, isWide: (Int) -> Bool,
                height: (Int, CGFloat) -> CGFloat) {
        let gap = Self.gap
        var frames: [CGRect] = []
        if row {
            var x: CGFloat = 0
            for i in 0..<count {
                let w = isWide(i) ? width : cardWidth
                frames.append(CGRect(x: x, y: 0, width: w, height: height(i, w)))
                x += w + gap
            }
        } else {
            let narrowest = min(cardWidth, width)
            let columns = narrowest > 0 ? max(1, Int((width + gap) / (narrowest + gap))) : 1
            let columnWidth = max(0, (width - gap * CGFloat(columns - 1)) / CGFloat(columns))
            var (column, y, lineHeight) = (0, CGFloat(0), CGFloat(0))
            func nextLine() {
                y += lineHeight + gap
                (column, lineHeight) = (0, 0)
            }
            for i in 0..<count {
                let wide = isWide(i)
                if column > 0, wide || column == columns { nextLine() }
                let w = wide ? width : columnWidth
                let h = height(i, w)
                frames.append(CGRect(x: CGFloat(column) * (columnWidth + gap), y: y, width: w, height: h))
                lineHeight = max(lineHeight, h)
                column = wide ? columns : column + 1
            }
        }
        self.frames = frames
        size = CGSize(width: frames.map(\.maxX).max() ?? 0, height: frames.map(\.maxY).max() ?? 0)
    }
}

/// Below this, text scaled to fit a card can't be read, so the card scrolls instead.
public let minimumScaledTerminalFontSize = 6.0

/// The font size at which `cols` columns fill `width`, up to `largest`, the size
/// the user reads at. `cellWidth` gives a cell's drawn width at a font size.
public func terminalFontSizeToFit(width: Double, cols: Int, largest: Double,
                                  cellWidth: (Double) -> Double) -> Double {
    var tenths = Int((largest * 10).rounded(.down))
    let smallest = Int(minimumScaledTerminalFontSize * 10)
    // Drawn cells snap to whole pixels, so each size is tried rather than worked out.
    while tenths > smallest, Double(cols) * cellWidth(Double(tenths) / 10) > width { tenths -= 1 }
    return Double(max(tenths, smallest)) / 10
}
