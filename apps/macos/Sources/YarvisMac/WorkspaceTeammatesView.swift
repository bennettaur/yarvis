import AppKit
import SwiftUI
import YarvisClient

/// The workspace's agent team: each teammate's real terminal in a card. tmux
/// decides a terminal's columns and rows, so a wider card means bigger text.
struct WorkspaceTeammatesView: View {
    let model: WorkspaceDetailModel
    @AppStorage("teammates.row") private var row = false
    @AppStorage("teammates.cardWidth") private var cardWidth = TeammateCardLayout.defaultWidth

    var body: some View {
        content.task { await model.watchTeammates() }
    }

    @ViewBuilder private var content: some View {
        if let team = model.teammates {
            if team.teammates.isEmpty {
                message(team.emptyMessage)
            } else {
                VStack(spacing: 0) {
                    controls
                    Divider()
                    if let error = TerminalAppearance.shared.saveError {
                        Text(error).font(.caption).foregroundStyle(.red).padding(6)
                    }
                    cards(team.teammates)
                }
            }
        } else if let error = model.teammatesError {
            message(error).foregroundStyle(.red)
        } else {
            HStack(spacing: 8) {
                ProgressView().controlSize(.small)
                Text("Loading teammates…").foregroundStyle(.secondary)
            }
            .padding(16)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        }
    }

    private func message(_ text: String) -> some View {
        Text(text)
            .foregroundStyle(.secondary)
            .textSelection(.enabled)
            .padding(16)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
    }

    private var controls: some View {
        HStack(spacing: 12) {
            Picker("Layout", selection: $row) {
                Text("Grid").tag(false)
                Text("Row").tag(true)
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .fixedSize()
            // The slider's own step would draw a tick for every one.
            Slider(value: Binding(
                get: { cardWidth },
                set: { cardWidth = ($0 / TeammateCardLayout.widthStep).rounded() * TeammateCardLayout.widthStep }),
                   in: TeammateCardLayout.widthRange) { Text("Card size") }
                .frame(maxWidth: 220)
            Spacer()
        }
        .controlSize(.small)
        .padding(.horizontal, 10)
        .padding(.vertical, 6)
    }

    private func cards(_ teammates: [Teammate]) -> some View {
        GeometryReader { geo in
            // Always leaves room for a scroll bar that takes some: one that came
            // and went would change the cards' width, and so their height.
            let bar = NSScroller.preferredScrollerStyle == .legacy
                ? NSScroller.scrollerWidth(for: .regular, scrollerStyle: .legacy) : 0
            let states = teammates.map { model.page?.teammateCards[$0.id] }
            ScrollView(row ? [.horizontal, .vertical] : .vertical) {
                TeammateCards(width: max(0, geo.size.width - 24 - bar), cardWidth: cardWidth, row: row,
                              wide: states.map { $0 == .wide }) {
                    ForEach(teammates) { TeammateCard(model: model, teammate: $0) }
                }
                .padding(12)
                .frame(minWidth: geo.size.width - bar, minHeight: geo.size.height, alignment: .topLeading)
            }
        }
    }
}

private struct TeammateCards: Layout {
    let width: CGFloat
    let cardWidth: CGFloat
    let row: Bool
    let wide: [Bool]

    private func place(_ subviews: Subviews) -> TeammateCardLayout {
        TeammateCardLayout(count: subviews.count, width: width, cardWidth: cardWidth, row: row,
                           isWide: { wide.indices.contains($0) && wide[$0] },
                           height: { subviews[$0].sizeThatFits(ProposedViewSize(width: $1, height: nil)).height })
    }

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        place(subviews).size
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        for (subview, frame) in zip(subviews, place(subviews).frames) {
            subview.place(at: CGPoint(x: bounds.minX + frame.minX, y: bounds.minY + frame.minY),
                          proposal: ProposedViewSize(frame.size))
        }
    }
}

private struct TeammateCard: View {
    let model: WorkspaceDetailModel
    let teammate: Teammate
    @State private var controller: TerminalController?

    private var state: TeammateCardState? { model.page?.teammateCards[teammate.id] }
    private var name: String { teammate.displayName }

    var body: some View {
        let (folded, wide) = (state == .folded, state == .wide)
        let focused = !folded && controller?.serverSized?.focused == true
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 6) {
                Button { toggle(.folded) } label: {
                    HStack(spacing: 4) {
                        Image(systemName: folded ? "chevron.right" : "chevron.down")
                            .font(.caption2).foregroundStyle(.secondary)
                        Text(name).fontWeight(.medium)
                        Text(teammate.status).foregroundStyle(.secondary).truncationMode(.tail)
                        Spacer(minLength: 0)
                    }
                    .lineLimit(1)
                    .contentShape(Rectangle())
                }
                .help(teammate.status)
                .accessibilityLabel("\(name), \(teammate.status)")
                .accessibilityValue(folded ? "Folded" : "Open")
                Button { toggle(.wide) } label: {
                    Image(systemName: wide ? "arrow.down.right.and.arrow.up.left"
                        : "arrow.up.left.and.arrow.down.right")
                        .foregroundStyle(.secondary)
                }
                .help(wide ? "Shrink" : "Full width")
                .accessibilityLabel(wide ? "Shrink \(name)" : "Show \(name) at full width")
            }
            .buttonStyle(.plain)
            .font(.caption)
            .padding(.horizontal, 8)
            .padding(.vertical, 5)
            .background(Color.secondary.opacity(0.12))
            if !folded {
                if teammate.scrolledInTmux {
                    Text("Scrolled back in a tmux window. Typing here does nothing until that window leaves scrollback (press q there).")
                        .font(.caption)
                        .foregroundStyle(.orange)
                        .fixedSize(horizontal: false, vertical: true)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 4)
                }
                // Gone while folded, which detaches and leaves the teammate running.
                terminal
                    .onAppear(perform: attach)
                    .onDisappear(perform: detach)
            }
        }
        .clipShape(RoundedRectangle(cornerRadius: 8))
        .overlay {
            RoundedRectangle(cornerRadius: 8)
                .strokeBorder(focused ? Color.accentColor : Color.secondary.opacity(0.3))
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel(name)
    }

    private var terminal: some View {
        VStack(alignment: .leading, spacing: 0) {
            if let problem = controller?.serverSized?.problem {
                Text(problem)
                    .font(.caption)
                    .foregroundStyle(.red)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
                    .padding(8)
            }
            if let controller, let view = controller.view as? ServerSizedTerminalView,
               let grid = controller.serverSized?.grid {
                ServerSizedTerminalHost(controller: controller, terminal: view, grid: grid,
                                        largestFontSize: TerminalAppearance.shared.size) {
                    TerminalAppearance.shared.step($0, app: model.app, client: model.client)
                }
                .id(ObjectIdentifier(controller))
                // Whole pixels per cell can leave a strip the text doesn't reach.
                .background(Color(nsColor: TerminalAppearance.shared.background))
            } else if controller?.serverSized?.problem == nil {
                ProgressView().controlSize(.small).padding(12)
            }
        }
        .frame(maxWidth: .infinity, alignment: .topLeading)
    }

    private func toggle(_ to: TeammateCardState) {
        model.page?.teammateCards[teammate.id] = TeammateCardState.toggled(state, to: to)
    }

    private func attach() {
        guard controller == nil else { return }
        controller = TerminalController(app: model.app, client: model.client, sessionId: teammate.id)
    }

    private func detach() {
        controller?.stop()
        controller = nil
    }
}
