import SwiftUI
import YarvisClient

/// How often to see whether the In progress list is due a reload.
private let wipCheckInterval: Duration = .seconds(60)

/// The attention bar.
struct AttentionView: View {
    let model: AttentionModel
    @Environment(AppModel.self) private var app
    @State private var filter: AttentionCategory?
    /// On until turned off, as on the web, and kept between launches.
    @AppStorage("attention.groupByCategory") private var groupByCategory = true

    private var sections: [AttentionSection] {
        arrangeAttention(model.groups, groupByCategory: groupByCategory, filter: filter)
    }

    var body: some View {
        List {
            if let alarms = app.alarms, !alarms.ringing.isEmpty {
                AlarmRingingSection(model: alarms) {
                    app.section = .alarms
                }
            }
            if !model.approvals.isEmpty {
                SwiftUI.Section("Approvals") {
                    ForEach(model.approvals) { a in
                        ApprovalRow(approval: a, listed: model.approvals) { model.answer(a, approve: $0, allowForSecs: $1) }
                    }
                }
            }
            SwiftUI.Section {
                filterBar
                if let error = model.error {
                    // An empty list after a failed read isn't "nothing needs you".
                    HStack(alignment: .firstTextBaseline) {
                        Text(error).foregroundStyle(.red).textSelection(.enabled)
                        Spacer()
                        Button("Retry") { model.retry() }
                    }
                } else if sections.isEmpty {
                    Text(attentionEmptyText(filter: filter)).foregroundStyle(.secondary)
                }
                ForEach(sections) { section in
                    if let category = section.category {
                        HStack {
                            Text(category.label)
                            Spacer()
                            Text("\(section.groups.count)")
                        }
                        .font(.caption.weight(.medium))
                        .foregroundStyle(.secondary)
                    }
                    ForEach(section.groups) { group in
                        if group.items.count == 1 {
                            row(group)
                        } else {
                            DisclosureGroup {
                                ForEach(group.items) { item in row(item) }
                            } label: {
                                groupLabel(group)
                            }
                        }
                    }
                }
            } header: {
                sectionHeader("Needs you now", count: model.groups.count)
            }
            AttentionWipSection(model: model)
        }
        .task {
            model.reloadWip()
            while !Task.isCancelled {
                do { try await Task.sleep(for: wipCheckInterval) } catch { return }
                if NSApp.isActive { model.reloadWipIfStale() }
            }
        }
    }

    /// Narrows the list to one category and turns category grouping on or
    /// off. Every category is offered, with its count, so the bar doesn't
    /// jump as items come and go.
    private var filterBar: some View {
        let counts = countByCategory(model.groups)
        return HStack {
            Picker("Category", selection: $filter) {
                Text("All").tag(AttentionCategory?.none)
                ForEach(AttentionCategory.allCases) { category in
                    Text("\(category.label) \(counts[category] ?? 0)").tag(AttentionCategory?.some(category))
                }
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            Toggle("Group", isOn: $groupByCategory)
                .toggleStyle(.checkbox)
        }
        .font(.caption)
    }

    /// A lone item's row. A lone note shows whole and offers Mark read.
    private func row(_ group: AttentionGroup) -> some View {
        row(group.lead, note: group.marksRead)
    }

    private func row(_ item: AttentionItem, note: Bool = false) -> some View {
        HStack(alignment: .top) {
            AttentionKindIcon(kind: item.kind)
            VStack(alignment: .leading, spacing: 2) {
                titleLine(item)
                if let body = item.body {
                    Text(body).lineLimit(note ? nil : 3).foregroundStyle(.secondary)
                }
                timestamp(item)
            }
            Spacer()
            // A note still opens where it points, as its web row does.
            Button(actionLabel(item)) { model.open(item) }
            if note {
                Button("Mark read") { model.markRead(item) }
            } else {
                Button { model.dismiss(item) } label: { Image(systemName: "xmark") }
                    .buttonStyle(.borderless)
                    .help("Dismiss")
            }
        }
        .padding(.vertical, 2)
    }

    /// A group's collapsed row: its most urgent item, a count, and a dismiss for the lot.
    private func groupLabel(_ group: AttentionGroup) -> some View {
        HStack(alignment: .top) {
            AttentionKindIcon(kind: group.lead.kind)
            VStack(alignment: .leading, spacing: 2) {
                titleLine(group.lead)
                Text("\(group.items.count) items").font(.caption).foregroundStyle(.secondary)
                timestamp(group.lead)
            }
            Spacer()
            Button(actionLabel(group.lead)) { model.open(group.lead) }
            Button { model.dismiss(group) } label: { Image(systemName: "xmark") }
                .buttonStyle(.borderless)
                .help("Dismiss all \(group.items.count)")
        }
        .padding(.vertical, 2)
    }

    private func titleLine(_ item: AttentionItem) -> some View {
        HStack(spacing: 6) {
            Text(item.title).bold()
            if let risk = item.riskLevel { RiskBadge(risk: risk) }
        }
    }

    @ViewBuilder
    private func timestamp(_ item: AttentionItem) -> some View {
        let ago = attentionAgo(item.createdAt)
        if !ago.isEmpty { Text(ago).font(.caption2).foregroundStyle(.tertiary) }
    }

    private func sectionHeader(_ label: String, count: Int) -> some View {
        HStack {
            Text(label)
            Spacer()
            Text("\(count)").foregroundStyle(.tertiary)
        }
    }

    private func actionLabel(_ item: AttentionItem) -> String {
        if item.kind == "question" { return "Answer" }
        if item.isHookPermission { return "Review" }
        return "Open"
    }
}

struct AttentionKindIcon: View {
    let kind: String

    var body: some View {
        Image(systemName: symbol).frame(width: 18).help(attentionKindHint(kind) ?? "")
    }

    private var symbol: String {
        switch kind {
        case "permission": return "lock"
        case "question": return "questionmark.bubble"
        case "error": return "exclamationmark.triangle"
        case "completed": return "checkmark.circle"
        case "idle": return "hourglass"
        default: return "bell"
        }
    }
}

/// A verification report's risk level, in words as well as colour, as the
/// web's `RiskBadge`.
struct RiskBadge: View {
    let risk: RiskLevel

    var body: some View {
        Text(risk.label)
            .font(.caption2.weight(.medium))
            .padding(.horizontal, 5)
            .padding(.vertical, 1)
            .foregroundStyle(color)
            .background(color.opacity(0.15), in: RoundedRectangle(cornerRadius: 4))
            .overlay(RoundedRectangle(cornerRadius: 4).strokeBorder(color.opacity(0.5)))
            .help("The risk the PR's verification report assessed")
    }

    private var color: Color {
        switch risk {
        case .high: return .red
        case .medium: return .orange
        case .low: return .green
        }
    }
}
