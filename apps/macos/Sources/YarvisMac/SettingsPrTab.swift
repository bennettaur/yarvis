import SwiftUI
import YarvisClient

/// Settings → PR review: the "Needs review" search, the review models, review prep and mutation testing.
struct SettingsPrTab: View {
    let client: YarvisClient

    var body: some View {
        VStack(alignment: .leading, spacing: 24) {
            PrReviewSearchSection(client: client)
            Divider()
            PrModelSection(client: client)
            Divider()
            ReviewPrepSection(client: client)
            Divider()
            MutationTestingSection(client: client)
        }
    }
}

private struct PrReviewSearchSection: View {
    let client: YarvisClient
    @State private var config: GhPrConfig?
    @State private var saving = false
    @State private var saved = false
    @State private var error: String?
    /// The lookback as typed; parsed on Save so Save sends what is on screen.
    @State private var days = ""
    private static let daysLabel = "\"Reviewing\" history"

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            if let config {
                form(config)
            } else if let error {
                Text("Couldn't load config: \(error)").foregroundStyle(.red)
            } else {
                ProgressView().controlSize(.small)
            }
        }
        .task {
            do { show(try await client.ghPrConfig()) } catch { self.error = error.localizedDescription }
        }
    }

    private func show(_ next: GhPrConfig) {
        config = next
        days = String(next.reviewingLookbackDays)
    }

    private func update(_ change: (inout GhPrConfig) -> Void) {
        guard var next = config else { return }
        change(&next)
        saved = false
        config = next
    }

    @ViewBuilder
    private func form(_ config: GhPrConfig) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("\"Needs review\" search").font(.headline)
            HStack(spacing: 0) {
                Text("A GitHub issue search, run as-is. See ").font(.caption).foregroundStyle(.secondary)
                Button("GitHub's search syntax") { openExternal(PrSettingsRules.searchDocs) }
                    .buttonStyle(.link).font(.caption)
                Text(".").font(.caption).foregroundStyle(.secondary)
            }
            TextField("\"Needs review\" search", text: Binding(
                get: { config.reviewQuery }, set: { q in update { $0.reviewQuery = q } }))
                .labelsHidden().textFieldStyle(.roundedBorder).font(.system(.body, design: .monospaced))
                .autocorrectionDisabled()
            HStack {
                ForEach(PrSettingsRules.presets, id: \.query) { preset in
                    Button(preset.label) { update { $0.reviewQuery = preset.query } }
                        .help(preset.hint)
                        .buttonStyle(.bordered)
                        .tint(config.reviewQuery == preset.query ? .accentColor : nil)
                        .controlSize(.small)
                }
            }
        }
        VStack(alignment: .leading, spacing: 6) {
            Text(Self.daysLabel).font(.headline)
            SettingsHint("How far back to look for PRs you've opened in yarvis, commented on, or reviewed.")
            HStack {
                TextField("Days", text: Binding(get: { days }, set: { d in
                    days = d
                    saved = false
                }))
                    .labelsHidden().textFieldStyle(.roundedBorder).frame(width: 70)
                Stepper("", value: Binding(get: { Int(days.trimmingCharacters(in: .whitespaces)) ?? config.reviewingLookbackDays },
                                           set: { d in
                                               days = String(d)
                                               update { $0.reviewingLookbackDays = d }
                                           }), in: 1...365)
                    .labelsHidden()
                Text("days")
            }
        }
        HStack {
            Button(saving ? "Saving…" : "Save") { Task { await save(config) } }
                .disabled(saving || config.reviewQuery.trimmingCharacters(in: .whitespaces).isEmpty)
            if saved { Text("Saved").font(.caption).foregroundStyle(.green) }
            if let error { Text(error).font(.caption).foregroundStyle(.red) }
        }
    }

    private func save(_ config: GhPrConfig) async {
        var trimmed = config
        trimmed.reviewQuery = config.reviewQuery.trimmingCharacters(in: .whitespacesAndNewlines)
        switch SettingsNumber.whole(days, label: Self.daysLabel) {
        case .success(let d): trimmed.reviewingLookbackDays = d
        case .failure(let problem):
            error = problem.message
            return
        }
        saving = true
        error = nil
        defer { saving = false }
        do {
            show(try await client.saveGhPrConfig(trimmed))
            saved = true
        } catch {
            self.error = error.localizedDescription
        }
    }
}

private struct PrModelSection: View {
    let client: YarvisClient
    @State private var config: [String: ModelSelection?] = [:]
    @State private var providers: [ProviderInfo] = []
    @State private var verification: VerificationRunConfig?
    @State private var rereview: RereviewRunConfig?
    @State private var error: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            SettingsSectionHeader(title: "Review models",
                                  blurb: "The model behind each AI feature in a pull request review.")
            SettingsCard {
                ForEach(PrSettingsRules.featureLabels, id: \.feature) { feature in
                    row(feature.label, feature.hint) {
                        ModelSelectionPicker(label: feature.label, selection: config[feature.feature] ?? nil,
                                             providers: providers) { picked in
                            Task { await save(feature.feature, picked) }
                        }
                    }
                }
                if let verification {
                    Divider()
                    row("Verification report",
                        "Runs on Claude Code, or the OpenCode or Pi harness picked below. With a budget set, the assistant asks before starting a report estimated over it.") {
                        VStack(alignment: .leading, spacing: 8) {
                            BudgetField(label: "Verification report", saved: verification.maxBudgetUsd,
                                        onError: { error = $0 }) { budget in
                                Task { await saveVerification(VerificationRunConfigPatch(maxBudgetUsd: budget)) }
                            }
                            if let startOnLink = verification.startOnLink {
                                Toggle("Start a report when a coding session links a pull request that has none", isOn: Binding(
                                    get: { startOnLink },
                                    set: { on in
                                        Task { await saveVerification(VerificationRunConfigPatch(startOnLink: on)) }
                                    }))
                                    .font(.caption)
                            }
                            VerificationChecks(value: verification) { patch in
                                Task { await saveVerification(patch) }
                            }
                            if let second = verification.secondOpinion {
                                Divider()
                                SecondOpinionSettings(value: verification, config: second) { patch in
                                    Task { await saveVerification(patch) }
                                }
                            }
                        }
                    }
                }
                if let rereview {
                    Divider()
                    row("What's changed",
                        "Re-review summary, on Claude Code. With a budget set, a summary estimated over it asks before it starts.") {
                        VStack(alignment: .leading, spacing: 6) {
                            HStack {
                                Picker("What's changed model", selection: Binding(
                                    get: { rereview.model },
                                    set: { m in Task { await saveRereview { try await $0.saveRereviewRunConfig(model: m) } } })) {
                                    ForEach(PrSettingsRules.verificationModels, id: \.self) {
                                        Text(PrSettingsRules.verificationModelLabel($0)).tag($0)
                                    }
                                }
                                .labelsHidden()
                                BudgetField(label: "What's changed", saved: rereview.maxBudgetUsd,
                                            onError: { error = $0 }) { budget in
                                    Task { await saveRereview { try await $0.saveRereviewRunConfig(maxBudgetUsd: budget) } }
                                }
                            }
                            Toggle("Start it when \"Since last review\" opens on changes it hasn't summarised",
                                   isOn: Binding(get: { rereview.autoStart }, set: { on in
                                       Task { await saveRereview { try await $0.saveRereviewRunConfig(autoStart: on) } }
                                   }))
                                .font(.caption)
                        }
                    }
                }
            }
            ErrorLine(text: error)
        }
        .task { await refresh() }
    }

    private func row<Content: View>(_ label: String, _ hint: String,
                                    @ViewBuilder _ content: () -> Content) -> some View {
        HStack(alignment: .top, spacing: 12) {
            VStack(alignment: .leading, spacing: 2) {
                Text(label).font(.callout)
                Text(hint).font(.caption).foregroundStyle(.tertiary).fixedSize(horizontal: false, vertical: true)
            }
            .frame(width: 150, alignment: .leading)
            content()
        }
    }

    private func refresh() async {
        do {
            async let saved = client.prModelConfig()
            async let catalog = client.chatProviders()
            async let run = client.verificationRunConfig()
            async let rerun = client.rereviewRunConfig()
            (config, providers, verification, rereview) = try await (saved, catalog, run, rerun)
            error = nil
        } catch {
            self.error = error.localizedDescription
        }
    }

    private func save(_ feature: String, _ selection: ModelSelection?) async {
        let previous = config[feature] ?? nil
        config[feature] = .some(selection)
        do {
            config = try await client.savePrModel(feature: feature, selection)
            error = nil
        } catch {
            // A selection left on screen next to an error would look saved when it wasn't.
            config[feature] = .some(previous)
            self.error = error.localizedDescription
        }
    }

    private func saveVerification(_ patch: VerificationRunConfigPatch) async {
        verification = verification.map(patch.applied)
        do {
            verification = try await client.saveVerificationRunConfig(patch)
            error = nil
        } catch {
            self.error = error.localizedDescription
            // Put back what is saved, so the failed change doesn't look saved.
            verification = (try? await client.verificationRunConfig()) ?? verification
        }
    }

    private func saveRereview(_ change: @escaping (YarvisClient) async throws -> RereviewRunConfig) async {
        do {
            rereview = try await change(client)
            error = nil
        } catch {
            self.error = error.localizedDescription
        }
    }
}

/// A dollar budget saved when the field loses focus or Return is pressed, so
/// a half-typed number isn't sent; one below the minimum is refused and put back.
/// Emptying it, like 0, is no budget.
private struct BudgetField: View {
    let label: String
    let saved: Double
    let onError: (String) -> Void
    let onSave: (Double) -> Void
    @State private var draft = ""

    var body: some View {
        HStack(spacing: 2) {
            Text("$").foregroundStyle(.secondary)
            TextField("\(label) budget in US dollars", text: $draft, prompt: Text("No budget"))
                .labelsHidden().textFieldStyle(.roundedBorder).frame(width: 80)
                .onSubmitOrBlur(draft, commit)
        }
        .onAppear { draft = PrSettingsRules.budgetText(saved) }
        .onChange(of: saved) { _, value in draft = PrSettingsRules.budgetText(value) }
    }

    private func commit() {
        switch PrSettingsRules.commitBudget(draft, saved: saved) {
        case .success(let budget)?: onSave(budget)
        case .failure(let problem)?:
            draft = PrSettingsRules.budgetText(saved)
            onError(problem.message)
        case nil: break
        }
    }
}

/// Each verification check's model and effort, and the harness the checks run with.
private struct VerificationChecks: View {
    let value: VerificationRunConfig
    let onSave: (VerificationRunConfigPatch) -> Void

    private static let builtin = "claude"

    var body: some View {
        let missing = value.harness.flatMap { id in value.harnesses.contains { $0.id == id } ? nil : id }
        let picked = value.harnesses.first { $0.id == (value.harness ?? Self.builtin) }
        let cli = PrSettingsRules.tierCliName(picked?.kind)
        VStack(alignment: .leading, spacing: 6) {
            if value.harnesses.count > 1 || missing != nil {
                Picker("Run the checks with", selection: Binding(
                    get: { value.harness ?? Self.builtin },
                    set: { id in
                        let harness: String? = id == Self.builtin ? nil : id
                        onSave(VerificationRunConfigPatch(harness: .some(harness)))
                    })) {
                    ForEach(value.harnesses, id: \.id) { Text($0.name).tag($0.id) }
                    if let missing { Text("\(missing) (no longer saved; checks fail)").tag(missing) }
                }
                .font(.caption)
            }
            if let picked, let cli, let kind = picked.kind {
                HarnessTierModels(cli: cli, kind: kind, harness: picked.id,
                                  models: value.harnessModels?[picked.id] ?? [:], onSave: onSave)
                    .id(picked.id)
            }
            SettingsHint((cli.map {
                "Each check's tier, which runs on the \($0) model above, and effort, which applies only to Claude Code."
            } ?? "Each check's Claude model and effort.")
                + " A run started from the checklist or the assistant can override them for that run.")
            Grid(alignment: .leading, horizontalSpacing: 8, verticalSpacing: 4) {
                ForEach((value.sectionDefaults ?? []).filter { $0.section != "secondOpinion" }, id: \.section) { check in
                    SectionRunRow(check: check, value: value, onSave: onSave)
                }
            }
        }
    }
}

/// One check's model and effort pickers, as a row of the grid around it.
private struct SectionRunRow: View {
    let check: VerificationRunConfig.SectionDefault
    let value: VerificationRunConfig
    let onSave: (VerificationRunConfigPatch) -> Void

    var body: some View {
        let saved = value.sections?[check.section] ?? RunChoice()
        GridRow {
            Text(check.label).font(.caption).foregroundStyle(.secondary)
            Picker("\(check.label) model", selection: Binding(
                get: { saved.model ?? "" },
                set: { m in save(check.section, RunChoice(model: m.isEmpty ? nil : m, effort: saved.effort)) })) {
                Text("Default (\(PrSettingsRules.verificationModelLabel(check.model)))").tag("")
                ForEach(PrSettingsRules.verificationModels, id: \.self) {
                    Text(PrSettingsRules.verificationModelLabel($0)).tag($0)
                }
            }
            Picker("\(check.label) effort", selection: Binding(
                get: { saved.effort ?? "" },
                set: { e in save(check.section, RunChoice(model: saved.model, effort: e.isEmpty ? nil : e)) })) {
                Text("Default (\(check.effort) effort)").tag("")
                ForEach(PrSettingsRules.verificationEfforts, id: \.self) { Text("\($0) effort").tag($0) }
            }
        }
        .labelsHidden()
        .controlSize(.small)
    }

    private func save(_ section: String, _ choice: RunChoice) {
        onSave(VerificationRunConfigPatch(sections: [section: choice]))
    }
}

/// The second opinion's own switch, harness and model. It judges what the
/// other checks found, so running on one of their models is called out.
private struct SecondOpinionSettings: View {
    let value: VerificationRunConfig
    let config: SecondOpinionConfig
    let onSave: (VerificationRunConfigPatch) -> Void

    var body: some View {
        let picked = value.harnesses.first { $0.id == config.harness }
        let missing = picked == nil ? config.harness : nil
        VStack(alignment: .leading, spacing: 6) {
            Toggle("Second opinion", isOn: Binding(
                get: { config.enabled },
                set: { onSave(VerificationRunConfigPatch(secondOpinionEnabled: $0)) }))
                .font(.caption)
            SettingsHint("Runs once the other checks have finished. It challenges what they found, folds away the low and medium findings it disproves, and looks for what they missed. It costs about as much as the risk check.")
            if config.enabled {
                if value.harnesses.count > 1 || missing != nil {
                    Picker("Run it with", selection: Binding(
                        get: { config.harness ?? "" },
                        set: { id in
                            let harness: String? = id.isEmpty ? nil : id
                            onSave(VerificationRunConfigPatch(secondOpinionHarness: .some(harness)))
                        })) {
                        Text("Same as the checks").tag("")
                        ForEach(value.harnesses, id: \.id) { Text($0.name).tag($0.id) }
                        if let missing { Text("\(missing) (no longer saved; the check fails)").tag(missing) }
                    }
                    .font(.caption)
                }
                // The checks' own harness has its models above.
                if let picked, picked.id != value.harness, let kind = picked.kind,
                   let cli = PrSettingsRules.tierCliName(kind) {
                    HarnessTierModels(cli: cli, kind: kind, harness: picked.id,
                                      models: value.harnessModels?[picked.id] ?? [:], onSave: onSave)
                        .id(picked.id)
                }
                if let check = value.sectionDefaults?.first(where: { $0.section == "secondOpinion" }) {
                    Grid(alignment: .leading, horizontalSpacing: 8, verticalSpacing: 4) {
                        SectionRunRow(check: check, value: value, onSave: onSave)
                    }
                }
                if let warning = secondOpinionSameModelText(value.secondOpinionSameModel ?? []) {
                    Text("\(warning) Pick another model or harness for a more independent view.")
                        .font(.caption).foregroundStyle(.orange)
                }
            }
        }
    }
}

/// The `provider/model` an OpenCode or Pi harness runs each tier on. A field
/// is saved when it loses focus, and only once it reads as `provider/model`.
private struct HarnessTierModels: View {
    let cli: String
    let kind: String
    let harness: String
    let models: [String: String]
    let onSave: (VerificationRunConfigPatch) -> Void
    @State private var drafts: [String: String] = [:]
    @FocusState private var editing: String?
    /// The tier and text last saved with Return, so leaving the field after it doesn't save again.
    @State private var submitted: (tier: String, draft: String)?

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            SettingsHint("\(cli) models for each tier, as provider/model. "
                + (kind == "pi" ? "Add :level (e.g. :high) for a thinking level" : "Add #variant (e.g. #high) for a reasoning effort")
                + ": the effort choices below don't apply to \(cli).")
            Grid(alignment: .leading, horizontalSpacing: 8, verticalSpacing: 4) {
                ForEach(PrSettingsRules.verificationModels, id: \.self) { tier in
                    let draft = drafts[tier] ?? ""
                    let trimmed = draft.trimmingCharacters(in: .whitespaces)
                    GridRow {
                        Text("\(PrSettingsRules.tierName(tier)) tier").font(.caption).foregroundStyle(.secondary)
                            .help(PrSettingsRules.tierHint(tier))
                        TextField("\(cli) model for the \(PrSettingsRules.tierName(tier)) tier",
                                  text: Binding(get: { draft }, set: { drafts[tier] = $0 }),
                                  prompt: Text("provider/model"))
                            .labelsHidden().textFieldStyle(.roundedBorder)
                            .focused($editing, equals: tier)
                            .onSubmit {
                                submitted = (tier, draft)
                                commit(tier)
                            }
                    }
                    if !trimmed.isEmpty && !PrSettingsRules.modelFitsHarness(kind: kind, trimmed) {
                        GridRow {
                            Color.clear.gridCellUnsizedAxes([.horizontal, .vertical])
                            Text("Not saved: write it as provider/model" + (kind == "pi" ? ", with :level rather than #variant" : ""))
                                .font(.caption).foregroundStyle(.red)
                        }
                    }
                }
            }
        }
        .onAppear { drafts = models }
        // Saved values replace the drafts, but never the one being typed in.
        .onChange(of: models) { _, saved in
            var next = saved
            if let editing, let typing = drafts[editing] { next[editing] = typing }
            drafts = next
        }
        .onChange(of: editing) { old, _ in
            if let old, !(submitted?.tier == old && submitted?.draft == drafts[old]) { commit(old) }
            submitted = nil
        }
    }

    private func commit(_ tier: String) {
        let draft = (drafts[tier] ?? "").trimmingCharacters(in: .whitespaces)
        if draft == (models[tier] ?? "") { return }
        if !draft.isEmpty && !PrSettingsRules.modelFitsHarness(kind: kind, draft) { return }
        var next = models
        next[tier] = draft.isEmpty ? nil : draft
        let harness = harness
        onSave(VerificationRunConfigPatch(harnessModels: [harness: next]))
    }
}

private struct ReviewPrepSection: View {
    let client: YarvisClient
    @State private var saved: Int?
    @State private var draft = ""
    @State private var error: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            SettingsSectionHeader(title: "Review prep", blurb: "Review prep checks out and verifies pull requests before you review them. Past this many ready or being prepared, further PRs wait in a backlog. A stack is prepared whole even past it.")
            SettingsCard {
                HStack(spacing: 12) {
                    Text(PrSettingsRules.maxReadyLabel).font(.callout)
                    TextField(PrSettingsRules.maxReadyLabel, text: $draft)
                        .labelsHidden().textFieldStyle(.roundedBorder).frame(width: 70)
                        .onSubmitOrBlur(draft) { commit() }
                        .disabled(saved == nil)
                }
            }
            ErrorLine(text: error)
        }
        .task {
            do { show(try await client.reviewPrepConfig()) } catch { self.error = error.localizedDescription }
        }
    }

    private func show(_ config: ReviewPrepConfig) {
        saved = config.maxReady
        draft = String(config.maxReady)
    }

    private func commit() {
        guard let saved else { return }
        switch PrSettingsRules.commitMaxReady(draft, saved: saved) {
        case .success(let value)?: Task { await save(value, previous: saved) }
        case .failure(let problem)?:
            draft = String(saved)
            error = problem.message
        case nil: break
        }
    }

    private func save(_ value: Int, previous: Int) async {
        do {
            show(try await client.saveReviewPrepConfig(ReviewPrepConfig(maxReady: value)))
            error = nil
        } catch {
            draft = String(previous)
            self.error = error.localizedDescription
        }
    }
}

private struct MutationTestingSection: View {
    let client: YarvisClient
    @State private var config = MutationTestingConfig.defaults
    @State private var drafts: [PrSettingsRules.MutationNumber: String] = [:]
    @State private var error: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            SettingsSectionHeader(title: "Mutation testing", blurb: "Claude Code plans small logic changes to a pull request's code; Yarvis applies each one, runs the tests in a sandbox and reports the ones they miss, which Claude Code then explains. Leave a budget empty for none; one you set is shown before a pass starts, and a pass that goes over it still finishes.")
            SettingsCard {
                Grid(alignment: .leading, horizontalSpacing: 12, verticalSpacing: 8) {
                    modelRow("Planning model", current: config.planningModel, key: "planningModel")
                    modelRow("Explanation model", current: config.explanationModel, key: "explanationModel")
                    ForEach(PrSettingsRules.MutationNumber.allCases, id: \.self) { field in
                        GridRow {
                            Text(field.label).font(.callout)
                            // Numbers save on Return or leaving the field, so a half-typed value isn't sent and refused.
                            TextField(field.label, text: Binding(get: { drafts[field] ?? "" }, set: { drafts[field] = $0 }),
                                      prompt: field.isBudget ? Text("No budget") : nil)
                                .labelsHidden().textFieldStyle(.roundedBorder).frame(width: 120)
                                .onSubmitOrBlur(drafts[field] ?? "") { commit(field) }
                        }
                    }
                }
            }
            ErrorLine(text: error)
        }
        .task {
            do {
                show(try await client.mutationTestingConfig())
                error = nil
            } catch {
                show(config)
                self.error = error.localizedDescription
            }
        }
    }

    private func modelRow(_ label: String, current: String?, key: String) -> some View {
        GridRow {
            Text(label).font(.callout)
            Picker(label, selection: Binding(get: { current ?? "" }, set: { picked in
                Task { await save([key: picked.isEmpty ? .null : .string(picked)]) }
            })) {
                Text("Claude Code's default").tag("")
                ForEach(PrSettingsRules.mutationModels(current: current), id: \.self) { Text($0).tag($0) }
            }
            .labelsHidden()
            .frame(width: 220)
        }
    }

    private func show(_ next: MutationTestingConfig) {
        config = next
        drafts = Dictionary(uniqueKeysWithValues: PrSettingsRules.MutationNumber.allCases.map {
            ($0, PrSettingsRules.text($0, in: next))
        })
    }

    private func commit(_ field: PrSettingsRules.MutationNumber) {
        switch PrSettingsRules.commit(drafts[field] ?? "", field, saved: config) {
        case .success(let value)?: Task { await save([field.rawValue: .number(value)]) }
        case .failure(let problem)?:
            show(config)
            error = problem.message
        case nil: break
        }
    }

    private func save(_ patch: [String: JSONValue]) async {
        do {
            show(try await client.saveMutationTestingConfig(patch))
            error = nil
        } catch {
            // Put the saved values back, so nothing on screen looks saved that wasn't.
            show(config)
            self.error = error.localizedDescription
        }
    }
}
