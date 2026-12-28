import SwiftUI
import YarvisClient

// Settings → Repositories: the web's `FactoryLinesSection` and
// `FactoryContainersSection`.

private let gridColumns = [GridItem(.adaptive(minimum: 190), alignment: .topLeading)]

private struct ChoicePicker: View {
    let label: String
    let choices: [(value: String, label: String)]
    @Binding var selection: String
    var available: [String]?

    var body: some View {
        LabeledField(label: label) {
            Picker(label, selection: $selection) {
                ForEach(FactoryLineRules.choices(choices, current: selection), id: \.value) { choice in
                    Text(choice.label).tag(choice.value)
                        .selectionDisabled(available.map { !$0.contains(choice.value) } ?? false)
                }
            }
            .labelsHidden()
        }
    }
}

/// How isolated a builder is, for a line or as a repo's floor.
struct IsolationPicker: View {
    let label: String
    var none: String?
    @Binding var selection: String

    var body: some View {
        ChoicePicker(label: label,
                     choices: (none.map { [(value: "", label: $0)] } ?? []) + FactoryLineRules.isolationChoices,
                     selection: $selection, available: [""] + FactoryLineRules.availableIsolation)
    }
}

private struct NumberField: View {
    let label: String
    @Binding var value: Int
    let range: ClosedRange<Int>

    var body: some View {
        LabeledField(label: label) {
            Stepper("\(value)", value: $value, in: range).accessibilityLabel(label)
        }
    }
}

// MARK: Lines

struct FactoryLinesCard: View {
    @State private var model: FactoryLinesModel
    let core: CoreSettings?
    let repos: [Repo]
    /// An import may have changed the repos' playbooks and protected paths.
    let onImported: () async -> Void

    init(client: YarvisClient, core: CoreSettings?, repos: [Repo], onImported: @escaping () async -> Void) {
        _model = State(initialValue: FactoryLinesModel(client: client))
        self.core = core
        self.repos = repos
        self.onImported = onImported
    }

    var body: some View {
        SettingsCard(title: "Factory lines",
                     help: "Every ticket the factory builds is queued on a line. A line names the repos it builds in, the harness its builder starts with, its priority in the queue, and how many of its tickets build at once: **hold** waits for a slot, **warn** starts anyway and shows the line over its limit. A line can only use a harness you let the assistant start. Only you can change lines; the assistant and the factory's own sessions can't.") {
            ErrorLine(text: model.error)
            // A refused save says the same in the error line.
            if model.error == nil { NoticeLine(text: model.form.unreadableMessage, color: .orange) }
            if model.form.needsReload || model.form.unreadableMessage != nil {
                Button("Discard my edits and reload") { Task { await model.reloadLines() } }
                    .controlSize(.small)
                    .disabled(model.busy)
            }
            NoticeLine(text: model.notice)
            if model.loaded { editor }
        }
        .task { await model.load() }
    }

    @ViewBuilder private var editor: some View {
        ForEach($model.form.drafts) { $draft in
            LineEditor(model: model, draft: $draft.onEdit(model.edited), core: core, repos: repos)
        }
        HStack {
            Button("Add line") { model.add() }
            Button(model.busy ? "Saving…" : "Save lines") { Task { await model.saveLines() } }
                .buttonStyle(.borderedProminent)
                .disabled(model.busy || model.form.unreadableMessage != nil)
        }
        Divider()
        Text("Factory-wide warning").font(.caption.weight(.medium)).foregroundStyle(.secondary)
        HStack(alignment: .bottom) {
            LabeledField(label: "Warn past this many building") {
                TextField("In-flight warning", text: $model.warning.onEdit(model.edited), prompt: Text("No warning"))
                    .labelsHidden()
                    .textFieldStyle(.roundedBorder)
                    .frame(width: 130)
                    .onChange(of: model.warning) { _, typed in
                        let digits = FactoryLineRules.digits(typed)
                        if digits != typed { model.warning = digits }
                    }
            }
            Button("Save warning") { Task { await model.saveWarning() } }.disabled(model.busy)
        }
        SettingsHint("Across every line. The Factory page shows the count in amber past it. Leave it empty for no warning.")
        Divider()
        FactoryConfigFileSection(client: model.client, hasUnsavedLines: model.form.hasEdits) {
            await model.load()
            await onImported()
        }
    }
}

private struct LineEditor: View {
    let model: FactoryLinesModel
    @Binding var draft: FactoryLineDraft
    let core: CoreSettings?
    let repos: [Repo]

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            LazyVGrid(columns: gridColumns, alignment: .leading, spacing: 10) {
                text("Name", $draft.line.name)
                text("Id", $draft.line.id, monospaced: true)
                ChoicePicker(label: "Priority", choices: FactoryLineRules.priorities.map { ($0, $0) },
                             selection: $draft.line.priority)
                ChoicePicker(label: "Harness",
                             choices: FactoryLineRules.harnessChoices(core, current: draft.line.harness).map { ($0.id, $0.name) },
                             selection: $draft.line.harness)
                IsolationPicker(label: "Builder isolation", selection: Binding(
                    get: { draft.line.builderIsolation ?? "host" }, set: { draft.line.builderIsolation = $0 }))
                ChoicePicker(label: "Container model credential", choices: FactoryLineRules.credentialChoices,
                             selection: $draft.credential)
                if draft.credential == "local" {
                    text("Local model URL", Binding(get: { draft.line.localModelUrl ?? "" },
                                                    set: { draft.line.localModelUrl = $0 }),
                         prompt: "http://127.0.0.1:11434")
                }
                NumberField(label: "Builds at once", value: $draft.line.inFlight.limit, range: FactoryLineRules.inFlightRange)
                ChoicePicker(label: "At the limit", choices: FactoryLineRules.atLimitChoices,
                             selection: $draft.line.inFlight.mode)
                NumberField(label: "Questions the planner may ask", value: $draft.line.maxQuestionRounds,
                            range: FactoryLineRules.questionRoundsRange)
                ChoicePicker(label: "Too vague to build", choices: FactoryLineRules.vagueChoices,
                             selection: $draft.line.onVague)
                ChoicePicker(label: "Criteria approval", choices: FactoryLineRules.criteriaApprovalChoices,
                             selection: $draft.line.gateA)
                ChoicePicker(label: "Split into tickets", choices: FactoryLineRules.breakdownChoices,
                             selection: Binding(get: { draft.line.breakdown ?? "whenTooBig" },
                                                set: { draft.line.breakdown = $0 }))
                ChoicePicker(label: "Ticket approval", choices: FactoryLineRules.ticketApprovalChoices,
                             selection: Binding(get: { draft.line.gateB ?? draft.line.gateA },
                                                set: { draft.line.gateB = $0 }))
                ChoicePicker(label: "Criteria checker", choices: FactoryLineRules.criteriaCheckerChoices,
                             selection: $draft.line.criteriaReview)
                ChoicePicker(label: "Final check", choices: FactoryLineRules.finalCheckChoices,
                             selection: Binding(get: { draft.line.finalCheck ?? "on" },
                                                set: { draft.line.finalCheck = $0 }))
                ChoicePicker(label: "Sign-off", choices: FactoryLineRules.signOffChoices,
                             selection: Binding(get: { draft.line.gateC ?? "auto" },
                                                set: { draft.line.gateC = $0 }))
                ChoicePicker(label: "File tickets in", choices: FactoryLineRules.trackerChoices,
                             selection: $draft.trackerKind)
                if draft.trackerKind == "azureBoards" {
                    text("Boards project", Binding(get: { draft.line.tracker?.project ?? "" },
                                                   set: { draft.line.tracker?.project = $0 }))
                    text("Work item type", Binding(get: { draft.line.tracker?.itemType ?? "" },
                                                   set: { draft.line.tracker?.itemType = $0 }))
                    text("Area path (optional)", Binding(get: { draft.line.tracker?.areaPath ?? "" },
                                                         set: { draft.line.tracker?.areaPath = $0.isEmpty ? nil : $0 }))
                }
                NumberField(label: "Checker rounds", value: $draft.line.criteriaReviewRounds,
                            range: FactoryLineRules.criteriaReviewRoundsRange)
                    .disabled(draft.line.criteriaReview == "skip")
                NumberField(label: "PR fix rounds", value: $draft.line.fixRounds, range: FactoryLineRules.fixRoundsRange)
                ChoicePicker(label: "Merge", choices: FactoryLineRules.mergeChoices, selection: $draft.line.merge)
            }
            if draft.line.merge == "auto" {
                SettingsHint("Yarvis marks the PR ready and merges it as you. A PR its review sent to you, or one in a repo that builds as the GitHub App or is in Azure DevOps, still waits for you.")
            }
            if draft.criteriaUnchecked {
                Text("With the checker off and gate A automatic, the build follows whatever criteria the planner writes from the ticket, so whoever writes the ticket defines the spec.")
                    .font(.caption).foregroundStyle(.orange)
            }
            LabeledField(label: "Repos") {
                FlowLayout(spacing: 12) {
                    ForEach(repos) { repo in repoToggle(repo.id, repo.fullName) }
                    ForEach(draft.missingRepos(repos), id: \.self) { id in
                        repoToggle(id, "missing repo \(id.prefix(8))").foregroundStyle(.orange)
                    }
                }
            }
            FeederEditor(model: model, draft: $draft, repos: repos)
            HStack {
                Spacer()
                Button("Delete line", role: .destructive) { model.remove(draft.id) }.controlSize(.small)
            }
        }
        .padding(12)
        .overlay(RoundedRectangle(cornerRadius: 8).stroke(.quaternary))
    }

    private func text(_ label: String, _ text: Binding<String>, prompt: String = "", monospaced: Bool = false) -> some View {
        LabeledField(label: label) {
            TextField(label, text: text, prompt: Text(prompt))
                .labelsHidden()
                .textFieldStyle(.roundedBorder)
                .font(monospaced ? .system(.body, design: .monospaced) : .body)
        }
    }

    private func repoToggle(_ id: String, _ name: String) -> some View {
        Toggle(isOn: Binding(get: { draft.line.repos.contains(id) }, set: { _ in draft.toggleRepo(id) })) {
            Text(verbatim: name)
        }
        .toggleStyle(.checkbox)
    }
}

/// Whether the line feeds itself from a repo's open issues, and whose.
private struct FeederEditor: View {
    let model: FactoryLinesModel
    @Binding var draft: FactoryLineDraft
    let repos: [Repo]

    @State private var login = ""
    @State private var lookupError: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("FEEDER").font(.caption).foregroundStyle(.secondary)
            let on = draft.line.feeder != nil
            Toggle("Keep this line queued from a repo's open issues, oldest first",
                   isOn: Binding(get: { on }, set: { draft.setFeeder(on: $0) }))
                .toggleStyle(.checkbox)
                .disabled(!on && !draft.canTurnFeederOn)
            if !on, !draft.canTurnFeederOn {
                Text("Add a repo to this line first: the feeder reads one of the line's repos.")
                    .font(.caption).foregroundStyle(.orange)
            }
            if let feeder = draft.line.feeder { fields(feeder) }
        }
    }

    @ViewBuilder private func fields(_ feeder: FactoryLineFeeder) -> some View {
        let lineRepos = repos.filter { draft.line.repos.contains($0.id) }
        let unknown = lineRepos.contains { $0.id == feeder.repo } ? []
            : [(value: feeder.repo, label: "Pick one of the line's repos")]
        LazyVGrid(columns: gridColumns, alignment: .leading, spacing: 10) {
            ChoicePicker(label: "Issues from", choices: unknown + lineRepos.map { ($0.id, $0.fullName) },
                         selection: Binding(get: { feeder.repo }, set: { draft.line.feeder?.repo = $0 }))
            NumberField(label: "Keep queued",
                        value: Binding(get: { feeder.keepQueued }, set: { draft.line.feeder?.keepQueued = $0 }),
                        range: FactoryLineRules.keepQueuedRange)
            LabeledField(label: "Opened by (GitHub user ids)") {
                TextField("Author ids", text: $draft.authorsText).labelsHidden().textFieldStyle(.roundedBorder)
                    .font(.system(.body, design: .monospaced))
            }
            LabeledField(label: "Only with labels") {
                TextField("Feeder labels", text: $draft.labelsText, prompt: Text("Any"))
                    .labelsHidden().textFieldStyle(.roundedBorder)
            }
        }
        HStack(alignment: .bottom) {
            LabeledField(label: "Add a login's id") {
                TextField("GitHub login", text: $login).labelsHidden().textFieldStyle(.roundedBorder).frame(width: 160)
                    .onSubmit(lookUp)
            }
            Button("Look up", action: lookUp).disabled(loginIsBlank)
            ErrorLine(text: lookupError)
        }
        let confirm = draft.line.confirmFed ?? true
        Toggle("Ask me before building each fed ticket",
               isOn: Binding(get: { confirm }, set: { draft.line.confirmFed = $0 }))
            .toggleStyle(.checkbox)
        if !confirm {
            Text("Fed tickets will be built without you reading them. A builder or any session using your GitHub login can open an issue the feeder can't tell from yours, and it would be built unattended. The labels above are the only thing choosing what gets built. Tickets already waiting for Start keep waiting.")
                .font(.caption).foregroundStyle(.red)
                .padding(8)
                .overlay(RoundedRectangle(cornerRadius: 5).stroke(.red.opacity(0.5)))
        }
        SettingsHint("The feeder skips an issue anyone else opened, edited, renamed or labelled, one moved here from another repo, and one a heads-down pass, specialist, scheduled task or unconfirmed chat turn opened or edited through Yarvis. It can't tell an issue you filed from one a builder session filed with your GitHub login, which is why it asks first unless you turn that off. It never feeds an issue that already had a run on this line.")
    }

    private var loginIsBlank: Bool { login.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }

    private func lookUp() {
        guard !loginIsBlank else { return }
        lookupError = nil
        Task {
            lookupError = await model.lookUp(login, for: draft.id)
            if lookupError == nil { login = "" }
        }
    }
}

// MARK: Containers

struct FactoryContainersCard: View {
    @State private var model: FactoryContainersModel
    let repos: [Repo]

    init(client: YarvisClient, repos: [Repo]) {
        _model = State(initialValue: FactoryContainersModel(client: client))
        self.repos = repos.filter { $0.containerBuilds == true }
    }

    var body: some View {
        SettingsCard(title: "Container builders",
                     help: "Container builders run in a Linux VM through Apple's `container` CLI, from a base image and a layer per repo that Yarvis builds here. A repo's layer runs its container setup script and fetches its dependencies from its default branch, with the network on.") {
            ErrorLine(text: model.error)
            if let status = model.status {
                ForEach(status.runtime.facts, id: \.label) { ContainerFact(label: $0.label, value: $0.value) }
                ForEach(status.runtime.problems, id: \.self) {
                    Text(verbatim: "• \($0)").font(.caption).foregroundStyle(.orange).textSelection(.enabled)
                }
                let ready = status.runtime.problems.isEmpty
                ContainerImageRow(model: model, title: "Base image", repoId: nil,
                                  image: status.image(repoId: nil), canBuild: ready)
                if repos.isEmpty {
                    SettingsHint("No repo builds in a container yet, so there are no repo layers.")
                }
                ForEach(repos) { repo in
                    ContainerImageRow(model: model, title: repo.fullName, repoId: repo.id,
                                      image: status.image(repoId: repo.id), canBuild: ready)
                }
            }
        }
        .task { await model.load() }
        .task(id: model.isBuilding) { await model.followBuild() }
    }
}

private struct ContainerFact: View {
    let label: String
    let value: String

    var body: some View {
        HStack(alignment: .top) {
            Text(label).foregroundStyle(.secondary).frame(width: 130, alignment: .leading)
            Text(verbatim: value).textSelection(.enabled)
        }
        .font(.caption)
    }
}

private struct ContainerImageRow: View {
    let model: FactoryContainersModel
    let title: String
    /// Nil for the base image.
    let repoId: String?
    let image: ContainerImage?
    let canBuild: Bool

    @State private var busy = false
    @State private var error: String?
    @State private var freshness: ContainerImageFreshness?
    @State private var output: ContainerImageOutput?

    var body: some View {
        let building = image?.isBuilding ?? false
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                VStack(alignment: .leading, spacing: 2) {
                    Text(verbatim: title)
                    Text(ContainerImage.statusText(image)).font(.caption).foregroundStyle(.secondary)
                }
                Spacer()
                Group {
                    Button("Check") { act { freshness = try await model.client.checkContainerImage(repoId: repoId) } }
                    Button("Rebuild") {
                        act {
                            try await model.client.rebuildContainerImage(repoId: repoId)
                            freshness = nil
                            await model.load()
                        }
                    }
                }
                .controlSize(.small)
                .disabled(!canBuild || busy || building)
            }
            if let tag = image?.tag { ContainerFact(label: "Image", value: tag) }
            if let commit = image?.baseCommit { ContainerFact(label: "Built from", value: String(commit.prefix(12))) }
            if let finishedAt = image?.finishedAt { ContainerFact(label: "Finished", value: memoryDateTime(finishedAt)) }
            if let freshness { SettingsHint(freshness.text) }
            if image?.status == "failed" { Text("The last build failed.").font(.caption).foregroundStyle(.red) }
            ErrorLine(text: error).font(.caption)
            if image?.finishedAt != nil, !building { buildOutput }
        }
        .padding(10)
        .overlay(RoundedRectangle(cornerRadius: 8).stroke(.quaternary))
        // Output read for one build is stale once another finishes.
        .onChange(of: image?.finishedAt) { output = nil }
    }

    @ViewBuilder private var buildOutput: some View {
        if let output {
            ErrorLine(text: output.error).font(.caption)
            if !output.output.isEmpty {
                ScrollView {
                    Text(verbatim: output.output)
                        .font(.system(.caption, design: .monospaced))
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                .frame(maxHeight: 256)
            }
        } else {
            Button("Show build output") { act { output = try await model.client.containerImageOutput(repoId: repoId) } }
                .buttonStyle(.link)
                .font(.caption)
                .disabled(busy)
        }
    }

    private func act(_ action: @escaping @MainActor () async throws -> Void) {
        busy = true
        error = nil
        Task {
            do { try await action() } catch { self.error = error.localizedDescription }
            busy = false
        }
    }
}
