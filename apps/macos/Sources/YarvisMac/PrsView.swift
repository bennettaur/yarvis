import SwiftUI
import YarvisClient

/// The PRs page: a provider's lists, or one PR's detail.
struct PrsView: View {
    @Bindable var model: PrsModel
    @FocusState private var listFocused: Bool

    var body: some View {
        Group {
            if model.probeComplete && model.available.isEmpty {
                noProvider
            } else if let detail = model.detail {
                PrsDetailView(model: model, detail: detail)
                    .id(detail.ref.key)
            } else {
                lists
            }
        }
        .onAppear { model.appeared() }
        .onChange(of: model.mergeQueue.state.listReloads) { model.reloadLists() }
    }

    private var problems: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let text = githubProblemMessage(model.githubProbe) { Text(text).foregroundStyle(.orange) }
            if let text = azureSetupMessage(model.azureProbe) { Text(text).foregroundStyle(.orange) }
        }
        .font(.callout)
        .textSelection(.enabled)
    }

    private var noProvider: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 8) {
                problems
                Text(noPrProviderMessage).foregroundStyle(.secondary)
                // A probe that threw couldn't reach the provider at all, which is a
                // different fix from adding a token.
                if let unreachable = model.githubProbeError ?? model.azureProbeError {
                    Text(unreachable).foregroundStyle(.red).textSelection(.enabled)
                }
            }
            .padding(24)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }

    private var lists: some View {
        ScrollViewReader { proxy in
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    HStack {
                        if model.visibleProviders.count > 1 {
                            Picker("Provider", selection: Binding(get: { model.provider }, set: { model.selectProvider($0) })) {
                                ForEach(model.visibleProviders) { Text($0.label).tag($0) }
                            }
                            .pickerStyle(.segmented)
                            .labelsHidden()
                            .fixedSize()
                        }
                        Spacer()
                        if model.refreshing > 0 || model.reviewingLoading { ProgressView().controlSize(.small) }
                    }
                    problems
                    if let review = model.review {
                        PrLocatorField(model: review, actionLabel: "Open") { model.open($0) }
                    }
                    PrRecentlyViewed(model: model)
                    tabBar
                    if model.tab != .filters || model.filterSearch.activeId != nil {
                        TextField("Filter by title, repo, author or #number", text: $model.listFilter)
                            .textFieldStyle(.roundedBorder)
                            .frame(maxWidth: 360)
                            .help("Narrow the list. ↑ and ↓ pick a PR, Return opens it.")
                            // Return hands the keys to the list, on the first match when none is picked.
                            .onSubmit {
                                model.ensureSelection()
                                listFocused = true
                            }
                    }
                    tabContent
                    if let error = loadError {
                        HStack(spacing: 8) {
                            Text(error).foregroundStyle(.red).textSelection(.enabled)
                            Button("Retry", action: retry).controlSize(.small)
                        }
                    }
                    if let error = model.actionError {
                        Text(error).foregroundStyle(.red).textSelection(.enabled)
                    }
                }
                .padding(24)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .focusable()
            .focusEffectDisabled()
            .focused($listFocused)
            .onKeyPress(keys: [.upArrow, .downArrow, .return], phases: .down, action: handleListKey)
            .onChange(of: model.selectedKey) { _, key in
                guard let key else { return }
                withAnimation(nil) { proxy.scrollTo(key) }
            }
            .onAppear {
                listFocused = true
                if let key = model.selectedKey { proxy.scrollTo(key, anchor: .center) }
            }
        }
        // Runs again on closing a PR, so the one just left is at the top.
        .onAppear { model.loadRecent() }
    }

    /// ↑ and ↓ pick a row, Return opens it; left to a text box that has the keyboard.
    private func handleListKey(_ press: KeyPress) -> KeyPress.Result {
        guard !isEditingText() else { return .ignored }
        switch press.key {
        case .upArrow: model.moveSelection(by: -1)
        case .downArrow: model.moveSelection(by: 1)
        default: return model.openSelected() ? .handled : .ignored
        }
        return .handled
    }

    /// The Reviewing tab's own failure shows only on that tab.
    private var loadError: String? {
        model.tab == .reviewing ? model.reviewingError : model.listsError
    }

    private func retry() {
        if model.tab == .reviewing { model.loadReviewing() } else { model.reloadLists() }
    }

    private var tabBar: some View {
        HStack(spacing: 4) {
            ForEach(model.tabs) { tab in
                let count: Int? = switch tab {
                case .mine: model.currentLists.mine.count
                case .review: model.currentLists.review.count
                default: nil
                }
                Button {
                    model.selectTab(tab)
                } label: {
                    HStack(spacing: 5) {
                        Text(tab.label)
                        if let count { Text("\(count)").font(.caption).foregroundStyle(.tertiary) }
                    }
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .overlay(alignment: .bottom) {
                        Rectangle().fill(model.tab == tab ? Color.accentColor : .clear).frame(height: 2)
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .foregroundStyle(model.tab == tab ? .primary : .secondary)
            }
            Spacer()
        }
        .overlay(alignment: .bottom) { Divider() }
    }

    @ViewBuilder
    private var tabContent: some View {
        switch model.tab {
        case .mine:
            if model.showsMergeQueue { MergeQueueSection(model: model) }
            PrGroupedList(model: model, prs: model.filtered(model.currentLists.mine))
        case .review:
            PrGroupedList(model: model, prs: model.filtered(model.currentLists.review))
        case .reviewing:
            if let list = model.reviewing {
                PrReviewingHalf(model: model, title: "In progress", items: list.inProgress,
                                open: $model.reviewingInProgressOpen)
                PrReviewingHalf(model: model, title: "Complete", items: list.complete,
                                open: $model.reviewingCompleteOpen)
            } else if model.reviewingError == nil {
                Text(model.reviewingLoading ? "Loading…" : "Nothing to show.").foregroundStyle(.secondary)
            }
        case .filters:
            PrFiltersTab(model: model)
        }
    }
}

/// The Omni PullRequests widget: the PRs page with a model of its own, so
/// browsing in the widget doesn't move the page's provider, tab or open PR.
struct OmniPrsWidget: View {
    @Environment(AppModel.self) private var app
    @State private var model: PrsModel?

    var body: some View {
        Group {
            if let model { PrsView(model: model) }
        }
        .onAppear {
            guard model == nil, let client = app.client, let mergeQueue = app.mergeQueue else { return }
            model = PrsModel(app: app, client: client, mergeQueue: mergeQueue, persistsPlace: false)
        }
    }
}

/// The last few PRs opened, for jumping back between reviews.
private struct PrRecentlyViewed: View {
    @Bindable var model: PrsModel

    /// A provider with no working credentials can't open its PRs.
    private var prs: [RecentPr] { model.recent.filter { model.available.contains($0.ref.prProvider) } }

    var body: some View {
        if !prs.isEmpty {
            DisclosureGroup(isExpanded: Binding(get: { !model.recentCollapsed },
                                                set: { model.recentCollapsed = !$0 })) {
                VStack(spacing: 0) {
                    ForEach(Array(prs.enumerated()), id: \.element.ref.key) { i, pr in
                        if i > 0 { Divider() }
                        Button {
                            model.openRecent(pr)
                        } label: {
                            HStack(spacing: 10) {
                                Text(pr.title).lineLimit(1)
                                Spacer(minLength: 8)
                                Text("\(pr.ref.displayRepo)#\(String(pr.ref.number))")
                                    .font(.caption).foregroundStyle(.secondary)
                            }
                            .padding(.horizontal, 12)
                            .padding(.vertical, 6)
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain)
                        .disabled(model.openingRecent)
                    }
                }
                .background(.quaternary.opacity(0.3), in: RoundedRectangle(cornerRadius: 10))
                .padding(.top, 6)
            } label: {
                HStack(spacing: 6) {
                    ReviewSectionTitle("Recently viewed")
                    Text("(\(prs.count))").font(.caption).foregroundStyle(.tertiary)
                }
            }
        }
        if let error = model.recentError {
            Text(error).foregroundStyle(.red).textSelection(.enabled)
        }
    }
}

/// PRs under foldable repo headers, newest first, each stack nested under its bottom PR.
struct PrGroupedList: View {
    let model: PrsModel
    let prs: [PrSummary]
    /// A note for a row, by PR url, such as the user's own verdict.
    var notes: [String: String] = [:]

    var body: some View {
        if prs.isEmpty {
            Text("None.").foregroundStyle(.secondary)
        } else {
            VStack(alignment: .leading, spacing: 16) {
                ForEach(groupPrsByRepo(prs), id: \.repo) { group in
                    section(group.repo, group.prs)
                }
            }
        }
    }

    private func section(_ repo: String, _ prs: [PrSummary]) -> some View {
        let collapsed = model.isCollapsed(repo)
        return VStack(alignment: .leading, spacing: 6) {
            Button {
                model.toggleCollapsed(repo)
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: collapsed ? "chevron.right" : "chevron.down").font(.caption2)
                        .foregroundStyle(.tertiary)
                    Text(repo).font(.callout.weight(.medium))
                    Text("(\(prs.count))").font(.caption).foregroundStyle(.tertiary)
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            if !collapsed {
                VStack(spacing: 0) {
                    let items = nestStacks(prs)
                    ForEach(Array(items.enumerated()), id: \.offset) { i, item in
                        if i > 0 { Divider() }
                        PrListRow(model: model, pr: item.pr, note: notes[item.pr.url], layersAbove: item.layers.count)
                        ForEach(Array(item.layers.enumerated()), id: \.offset) { _, layer in
                            Divider()
                            PrListRow(model: model, pr: layer, note: notes[layer.url], isStackLayer: true)
                        }
                    }
                }
                .background(.quaternary.opacity(0.3), in: RoundedRectangle(cornerRadius: 10))
                .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(Color.secondary.opacity(0.2)))
            }
        }
    }
}

private struct PrListRow: View {
    let model: PrsModel
    let pr: PrSummary
    let note: String?
    var layersAbove = 0
    var isStackLayer = false
    @State private var hovering = false

    var body: some View {
        let starred = model.isStarred(pr)
        HStack(spacing: 10) {
            if isStackLayer { Text("↳").foregroundStyle(.tertiary) }
            Button {
                model.toggleStarFromList(pr)
            } label: {
                Text("★").foregroundStyle(starred ? Color.yellow : Color.secondary.opacity(0.5))
            }
            .buttonStyle(.plain)
            .help(starred ? "Unstar" : "Star")
            VStack(alignment: .leading, spacing: 2) {
                Text(pr.title).lineLimit(1).help(pr.title)
                Text(subtitle).font(.caption).foregroundStyle(.secondary).lineLimit(1).help(subtitle)
            }
            Spacer(minLength: 8)
            if layersAbove > 0 {
                Chip(text: "stack of \(layersAbove + 1)", color: .indigo, help: "The PRs below are stacked on this one")
            }
            if pr.draft {
                Chip(text: "draft", help: "Draft: the author hasn't marked this PR ready for review")
            }
            if let badge = prRowBadge(model.rowStatus[pr.ref.key]) {
                Chip(text: badge.text, color: Self.color(badge.tone), help: badge.help)
            } else if let failure = model.rowStatusFailures[pr.ref.key] {
                Chip(text: "CI unknown", help: "Couldn't read this PR's checks: \(failure.message)")
            }
            Text(relativeTime(pr.updatedAt)).font(.caption).foregroundStyle(.tertiary)
                .help("Updated \(pr.updatedAt)")
            Button {
                openExternal(pr.url)
            } label: {
                Text("↗")
            }
            .buttonStyle(.plain)
            .foregroundStyle(.secondary)
            .help("Open externally")
        }
        .padding(.vertical, 9)
        .padding(.leading, isStackLayer ? 34 : 12)
        .padding(.trailing, 12)
        .background(rowBackground)
        .contentShape(Rectangle())
        // The arrow keys scroll to the selection by this id.
        .id(pr.ref.key)
        .onHover { hovering = $0 }
        .onTapGesture { model.open(pr) }
        .onAppear { model.loadRowStatus(pr) }
        .contextMenu {
            Button("Open") { model.open(pr) }
            Button("Open externally") { openExternal(pr.url) }
            Button("Copy link") { copyToPasteboard(pr.url) }
            Divider()
            Button(model.isStarred(pr) ? "Unstar" : "Star") { model.toggleStarFromList(pr) }
            if model.review != nil {
                Button("Open in review workspace") { model.openInReviewWorkspaceFromList(pr) }
            }
        }
    }

    private var rowBackground: Color {
        if model.selectedKey == pr.ref.key { return Color.accentColor.opacity(0.15) }
        return hovering ? Color.secondary.opacity(0.08) : .clear
    }

    private var subtitle: String {
        var text = "#\(pr.ref.number) · \(pr.author) · opened \(relativeTime(pr.createdAt))"
        if let note { text += " · \(note)" }
        return text
    }

    static func color(_ tone: PrRowBadge.Tone) -> Color {
        switch tone {
        case .failing: return .red
        case .running: return .orange
        case .passing: return .green
        }
    }
}

/// One half of Reviewing: work still owed, or work that has landed.
private struct PrReviewingHalf: View {
    let model: PrsModel
    let title: String
    let items: [PrInvolvement]
    @Binding var open: Bool

    var body: some View {
        DisclosureGroup(isExpanded: $open) {
            PrGroupedList(model: model, prs: model.filtered(items.map(\.summary)), notes: involvementNotes(items))
                .padding(.top, 8)
        } label: {
            HStack(spacing: 6) {
                ReviewSectionTitle(title)
                Text("(\(items.count))").font(.caption).foregroundStyle(.tertiary)
            }
        }
    }
}

/// Saved searches: run one, delete one, or add one.
private struct PrFiltersTab: View {
    @Bindable var model: PrsModel

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            switch model.provider {
            case .github:
                chips(model.currentLists.githubFilters, name: \.name, run: model.runGithubFilter) {
                    try await model.deleteGithubFilter($0)
                }
                HStack {
                    TextField("Filter name", text: $model.newGithubFilterName)
                        .frame(width: 140)
                        .help("Name for the new saved filter")
                    TextField("is:open is:pr ...", text: $model.newGithubFilterQuery)
                        .help("GitHub search query for the new saved filter")
                    Button("Add", action: model.addGithubFilter)
                }
                .textFieldStyle(.roundedBorder)
            case .azure:
                chips(model.currentLists.azureFilters, name: \.name, run: model.runAzureFilter) {
                    try await model.deleteAzureFilter($0)
                }
                HStack {
                    TextField("Filter name", text: $model.newAzureFilterName)
                        .frame(width: 140)
                        .help("Name for the new saved filter")
                    Picker("Scope", selection: $model.newAzureFilterScope) {
                        ForEach(AzureScope.allCases, id: \.self) { Text($0.label).tag($0) }
                    }
                    .labelsHidden()
                    .fixedSize()
                    .help("Which pull requests the new saved filter lists")
                    TextField("Project (optional)", text: $model.newAzureFilterProject)
                        .help("Azure DevOps project to limit the new saved filter to (optional)")
                    Button("Add", action: model.addAzureFilter)
                }
                .textFieldStyle(.roundedBorder)
            }
            if let error = model.filterSearch.addError {
                Text(error).foregroundStyle(.red).textSelection(.enabled)
            }
            if let error = model.filterSearch.error {
                Text(error).foregroundStyle(.red).textSelection(.enabled)
            } else if let message = model.filterSearch.message {
                Text(message).foregroundStyle(.secondary)
            } else if let results = model.filterSearch.results {
                PrGroupedList(model: model, prs: model.filtered(results))
            }
        }
    }

    private func chips<F: Identifiable & Sendable>(_ filters: [F], name: KeyPath<F, String>,
                                                   run: @escaping (F) -> Void,
                                                   delete: @escaping @MainActor (F) async throws -> Void) -> some View
    where F.ID == String {
        WrapLayout(spacing: 8) {
            ForEach(filters) { filter in
            let active = model.filterSearch.activeId == filter.id
            HStack(spacing: 4) {
                Button(filter[keyPath: name]) { run(filter) }
                    .buttonStyle(.plain)
                    .fontWeight(active ? .medium : nil)
                    .foregroundStyle(active ? Color.accentColor : .primary)
                    .accessibilityAddTraits(active ? .isSelected : [])
                Button {
                    Task { try? await delete(filter) }
                } label: {
                    Text("✕")
                }
                .buttonStyle(.plain)
                .foregroundStyle(.secondary)
                .help("Delete this saved filter")
            }
            .font(.caption)
            .padding(.horizontal, 8)
            .padding(.vertical, 4)
            .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(Color.secondary.opacity(0.3)))
            }
        }
    }
}
