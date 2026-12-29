import SwiftUI
import YarvisClient

/// Settings → Repositories, as the web's `ReposSection`, `AgentSection`
/// (with `AgentHarnessesField`), the factory sections, `TerminalSection` and
/// `DiskSection`.
struct SettingsReposTab: View {
    @State private var model: ReposTabModel

    init(settings: SettingsModel) {
        _model = State(initialValue: ReposTabModel(settings: settings))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            Text("Repositories").font(.title2.bold())
            ReposCard(model: model)
            AgentCard(model: model)
            FactoryLinesCard(client: model.client, core: model.core, repos: model.repos,
                             onImported: model.refreshRepos)
            FactoryContainersCard(client: model.client, repos: model.repos)
            TerminalsCard(model: model)
            DiskCard(model: model)
        }
        .task { await model.load() }
        .onDisappear { model.stop() }
    }
}

// MARK: Repos

private struct ReposCard: View {
    @Bindable var model: ReposTabModel

    var body: some View {
        SettingsCard(title: "Repositories",
                     help: "Repos that Workspaces can cut worktrees from. The setup script runs in each new worktree; the run script is the command that starts the service for testing.",
                     accessory: {
                         if model.draft == nil { Button("Add repo") { model.beginNew() }.controlSize(.small) }
                     }) {
            ErrorLine(text: model.reposError)
            if model.draft != nil { RepoEditor(model: model) }
            if model.repos.isEmpty && model.draft == nil {
                Text("No repositories registered.").font(.caption).foregroundStyle(.secondary)
            }
            ForEach(model.repos) { r in
                if model.draft?.id != r.id { RepoCard(model: model, repo: r) }
            }
        }
        .disabled(model.savingRepo)
        .confirmationDialog("Remove this repo from the registry? Existing clones on disk are left alone.",
                            isPresented: Binding(get: { model.deleting != nil }, set: { if !$0 { model.deleting = nil } }),
                            presenting: model.deleting) { r in
            Button("Remove", role: .destructive) { Task { await model.delete(r) } }
        }
    }
}

private struct RepoEditor: View {
    @Bindable var model: ReposTabModel

    private func field<T>(_ key: WritableKeyPath<ReposRules.Draft, T>, _ fallback: T) -> Binding<T> {
        Binding(get: { model.draft?[keyPath: key] ?? fallback }, set: { model.draft?[keyPath: key] = $0 })
    }

    var body: some View {
        let tracker = model.draft?.trackerProvider ?? ""
        VStack(alignment: .leading, spacing: 10) {
            LabeledField(label: "Clone URL") {
                TextField("", text: field(\.cloneUrl, ""), prompt: Text("git@github.com:owner/repo.git")).textFieldStyle(.roundedBorder)
            }
            LabeledField(label: "Display name (optional)") {
                TextField("", text: field(\.name, ""), prompt: Text("defaults to the repo name")).textFieldStyle(.roundedBorder)
            }
            script("Setup script", "Runs in each new worktree (e.g. install deps).", "bun install", field(\.setupScript, ""))
            script("Run script", "Command to start the service for testing.", "bun run dev", field(\.runScript, ""))
            script("Env template",
                   "One variable per line: KEY=op://vault/item/field is read from 1Password when you press Fill in a workspace, and KEY=value is written as it is. Plain values are saved and shown like any other setting, so use a reference for anything secret.",
                   "PORT=3000\nAPI_KEY=op://Dev/my-service/api-key", field(\.envTemplate, ""))
            ForEach(model.envWarnings) { w in
                Text("Line \(w.line): \(w.message)").font(.caption).foregroundStyle(.orange)
            }
            HStack(alignment: .top) {
                LabeledField(label: "Env file path") {
                    TextField("", text: field(\.envPath, ""), prompt: Text(".env")).textFieldStyle(.roundedBorder)
                }
                LabeledField(label: "Remove env file after (minutes)") {
                    TextField("", text: field(\.envTtlMinutes, ""), prompt: Text("blank keeps it until archive")).textFieldStyle(.roundedBorder)
                }
            }
            Toggle(isOn: field(\.pullIssues, false)) {
                VStack(alignment: .leading, spacing: 2) {
                    Text("Pull issues")
                    Text("Show this repo's issues in the Issues dashboard.").font(.caption).foregroundStyle(.secondary)
                }
            }
            .toggleStyle(.checkbox)
            LabeledField(label: "Tickets go to") {
                Picker("", selection: field(\.trackerProvider, "")) {
                    ForEach(ReposRules.trackerChoices, id: \.value) { Text($0.label).tag($0.value) }
                }
                .labelsHidden()
                Text("Where the assistant files and updates this repo's tickets.").font(.caption).foregroundStyle(.secondary)
            }
            if tracker == "azure-boards" {
                HStack(alignment: .top) {
                    LabeledField(label: "Azure project") {
                        TextField("", text: field(\.azureProject, ""), prompt: Text("Web")).textFieldStyle(.roundedBorder)
                    }
                    LabeledField(label: "Area path (optional)") {
                        TextField("", text: field(\.azureAreaPath, ""), prompt: Text("Web\\Payments")).textFieldStyle(.roundedBorder)
                    }
                }
            } else if tracker == "jira" {
                LabeledField(label: "JIRA project key") {
                    TextField("", text: field(\.jiraProjectKey, ""), prompt: Text("PROJ")).textFieldStyle(.roundedBorder)
                }
            }
            if model.draft?.id != nil { factoryIdentity }
            if model.draft?.id != nil && model.draft?.buildsAsApp == true {
                Toggle(isOn: field(\.requireSignedApproval, false)) {
                    VStack(alignment: .leading, spacing: 2) {
                        Text("Require a signed approval")
                        Text("Yarvis approves factory PRs on this repo only with a security key. It doesn't stop a merge on GitHub itself. Add your keys in Settings → Devices first. Changing this may ask for a code from your authenticator app.")
                            .font(.caption).foregroundStyle(.secondary)
                    }
                }
                .toggleStyle(.checkbox)
            }
            if model.draft?.id != nil {
                builderIsolation
                protectedPaths
            }
            playbooks
            verificationChecks
            decisionChecks
            HStack {
                Spacer()
                Button("Cancel") { model.cancelEdit() }
                Button("Save") { Task { await model.saveDraft() } }.buttonStyle(.borderedProminent)
            }
        }
        .padding(12)
        .overlay(RoundedRectangle(cornerRadius: 8).stroke(.quaternary))
        .task(id: model.draft?.envTemplate) { await model.checkEnvTemplate() }
        .task { await model.loadBuiltInChecks() }
    }

    private var factoryIdentity: some View {
        LabeledField(label: "Factory builds as") {
            Picker("Factory builds as", selection: field(\.githubIdentity, "user")) {
                ForEach(ReposRules.githubIdentityChoices, id: \.value) { Text($0.label).tag($0.value) }
            }
            .labelsHidden()
            SettingsHint("With the app, Yarvis commits and opens the PR as the bot, and merges only once you approve it in Yarvis (Factory page or the bell) and CI passes. That protects the merge, not the build: the builder still runs as you, and can reach your credentials, above all the GitHub login in your login Keychain, or an SSH agent your setup lets it reach. Each publish also runs its code in CI, with the repo's secrets, before you approve. Needs the app's client ID and private key in Settings → Credentials, and the app installed on this repo.")
        }
    }

    @ViewBuilder private var builderIsolation: some View {
        VStack(alignment: .leading, spacing: 3) {
            IsolationPicker(label: "Least builder isolation", none: "No floor: the line decides",
                            selection: field(\.minBuilderIsolation, ""))
            SettingsHint("A factory build on this repo never runs less isolated than this, whatever its line says. Container builders can't be picked yet.")
        }
        Toggle(isOn: field(\.containerBuilds, false)) {
            VStack(alignment: .leading, spacing: 2) {
                Text("Builds on Linux")
                SettingsHint("The repo builds and tests in a Linux container. The factory refuses container builds on a repo without this.")
            }
        }
        .toggleStyle(.checkbox)
    }

    private func script(_ label: String, _ helper: String, _ placeholder: String, _ text: Binding<String>) -> some View {
        VStack(alignment: .leading, spacing: 3) {
            Text(label.uppercased()).font(.caption.weight(.medium)).foregroundStyle(.secondary)
            Text(helper).font(.caption).foregroundStyle(.secondary)
            BorderedEditor(text: text, placeholder: placeholder, monospaced: true)
        }
    }

    private var playbooks: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("PLAYBOOKS").font(.caption.weight(.medium)).foregroundStyle(.secondary)
            Text("Your own instructions for working in this repo and shipping a PR from it. Agents read them as written here and never from the repo itself.")
                .font(.caption).foregroundStyle(.secondary)
            ForEach(ReposRules.playbookFields(for: model.draft)) { f in
                VStack(alignment: .leading, spacing: 2) {
                    Text(f.label.uppercased()).font(.caption)
                    Text(f.hint).font(.caption).foregroundStyle(.secondary)
                    BorderedEditor(text: Binding(
                        get: { model.draft?.playbooks[f.key] ?? "" },
                        set: { model.draft?.playbooks[f.key] = String($0.prefix(ReposRules.playbookMaxChars)) }))
                }
            }
        }
    }

    private var protectedPaths: some View {
        VStack(alignment: .leading, spacing: 3) {
            Text("PROTECTED PATHS").font(.caption.weight(.medium)).foregroundStyle(.secondary)
            BorderedEditor(text: Binding(
                get: { model.draft?.protectedPaths ?? "" },
                set: { model.draft?.protectedPaths = $0 }),
                placeholder: "src/billing\ndb/schema.sql", monospaced: true)
            Text("One file or folder per line, from the repo's root. A factory PR that changes one always waits for you, whatever its reviewer says.")
                .font(.caption).foregroundStyle(.secondary)
        }
    }

    /// The repo's yes/no checks, which the decision model answers from the Verification tab.
    private var decisionChecks: some View {
        let checks = model.draft?.decisionChecks ?? []
        return VStack(alignment: .leading, spacing: 6) {
            Text("DECISION CHECKS (EXPERIMENTAL)").font(.caption.weight(.medium)).foregroundStyle(.secondary)
            Text("Yes/no questions the decision model answers about a PR, one changed file at a time, when you run them from its Verification tab. \"Yes\" means the change breaks the rule. They don't affect the verification report. A cloud decision model is sent the changed code.")
                .font(.caption).foregroundStyle(.secondary)
            if let error = model.builtInChecksError { ErrorLine(text: "Couldn't load the built-in checks: \(error)") }
            if let shipped = model.builtInChecks {
                ForEach(shipped) { check in
                    builtInCheck(check, draft: checks.first { $0.builtin == check.id })
                }
                ForEach(checks.unknown(to: shipped), id: \.builtin) { check in
                    VStack(alignment: .leading, spacing: 4) {
                        builtInSwitch(check.name, "Added by a newer version of Yarvis. This version uses the wording saved with it.",
                                      isOn: !check.off) { model.draft?.decisionChecks.toggle(id: check.builtin ?? "") }
                        if check.off {
                            offNote("Once you save with this off, this version of Yarvis can't turn it back on.")
                        }
                    }
                    .padding(8)
                    .overlay(RoundedRectangle(cornerRadius: 6).stroke(.quaternary))
                }
            }
            ForEach(checks.indices.filter { checks[$0].builtin == nil }, id: \.self) { i in
                VStack(alignment: .leading, spacing: 4) {
                    HStack {
                        TextField("Check name", text: decisionCheck(i, \.name), prompt: Text("No tokens in logs"))
                            .textFieldStyle(.roundedBorder)
                        Button("Remove") { model.draft?.decisionChecks.remove(at: i) }.controlSize(.small)
                    }
                    BorderedEditor(text: decisionCheck(i, \.question),
                                   placeholder: "Does this change write an access token or password to a log?")
                        .accessibilityLabel("Question")
                    BorderedEditor(text: decisionCheck(i, \.paths),
                                   placeholder: "One pattern per line, e.g. src/**/*.ts. Blank covers every file except lockfiles.",
                                   monospaced: true)
                        .accessibilityLabel("Paths")
                }
                .padding(8)
                .overlay(RoundedRectangle(cornerRadius: 6).stroke(.quaternary))
            }
            Button("Add check") { model.draft?.decisionChecks.append(DecisionCheckDraft()) }.controlSize(.small)
        }
    }

    /// A check Yarvis ships, with its switch and, once on, what can be changed.
    private func builtInCheck(_ shipped: BuiltInDecisionCheck, draft: DecisionCheckDraft?) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            builtInSwitch(shipped.name, shipped.description, isOn: draft?.off == false) {
                model.draft?.decisionChecks.toggle(shipped)
            }
            if let draft, draft.off, draft.hasEdits {
                offNote("Saving with this off removes your edits to it.")
            }
            if let draft, !draft.off {
                if let definition = shipped.definition {
                    LabeledField(label: definition.label) {
                        BorderedEditor(text: Binding(
                            get: { model.draft?.decisionChecks.switchedOn(shipped.id)?.definition ?? definition.text },
                            set: { own in model.draft?.decisionChecks.edit(shipped.id) { $0.definition = own } }),
                            placeholder: "Blank uses Yarvis's definition.")
                            .accessibilityLabel("\(shipped.name): \(definition.label)")
                    }
                    if draft.definition != nil {
                        Button("Use Yarvis's definition") {
                            model.draft?.decisionChecks.edit(shipped.id) { $0.definition = nil }
                        }
                        .buttonStyle(.link).font(.caption)
                    }
                }
                LabeledField(label: "Paths, one pattern per line") {
                    BorderedEditor(text: Binding(
                        get: { model.draft?.decisionChecks.switchedOn(shipped.id)?.shownPaths(shipped) ?? "" },
                        set: { own in model.draft?.decisionChecks.edit(shipped.id) { $0.setOwnPaths(own) } }),
                        placeholder: "One pattern per line, e.g. src/**/*.ts. Blank covers every file except lockfiles.",
                        monospaced: true)
                        .accessibilityLabel("\(shipped.name): Paths, one pattern per line")
                }
                if draft.ownPaths == true {
                    Button("Use Yarvis's paths") {
                        model.draft?.decisionChecks.edit(shipped.id) { $0.setOwnPaths(nil) }
                    }
                    .buttonStyle(.link).font(.caption)
                }
            }
        }
        .padding(8)
        .overlay(RoundedRectangle(cornerRadius: 6).stroke(.quaternary))
    }

    private func offNote(_ text: String) -> some View {
        Text(text).font(.caption).foregroundStyle(.orange).padding(.leading, 20)
    }

    private func builtInSwitch(_ name: String, _ description: String, isOn: Bool,
                               toggle: @escaping () -> Void) -> some View {
        Toggle(isOn: Binding(get: { isOn }, set: { _ in toggle() })) {
            VStack(alignment: .leading, spacing: 2) {
                Text(name)
                SettingsHint(description)
            }
        }
        .toggleStyle(.checkbox)
    }

    /// A removed row's fields can be read once more before the list redraws.
    private func decisionCheck(_ i: Int, _ key: WritableKeyPath<DecisionCheckDraft, String>) -> Binding<String> {
        Binding(
            get: {
                guard let checks = model.draft?.decisionChecks, checks.indices.contains(i) else { return "" }
                return checks[i][keyPath: key]
            },
            set: {
                guard model.draft?.decisionChecks.indices.contains(i) == true else { return }
                model.draft?.decisionChecks[i][keyPath: key] = $0
            })
    }

    /// The checks a PR here runs when a run names none. Repo verification
    /// follows the repo's own instructions, so it runs only once ticked.
    private var verificationChecks: some View {
        let picked = model.draft?.verificationChecks
        let shown = picked ?? ReposRules.defaultSections
        return VStack(alignment: .leading, spacing: 4) {
            Text("VERIFICATION CHECKS").font(.caption.weight(.medium)).foregroundStyle(.secondary)
            HStack(spacing: 4) {
                Text("The checks a PR here runs by default.")
                if picked == nil {
                    Text("Using Yarvis's defaults.")
                } else {
                    Button("Use Yarvis's defaults") { model.draft?.verificationChecks = nil }.buttonStyle(.link)
                }
            }
            .font(.caption)
            Text("Repo verification follows this repo's own AGENTS.md and skills from its default branch, and runs only when ticked. It runs the tests, linters and builds they name in a sandbox, without asking first if the repo has no setup script. Playbook verification needs a Verify a PR playbook above.")
                .font(.caption).foregroundStyle(.secondary)
            LazyVGrid(columns: [GridItem(.flexible(), alignment: .leading), GridItem(.flexible(), alignment: .leading)]) {
                ForEach(ReposRules.reportSections, id: \.key) { section in
                    Toggle(section.label, isOn: Binding(
                        get: { shown.contains(section.key) },
                        set: { _ in model.draft?.verificationChecks = ReposRules.toggled(picked, section.key) }))
                        .toggleStyle(.checkbox)
                }
            }
        }
    }
}

private struct RepoCard: View {
    let model: ReposTabModel
    let repo: Repo

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                VStack(alignment: .leading) {
                    Text(repo.name).bold()
                    Text(repo.fullName + (repo.defaultBranch.map { " · \($0)" } ?? ""))
                        .font(.caption).foregroundStyle(.secondary)
                }
                Spacer()
                Button("Edit") { model.beginEdit(repo) }.controlSize(.small)
                Button("Delete", role: .destructive) { model.deleting = repo }.controlSize(.small)
            }
            HStack(spacing: 12) {
                Text(repo.setupScript == nil ? "no setup" : "setup ✓")
                Text(repo.runScript == nil ? "no run" : "run ✓")
                if repo.envTemplate != nil { Text("env ✓") }
                if repo.pullIssues == true { Text("issues ✓").foregroundStyle(.indigo) }
                if let tracker = repo.tracker { Text("tickets: \(ReposRules.trackerLabel(tracker))") }
                if let count = repo.playbooks?.count, count > 0 { Text("playbooks: \(count)") }
            }
            .font(.caption)
            .foregroundStyle(.secondary)
        }
        .padding(12)
        .overlay(RoundedRectangle(cornerRadius: 8).stroke(.quaternary))
    }
}

// MARK: Agent

private struct AgentCard: View {
    @Bindable var model: ReposTabModel

    var body: some View {
        SettingsCard(title: "Agent",
                     help: "Every provisioned workspace opens with an agent tab. The command is run in a shell at the workspace root, so flags you want on by default (permission mode, model) belong here. Sessions started from Telegram also get `--remote-control` appended so you can drive them while away; ones started here don't, since they open in a tab in front of you.") {
            ErrorLine(text: model.agentError)
            NoticeLine(text: model.agentNotice)
            if model.core?.agentCommandOverriddenByEnv == true {
                Text(.init("`YARVIS_CLAUDE_COMMAND` is set in the environment and takes precedence, so the command below is stored but not in force."))
                    .font(.caption).foregroundStyle(.orange)
            }
            HStack(alignment: .bottom) {
                LabeledField(label: "Tab title") {
                    TextField("", text: $model.agentName.onEdit(model.agentEdited), prompt: Text(model.core?.defaultAgentName ?? ""))
                        .textFieldStyle(.roundedBorder)
                        .frame(width: 140)
                }
                LabeledField(label: "Command") {
                    TextField("", text: $model.agentCommand.onEdit(model.agentEdited), prompt: Text(model.core?.defaultAgentCommand ?? ""))
                        .textFieldStyle(.roundedBorder)
                        .font(.system(.body, design: .monospaced))
                }
                Button(model.agentBusy ? "Saving…" : "Save") { Task { await model.saveAgent() } }
                    .disabled(model.core == nil || model.agentBusy)
            }
            if let core = model.core {
                Text("Blank uses the defaults: \(core.defaultAgentName ?? "") / \(Text(core.defaultAgentCommand ?? "").font(.system(.caption, design: .monospaced))).")
                    .font(.caption).foregroundStyle(.secondary)
                Divider()
                HarnessesField(model: model)
                Divider()
                SlashCommandsField(model: model)
                Divider()
                ChannelMessagingField(model: model)
            }
        }
    }
}

private struct HarnessesField: View {
    @Bindable var model: ReposTabModel

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text("AGENT HARNESSES").font(.caption.weight(.medium)).foregroundStyle(.secondary)
            Text(.init("Other agents a workspace session can run, such as Pi, OpenCode, a sandbox command, or a second Claude Code pointed at another provider through its environment. Pick one when starting a session, or ask the assistant to use it. Only Claude Code harnesses can resume after a restart or take Remote Control. In prompt arguments, `{prompt}` marks where an instruction goes; it is quoted for you, so don't add quotes around it."))
                .font(.caption).foregroundStyle(.secondary)
            ErrorLine(text: model.harnessError)
            NoticeLine(text: model.harnessNotice)
            LabeledField(label: "Default") {
                Picker("", selection: $model.defaultHarness.onEdit(model.harnessEdited)) {
                    Text("\(model.builtinName) (built-in)").tag(ReposRules.builtinHarnessId)
                    ForEach(model.harnesses) { d in Text(d.name.isEmpty ? d.id : d.name).tag(d.id) }
                }
                .labelsHidden()
                .fixedSize()
            }
            ForEach($model.harnesses) { $draft in
                HarnessRow(model: model, draft: $draft.onEdit(model.harnessEdited))
            }
            HStack {
                Text("Add:").font(.caption).foregroundStyle(.secondary)
                ForEach(ReposRules.harnessPresets, id: \.kind) { preset in
                    Button(preset.label) { model.addHarness(kind: preset.kind) }.controlSize(.small)
                }
                Spacer()
                Button(model.harnessBusy ? "Saving…" : "Save harnesses") { Task { await model.saveHarnesses() } }
                    .disabled(model.harnessBusy)
            }
        }
    }
}

private struct HarnessRow: View {
    let model: ReposTabModel
    @Binding var draft: ReposRules.HarnessDraft

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(alignment: .bottom) {
                LabeledField(label: "Name") {
                    TextField("", text: $draft.name).textFieldStyle(.roundedBorder).frame(width: 140)
                }
                LabeledField(label: "Id") {
                    TextField("", text: Binding(get: { draft.id }, set: { model.setHarnessId(draft.rowId, $0) }))
                        .textFieldStyle(.roundedBorder)
                        .font(.system(.body, design: .monospaced))
                        .frame(width: 130)
                        .disabled(draft.savedId != nil)
                        .help(draft.savedId != nil ? "A saved harness's id can't change" : "")
                }
                LabeledField(label: "Kind") {
                    Picker("", selection: $draft.kind) {
                        ForEach(ReposRules.harnessPresets, id: \.kind) { Text($0.label).tag($0.kind) }
                    }
                    .labelsHidden()
                    .fixedSize()
                }
                Spacer()
                Button("Remove") { model.removeHarness(draft.rowId) }.controlSize(.small)
            }
            HStack(alignment: .bottom) {
                LabeledField(label: "Command") {
                    TextField("", text: $draft.command).textFieldStyle(.roundedBorder).font(.system(.body, design: .monospaced))
                }
                LabeledField(label: "Prompt arguments") {
                    TextField("", text: $draft.promptArgs,
                              prompt: Text(draft.kind == "opencode" ? "--prompt {prompt}" : "{prompt}"))
                        .textFieldStyle(.roundedBorder)
                        .font(.system(.body, design: .monospaced))
                        .frame(width: 200)
                }
            }
            HStack(alignment: .top) {
                LabeledField(label: "Environment (KEY=value per line, not shell-expanded)") {
                    BorderedEditor(text: $draft.envText, placeholder: "CLAUDE_CODE_USE_BEDROCK=1", monospaced: true, minHeight: 40)
                }
                LabeledField(label: "Secret variables") {
                    TextField("", text: $draft.secretEnvText, prompt: Text("ANTHROPIC_API_KEY"))
                        .textFieldStyle(.roundedBorder)
                        .font(.system(.body, design: .monospaced))
                        .frame(width: 200)
                }
            }
            Toggle("The assistant may start this harness when asked (always true for the default)", isOn: $draft.assistantMayUse)
                .toggleStyle(.checkbox)
                .font(.caption)
            let secretNames = model.savedSecretEnv(draft)
            if let savedId = draft.savedId, !secretNames.isEmpty {
                Text("Secret values are set in the session's shell, so every command the agent runs can read them.")
                    .font(.caption).foregroundStyle(.orange)
                ForEach(secretNames, id: \.self) { name in
                    HarnessSecretRow(model: model, harnessId: savedId, name: name)
                }
            }
        }
        .padding(10)
        .overlay(RoundedRectangle(cornerRadius: 8).stroke(.quaternary))
    }
}

/// One secret variable's value: write-only, like every other secret field.
private struct HarnessSecretRow: View {
    @Bindable var model: ReposTabModel
    let harnessId: String
    let name: String

    var body: some View {
        let key = ReposTabModel.secretKey(harnessId, name)
        let present = model.harnessSecretPresent(harnessId, name)
        let busy = model.harnessSecretBusy == key
        let value = model.harnessSecretInputs[key] ?? ""
        HStack {
            Text(name).font(.system(.caption, design: .monospaced)).frame(width: 180, alignment: .leading).lineLimit(1)
            SecureField("", text: Binding(get: { value }, set: { model.harnessSecretInputs[key] = $0 }),
                        prompt: Text(present ? "stored" : "not set"))
                .textFieldStyle(.roundedBorder)
                .frame(width: 200)
            Button("Set") { Task { await model.writeHarnessSecret(harnessId, name, clear: false) } }
                .controlSize(.small)
                .disabled(busy || value.isEmpty)
            if present {
                Button("Clear") { Task { await model.writeHarnessSecret(harnessId, name, clear: true) } }
                    .controlSize(.small)
                    .disabled(busy)
            }
            ErrorLine(text: model.harnessSecretError(harnessId, name))
        }
        .font(.caption)
    }
}

private struct SlashCommandsField: View {
    @Bindable var model: ReposTabModel

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            ErrorLine(text: model.slashError)
            NoticeLine(text: model.slashNotice)
            HStack(alignment: .bottom) {
                LabeledField(label: "Allowed slash commands") {
                    TextField("", text: $model.slashCommands.onEdit(model.slashEdited), prompt: Text("/do-code-review"))
                        .textFieldStyle(.roundedBorder)
                        .font(.system(.body, design: .monospaced))
                }
                Button(model.slashBusy ? "Saving…" : "Save commands") { Task { await model.saveSlashCommands() } }
                    .disabled(model.slashBusy)
            }
            Text(.init("Commands and skills the assistant may run in a workspace's agent session, separated by spaces or commas. Always allowed: `\(ReposRules.formatCommands(model.core?.defaultAllowedSlashCommands))`. Only add ones that are safe to run unasked: the assistant also chooses the text after the command. Commands that change what the session may do, like `/permissions`, `/hooks`, `/mcp` or `/login`, are refused."))
                .font(.caption).foregroundStyle(.secondary)
        }
    }
}

private struct ChannelMessagingField: View {
    let model: ReposTabModel

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            ErrorLine(text: model.channelError)
            Toggle("Message sessions over a channel (experimental)",
                   isOn: Binding(get: { model.channelMessaging }, set: { _ in Task { await model.toggleChannelMessaging() } }))
                .toggleStyle(.checkbox)
                .disabled(model.channelBusy)
            Text(.init("Lets the assistant send a workspace session a message it can answer, instead of typing at its prompt, and read the answer. It also needs `--dangerously-load-development-channels server:yarvis-channel` in the command above (channels are a Claude Code research preview). A workspace gets the channel's MCP server when it is provisioned, or a repo is added, while this is on, and loses it when that happens while this is off. Turning it off stops channel messages from the next one."))
                .font(.caption).foregroundStyle(.secondary)
        }
    }
}

// MARK: Terminals

private struct TerminalsCard: View {
    @Bindable var model: ReposTabModel

    var body: some View {
        SettingsCard(title: "Terminals",
                     help: "The most terminal sessions that can be live at once. Opening more fails until one is closed. Each session is a real shell, so this trades memory and process count for how many workspaces you can keep open.") {
            ErrorLine(text: model.ptyError)
            NoticeLine(text: model.ptyNotice)
            HStack(alignment: .bottom) {
                LabeledField(label: "Session limit") {
                    TextField("", text: $model.ptyCap.onEdit(model.ptyEdited), prompt: Text(model.core?.defaultMaxPtySessions.map(String.init) ?? ""))
                        .textFieldStyle(.roundedBorder)
                        .frame(width: 90)
                        .onSubmit { Task { await model.savePtyCap() } }
                }
                Button(model.ptyBusy ? "Saving…" : "Save") { Task { await model.savePtyCap() } }
                    .disabled(model.core == nil || model.ptyBusy)
                if let cap = model.core?.defaultMaxPtySessions {
                    Text("Blank uses the default of \(cap).").font(.caption).foregroundStyle(.secondary)
                }
            }
        }
    }
}

// MARK: Disk space

private struct DiskCard: View {
    @Bindable var model: ReposTabModel

    var body: some View {
        SettingsCard(title: "Disk space", help: DiskRules.help) {
            ErrorLine(text: model.diskError)
            NoticeLine(text: model.diskNotice)
            if let status = model.diskStatus {
                ForEach(status.volumes) { v in
                    let free = Text("\(DiskRules.formatGb(v.availableBytes)) free of \(DiskRules.formatGb(v.totalBytes))")
                        .foregroundStyle(color(DiskRules.level(v.availableBytes, status.thresholds)))
                    Text("\(free) \(Text("(\(v.path))").font(.caption).foregroundStyle(.secondary))")
                        .textSelection(.enabled)
                }
            }
            HStack(alignment: .bottom) {
                LabeledField(label: "Warn below (GB)") {
                    TextField("", text: $model.diskDrafts.warning.onEdit(model.diskEdited), prompt: Text(model.core?.defaultDiskWarningFreeGb.map(String.init) ?? ""))
                        .textFieldStyle(.roundedBorder)
                        .frame(width: 90)
                }
                .disabled(model.diskBusy == .thresholds)
                LabeledField(label: "Pause agents below (GB)") {
                    TextField("", text: $model.diskDrafts.critical.onEdit(model.diskEdited), prompt: Text(model.core?.defaultDiskCriticalFreeGb.map(String.init) ?? ""))
                        .textFieldStyle(.roundedBorder)
                        .frame(width: 90)
                }
                .disabled(model.diskBusy == .thresholds)
                Button(model.diskBusy == .thresholds ? "Saving…" : "Save thresholds") { Task { await model.saveDiskThresholds() } }
                    .disabled(model.core == nil || model.diskBusy != nil)
                Text("Blank uses the default; 0 turns a check off.").font(.caption).foregroundStyle(.secondary)
            }
            LabeledField(label: "Shared Cargo build folder") {
                TextField("", text: $model.diskDrafts.sharedCargo.onEdit(model.diskEdited), prompt: Text("Off: each worktree builds into its own target/"))
                    .textFieldStyle(.roundedBorder)
            }
            .disabled(model.diskBusy == .cargo)
            Text("An absolute path given to workspace terminals and agent sessions as CARGO_TARGET_DIR, so Rust worktrees share one build folder instead of one each. Builds in different workspaces then wait on each other's lock, and binaries at the same path overwrite each other.")
                .font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            Button(model.diskBusy == .cargo ? "Saving…" : "Save folder") { Task { await model.saveSharedCargo() } }
                .disabled(model.core == nil || model.diskBusy != nil)
            Button(model.diskBusy == .scan ? "Scanning…" : "Scan build folders") { Task { await model.scanBuildFolders() } }
                .disabled(model.diskBusy != nil)
            if let scan = model.buildScan, !scan.folders.isEmpty { results(scan) }
        }
        .confirmationDialog(model.pendingClean?.confirmation ?? "",
                            isPresented: Binding(get: { model.pendingClean != nil }, set: { if !$0 { model.pendingClean = nil } }),
                            presenting: model.pendingClean) { plan in
            Button("Delete", role: .destructive) { Task { await model.clean(plan) } }
        }
    }

    @ViewBuilder private func results(_ scan: BuildFolderScan) -> some View {
        let plan = DiskRules.CleanPlan(scan)
        Grid(alignment: .leadingFirstTextBaseline, horizontalSpacing: 12, verticalSpacing: 4) {
            GridRow {
                Text("Workspace")
                Text("Folder")
                Text("Size").gridColumnAlignment(.trailing)
            }
            .foregroundStyle(.secondary)
            ForEach(scan.folders.prefix(DiskRules.listedFolders)) { f in
                Divider()
                GridRow {
                    HStack(spacing: 6) {
                        Text(f.workspaceName)
                        if let reason = f.cleanReason {
                            Text(reason)
                                .foregroundStyle(.secondary)
                                .padding(.horizontal, 4)
                                .background(.quaternary, in: RoundedRectangle(cornerRadius: 3))
                        }
                    }
                    Text(f.path)
                        .foregroundStyle(.secondary)
                        .textSelection(.enabled)
                        .fixedSize(horizontal: false, vertical: true)
                        .frame(maxWidth: .infinity, alignment: .leading)
                    Text(DiskRules.formatGb(f.bytes)).fixedSize()
                }
            }
        }
        .font(.caption)
        if let shared = scan.sharedCargoTarget {
            Text("Shared Cargo folder: \(DiskRules.formatGb(shared.bytes)) (\(shared.path))")
                .font(.caption).foregroundStyle(.secondary)
        }
        Button(model.diskBusy == .clean ? "Cleaning…" : plan.buttonLabel) { model.pendingClean = plan }
            .disabled(model.diskBusy != nil || plan.folderCount == 0)
    }

    private func color(_ level: DiskRules.Level) -> Color {
        switch level {
        case .ok: .primary
        case .warning: .orange
        case .critical: .red
        }
    }
}
