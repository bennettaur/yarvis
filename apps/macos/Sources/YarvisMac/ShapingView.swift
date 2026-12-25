import SwiftUI
import YarvisClient

/// Starts shaping runs and lists them. They need no line or repo.
struct ShapingSection: View {
    @Bindable var model: FactoryModel

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            VStack(alignment: .leading, spacing: 2) {
                Text("Shape an idea").font(.headline)
                Text("Work out the requirements with a Claude Code session that has your own tools. No line or repo needed.")
                    .font(.caption).foregroundStyle(.secondary)
            }
            Picker("Kind", selection: $model.shapingForm.kind) {
                ForEach(ShapingKind.allCases) { Text($0.label).tag($0).help($0.hint) }
            }
            .pickerStyle(.radioGroup)
            .horizontalRadioGroupLayout()
            .labelsHidden()
            TextField("A short name for it", text: $model.shapingForm.title)
                .textFieldStyle(.roundedBorder)
                .accessibilityLabel("Title")
                .onSubmit { Task { await model.startShaping() } }
            BorderedEditor(text: $model.shapingForm.pitch,
                           placeholder: "What you have in mind, in your own words. Links are welcome.")
                .accessibilityLabel("What you have in mind")
            Button(model.startingShaping ? "Starting…" : "Start") { Task { await model.startShaping() } }
                .buttonStyle(.borderedProminent)
                .disabled(!model.canStartShaping)
            ErrorLine(text: model.shapingError)
            ErrorLine(text: model.shapingLoadError)
            ForEach(model.shapingRuns) { run in
                Divider()
                Button { model.openShapingId = run.id } label: {
                    HStack {
                        Text(run.title).lineLimit(1)
                        Spacer()
                        Text(run.isActive ? "started \(relativeTime(run.createdAt))"
                            : "finished \(relativeTime(run.finishedAt ?? ""))")
                            .font(.caption).foregroundStyle(.secondary)
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }
        }
        .headsDownCard()
        .frame(maxWidth: 900, alignment: .leading)
    }
}

/// A shaping run: its session beside the requirements doc it is writing.
struct ShapingRunView: View {
    @State private var model: ShapingRunModel
    @State private var confirmingFinish = false

    init(runId: String, factory: FactoryModel) {
        _model = State(initialValue: ShapingRunModel(runId: runId, factory: factory))
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            header
            ErrorLine(text: model.loadError)
            ErrorLine(text: model.finishError)
            ErrorLine(text: model.detail?.run.workspaceError)
            if let detail = model.detail {
                if !detail.builds.isEmpty { builds(detail.builds) }
                if let review = model.review, detail.run.isActive {
                    PlanReviewPanel(
                        model: review,
                        above: [model.loadError, model.finishError, detail.run.workspaceError] + detail.builds.map(\.label),
                        onClose: model.closeReview
                    ) { Task { await model.accept() } }
                } else {
                    HSplitView {
                        side(detail.run).frame(minWidth: 320, maxWidth: .infinity, maxHeight: .infinity)
                        ShapingDocView(model: model, detail: detail)
                            .frame(minWidth: 320, maxWidth: .infinity, maxHeight: .infinity)
                    }
                }
            }
            Spacer(minLength: 0)
        }
        .padding(20)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .task { await model.follow() }
        .confirmationDialog("Finish this run?", isPresented: $confirmingFinish) {
            Button("Finish", role: .destructive) { Task { await model.finish() } }
        } message: {
            Text("This ends the session and deletes its workspace, with any repos it cloned and any other files in it. "
                + (model.detail?.doc.content == nil ? "There is no requirements doc to keep yet."
                    : "The requirements doc stays here."))
        }
    }

    private var header: some View {
        HStack(spacing: 8) {
            Button("Back") { model.factory.openShapingId = nil }
            Text(model.detail?.run.title ?? "Shaping").font(.title2.bold()).lineLimit(1)
            Spacer()
            if let detail = model.detail, detail.run.isActive {
                let editing = model.edit != nil
                let editHint = editing ? "Save or cancel your edit first" : ""
                if let id = detail.run.workspaceId {
                    Button("Open workspace") { model.app.openWorkspace(id: id) }
                }
                if !detail.run.isEnding, model.review == nil {
                    Button("Build it") { model.startReview() }
                        .disabled(editing || detail.doc.content == nil)
                        .help(editHint)
                }
                let finishing = detail.run.isFinishing || model.finishing
                Button(finishing ? "Finishing…" : "Finish") { confirmingFinish = true }
                    .disabled(editing || finishing)
                    .help(editHint)
            }
        }
    }

    private func builds(_ builds: [PlanBuild]) -> some View {
        FlowLayout(spacing: 8) {
            Text("Builds").fontWeight(.medium)
            ForEach(builds) { build in
                Button(build.label) { model.factory.openRunId = build.runId }.controlSize(.small)
            }
        }
        .font(.caption)
    }

    @ViewBuilder private func side(_ run: ShapingRun) -> some View {
        if !run.isActive {
            ScrollView {
                VStack(alignment: .leading, spacing: 8) {
                    Text("What you said").font(.headline)
                    Text(run.pitch).textSelection(.enabled)
                }
                .padding(12)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
        } else if let terminal = model.terminal {
            // The session can come up while the user types in the doc, whose
            // next keys would then go to it.
            TerminalHost(controller: terminal, takesFocus: !isEditingText())
                .id(ObjectIdentifier(terminal))
        } else {
            Text(run.noSessionText).foregroundStyle(.secondary).padding(12)
                .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        }
    }
}

private struct ShapingDocView: View {
    @Bindable var model: ShapingRunModel
    let detail: ShapingRunDetail

    @State private var copied: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text("Requirements").font(.headline)
                Spacer()
                if let content = detail.doc.content, model.edit == nil {
                    Button(copied == content ? "Copied" : "Copy markdown") {
                        if copyToPasteboard(content) { copied = content }
                    }
                    if detail.doc.hash != nil {
                        // Until the saved version is read back, this is the one before it.
                        Button("Edit") { model.startEdit() }.disabled(model.saving)
                    }
                }
            }
            ErrorLine(text: model.saveError)
            if let edit = model.edit {
                // A read during a save can already show the user's own version.
                let stale = !model.saving && edit.isStale(detail.doc)
                if stale {
                    Text("The session has changed the doc since you started editing, so this can't be saved. Copy what you need, cancel, and edit the new version.")
                        .font(.caption).foregroundStyle(.orange)
                }
                BorderedEditor(text: Binding(get: { model.edit?.text ?? "" }, set: { model.edit?.text = $0 }), monospaced: true)
                    .accessibilityLabel("Requirements doc")
                    // A save closes the editor, which would lose anything typed since.
                    .disabled(model.saving)
                HStack {
                    Button(model.saving ? "Saving…" : "Save") { Task { await model.saveEdit() } }
                        .disabled(model.saving || stale)
                    Button("Cancel") { model.edit = nil }.disabled(model.saving)
                }
            } else {
                ScrollView {
                    Group {
                        if let content = detail.doc.content {
                            MarkdownText(content).textSelection(.enabled)
                        } else {
                            Text(detail.doc.emptyText(detail.run)).foregroundStyle(.secondary)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
            }
        }
        .padding(12)
    }
}

/// The review before builds start. It shows the plan as raw text, since a
/// session wrote it, and says what a rendered page would hide.
private struct PlanReviewPanel: View {
    @Bindable var model: PlanReviewModel
    /// What shows over this panel and can come and go on its own.
    let above: [String?]
    let onClose: () -> Void
    let onAccept: () -> Void

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                HStack {
                    Text("Review the plan").font(.headline)
                    Spacer()
                    Button("Load the latest") { Task { await model.load() } }
                    Button("Back to the session", action: onClose)
                }
                .disabled(model.busy)
                Text("Accepting starts one run with a build for each repo below, and approves the criteria. Each build opens its own draft PR, which you merge unless the line does. On a public repo the title and criteria are public once the PR opens.")
                    .font(.caption).foregroundStyle(.secondary)
                Text("The session wrote the title, repos, criteria and requirements below.")
                    .font(.caption).foregroundStyle(.secondary)
                ErrorLine(text: model.error)
                if let draft = Binding($model.draft) {
                    // Edits made while a plan loads or is accepted would be lost.
                    VStack(alignment: .leading, spacing: 14) { plan(draft) }.disabled(model.busy)
                }
            }
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .task { await model.load() }
    }

    @ViewBuilder private func plan(_ draft: Binding<PlanDraft>) -> some View {
        let plan = draft.wrappedValue
        if let problem = plan.review.problem { Text(verbatim: showInvisible(problem)).font(.caption).foregroundStyle(.orange) }
        PlanLineField(label: "Title", text: draft.title)
        LabeledContent("Line") {
            Picker("Line", selection: Binding(get: { plan.effectiveLineId }, set: { draft.wrappedValue.lineId = $0 })) {
                ForEach(plan.lines) { Text($0.name).tag($0.id) }
            }
            .labelsHidden()
        }
        .fixedSize()
        if plan.repos.isEmpty {
            Text("The plan names no repos. Ask the session to write the plan, then load the latest.")
                .font(.caption).foregroundStyle(.orange)
        }
        ForEach(plan.repos) { repo in
            // Found by id, since a dropped repo's fields can still read theirs once.
            PlanRepoFields(repo: Binding(get: { draft.wrappedValue.repos.first { $0.id == repo.id } ?? repo },
                                         set: { draft.wrappedValue.update($0) })) {
                draft.wrappedValue.drop(repo)
            }
        }
        VStack(alignment: .leading, spacing: 4) {
            Text("The requirements, which every build gets as text to read").font(.caption).foregroundStyle(.secondary)
            HiddenWarning(text: plan.review.doc ?? "")
            Text(verbatim: showInvisible(plan.review.doc ?? ""))
                .font(.system(.caption, design: .monospaced))
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
                .padding(10)
                .frame(maxWidth: .infinity, alignment: .leading)
                .overlay(RoundedRectangle(cornerRadius: 5).stroke(.quaternary))
        }
        ArmedWhileUnchanged(shown: PlanShown(plan, above: above + [model.error, model.busy ? "busy" : nil])) { armed in
            Button(model.busy ? "Working…" : "Accept and build", action: onAccept)
                .buttonStyle(.borderedProminent)
                .disabled(!armed || !plan.canAccept)
        }
    }
}

private struct PlanRepoFields: View {
    @Binding var repo: PlanDraft.RepoDraft
    let onDrop: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text(verbatim: showInvisible(repo.name)).fontWeight(.medium).textSelection(.enabled)
                Spacer()
                Button("Drop", action: onDrop)
            }
            PlanTextField(label: "Acceptance criteria, one per line", text: $repo.criteria, minHeight: 80)
            if repo.registered != nil {
                Text("Already in Yarvis. It keeps the settings you gave it.").font(.caption).foregroundStyle(.secondary)
            } else {
                Text("New to Yarvis. Accepting registers it. Its CLAUDE.md, skills and agents load in the sessions that build it, and builders follow the text below as your own instructions.")
                    .font(.caption).foregroundStyle(.orange)
                PlanLineField(label: "Clone URL", text: $repo.cloneUrl)
                PlanTextField(label: "How to build and test it", text: $repo.buildAndTest)
                PlanTextField(label: "Tools for it", text: $repo.tooling)
            }
        }
        .headsDownCard()
        .accessibilityElement(children: .contain)
        .accessibilityLabel(showInvisible(repo.name))
    }
}

private struct PlanLineField: View {
    let label: String
    @Binding var text: String

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(label).font(.caption).foregroundStyle(.secondary)
            // Wraps, so spaces can't push the end of the text out of sight.
            TextField(label, text: $text, axis: .vertical).labelsHidden().textFieldStyle(.roundedBorder)
            HiddenWarning(text: text)
        }
    }
}

private struct PlanTextField: View {
    let label: String
    @Binding var text: String
    var minHeight: CGFloat = 54

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(label).font(.caption).foregroundStyle(.secondary)
            // As tall as the text, so blank lines can't push part of it out
            // of sight. The hidden copy is what sets the height, with the
            // editor's own insets around it.
            Text(verbatim: text + "\n")
                .font(.system(.caption, design: .monospaced))
                .fixedSize(horizontal: false, vertical: true)
                .padding(.horizontal, 9).padding(.vertical, 4)
                .frame(maxWidth: .infinity, minHeight: minHeight, alignment: .topLeading)
                .hidden()
                .overlay { BorderedEditor(text: $text, monospaced: true, minHeight: 0) }
                .accessibilityLabel(label)
            HiddenWarning(text: text)
        }
    }
}

/// Says what a rendered page would hide in `text`.
private struct HiddenWarning: View {
    let text: String

    var body: some View {
        let hidden = hiddenParts(text)
        if !hidden.isEmpty {
            Text(verbatim: "This has \(hidden.joined(separator: ", ")).")
                .font(.caption).foregroundStyle(.orange).textSelection(.enabled)
        }
    }
}
