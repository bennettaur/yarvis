import Foundation

/// Where a prompt sits on the Agent Field.
public struct FieldPromptSlot: Equatable, Sendable {
    public var x: Double
    public var y: Double
    public var width: Double
    public var height: Double

    func overlaps(_ other: FieldPromptSlot) -> Bool {
        x < other.x + other.width && other.x < x + width && y < other.y + other.height && other.y < y + height
    }
}

/// The web's `promptLayout.ts`: places the Agent Field's prompts somewhere
/// random, but on screen and never overlapping.
///
/// Each prompt gets the full slot it may grow into, so one that loads more
/// content later can't reach its neighbour. A prompt keeps its slot for as
/// long as that is on screen. The rest get a random free cell of a grid, and a
/// random spot within it, in the order of `keys`. Those that don't fit are
/// left out, and wait for room.
public func layoutFieldPrompts(
    keys: [String], previous: [String: FieldPromptSlot], width fieldWidth: Double, height fieldHeight: Double,
    random: () -> Double = { Double.random(in: 0..<1) }
) -> [String: FieldPromptSlot] {
    let maxWidth = 420.0, maxHeight = 400.0, margin = 16.0, gap = 16.0
    // Less than this and a permission prompt's buttons would show without the command they answer for.
    let minWidth = 260.0, minHeight = 300.0
    // Leaves room above the prompts for the count of those still waiting.
    let top = 40.0
    let areaWidth = fieldWidth - 2 * margin
    let areaHeight = fieldHeight - top - margin
    guard areaWidth >= minWidth, areaHeight >= minHeight else { return [:] }

    var slots: [String: FieldPromptSlot] = [:]
    for key in keys {
        if let slot = previous[key], slot.x + slot.width <= margin + areaWidth, slot.y + slot.height <= top + areaHeight {
            slots[key] = slot
        }
    }

    let width = min(maxWidth, areaWidth)
    let height = min(maxHeight, areaHeight)
    let columns = Int((areaWidth + gap) / (width + gap))
    let rows = Int((areaHeight + gap) / (height + gap))
    let cellWidth = (areaWidth - gap * Double(columns - 1)) / Double(columns)
    let cellHeight = (areaHeight - gap * Double(rows - 1)) / Double(rows)
    let cells = (0..<rows).flatMap { row in
        (0..<columns).map { column in
            FieldPromptSlot(x: margin + Double(column) * (cellWidth + gap), y: top + Double(row) * (cellHeight + gap),
                            width: cellWidth, height: cellHeight)
        }
    }
    for key in keys where slots[key] == nil {
        let free = cells.filter { cell in !slots.values.contains { cell.overlaps($0) } }
        guard !free.isEmpty else { break }
        let cell = free[Int(random() * Double(free.count))]
        slots[key] = FieldPromptSlot(x: (cell.x + random() * (cell.width - width)).rounded(.down),
                                     y: (cell.y + random() * (cell.height - height)).rounded(.down),
                                     width: width, height: height)
    }
    return slots
}

extension AttentionItem {
    /// Whether the Agent Field shows the item as a prompt to answer. A merge
    /// held for review feedback has its own pop-up over every page.
    public var isFieldPrompt: Bool {
        (kind == "question" || isHookPermission || isHeadsDown) && mergeReview(of: self) == nil
    }

    /// Changes when the item is raised again, so a hidden prompt comes back for a new ask.
    public var fieldPromptVersion: String { "\(id)@\(updatedAt)" }
}

/// The items the Agent Field shows as prompts, oldest first, since that one
/// has waited longest. One open in a sheet is left out: the heads-down sheet
/// walks through every heads-down question, so it leaves out all of those.
public func fieldPromptItems(_ items: [AttentionItem], hidden: Set<String>, answeringId: String?,
                             headsDownOpen: Bool) -> [AttentionItem] {
    items
        .filter {
            $0.isFieldPrompt && !hidden.contains($0.fieldPromptVersion) && $0.id != answeringId
                && !(headsDownOpen && $0.isHeadsDown)
        }
        .sorted { $0.seq < $1.seq }
}
