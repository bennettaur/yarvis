import AppKit
import Observation
import SwiftUI
import UniformTypeIdentifiers
import YarvisClient

// Settings → Repositories → Factory lines: the web's `FactoryConfigFile`,
// which moves the factory's setup between machines as one file the user reads.

@MainActor @Observable
final class FactoryConfigFileModel {
    enum Panel { case export, importing }

    struct MadeFile {
        var text: String
        /// What in it looks like a credential.
        var found: String?
    }

    struct Checked {
        var plan: FactoryConfigImport
        var now: FactoryConfigNow
    }

    private let client: YarvisClient

    private(set) var panel: Panel?
    private(set) var busy = false
    private(set) var error: String?
    private(set) var imported = false

    private(set) var repos: [Repo] = []
    private(set) var picked: Set<String> = []
    private(set) var file: MadeFile?
    private(set) var copied = false

    var importText = "" { didSet { if importText != oldValue { checked = nil; error = nil } } }
    private(set) var checked: Checked?
    var confirmed: Set<String> = []

    init(client: YarvisClient) {
        self.client = client
    }

    var canImport: Bool {
        guard !busy, let plan = checked?.plan, !plan.isEmpty else { return false }
        return plan.confirmations.isSubset(of: confirmed)
    }

    private func run(_ action: () async throws -> Void) async {
        guard !busy else { return }
        busy = true
        defer { busy = false }
        error = nil
        do { try await action() } catch { self.error = error.localizedDescription }
    }

    func openExport() async {
        await run {
            imported = false
            panel = nil
            file = nil
            let now = try await client.factoryConfigNow()
            repos = now.repos
            picked = now.lineRepoIds
            panel = .export
        }
    }

    func toggle(_ repo: Repo) {
        file = nil
        if picked.remove(repo.id) == nil { picked.insert(repo.id) }
    }

    func makeFile() async {
        await run {
            copied = false
            let picked = picked
            // The lines may have been saved since the panel opened.
            let made = FactoryConfigFile(try await client.factoryConfigNow(), picked: picked)
            let found = try await client.scanFactoryConfig(made)
            guard picked == self.picked else { return }
            file = MadeFile(text: made.text, found: found)
        }
    }

    func copyFile() {
        if let file { copied = copyToPasteboard(file.text) }
    }

    func openImport() {
        imported = false
        error = nil
        importText = ""
        confirmed = []
        panel = .importing
    }

    func read(_ url: URL) {
        do { importText = try String(contentsOf: url, encoding: .utf8) } catch { self.error = error.localizedDescription }
    }

    private func compare(_ text: String) async throws -> Checked {
        let file = try FactoryConfigFile(parsing: text)
        let now = try await client.factoryConfigNow()
        return Checked(plan: FactoryConfigImport(file, into: now), now: now)
    }

    func check() async {
        await run {
            let next = try await compare(importText)
            confirmed = []
            checked = next
        }
    }

    /// `onSaved` runs once anything may have been saved, also when it then failed.
    func save(onSaved: () async -> Void) async {
        guard canImport, let shown = checked?.plan else { return }
        await run {
            let next = try await compare(importText)
            // Saving replaces whole lines and playbooks, so it only goes ahead
            // on what the user was shown.
            guard next.plan == shown else {
                confirmed = []
                checked = next
                error = "Something here changed since you looked, so nothing was saved. Look again."
                return
            }
            checked = nil
            do {
                try await client.applyFactoryImport(next.plan, over: next.now)
                panel = nil
                imported = true
            } catch {
                self.error = "It stopped partway, so some of it may be saved: \(error.localizedDescription)"
            }
            await onSaved()
        }
    }
}

struct FactoryConfigFileSection: View {
    @State private var model: FactoryConfigFileModel
    /// Whether the lines above have edits an import would throw away.
    let hasUnsavedLines: Bool
    let onSaved: () async -> Void

    init(client: YarvisClient, hasUnsavedLines: Bool, onSaved: @escaping () async -> Void) {
        _model = State(initialValue: FactoryConfigFileModel(client: client))
        self.hasUnsavedLines = hasUnsavedLines
        self.onSaved = onSaved
    }

    var body: some View {
        Text("Move this setup").font(.caption.weight(.medium)).foregroundStyle(.secondary)
        HStack {
            Button("Export factory config") { Task { await model.openExport() } }
            Button("Import factory config") { model.openImport() }.disabled(hasUnsavedLines)
        }
        .disabled(model.busy)
        if hasUnsavedLines {
            SettingsHint("Save your edits to the lines first. An export holds only what is saved, and an import would replace them.")
        }
        ErrorLine(text: model.error)
        if model.imported { NoticeLine(text: "Imported.") }
        switch model.panel {
        case .export: export
        case .importing: if !hasUnsavedLines { importer }
        case nil: EmptyView()
        }
    }

    // MARK: Export

    @ViewBuilder private var export: some View {
        SettingsHint("Your saved lines, the warning and the time limit, with the playbooks and protected paths of:")
        ForEach(model.repos) { repo in
            Toggle(isOn: Binding(get: { model.picked.contains(repo.id) }, set: { _ in model.toggle(repo) })) {
                Text(verbatim: repo.configKey)
            }
        }
        Button("Make the file") { Task { await model.makeFile() } }.disabled(model.busy)
        if let file = model.file {
            if let found = file.found {
                NoticeLine(text: "This holds what looks like \(found). Take it out of where you wrote it, then make the file again.",
                           color: .orange)
            }
            BorderedEditor(text: .constant(file.text), monospaced: true, minHeight: 224)
                .frame(height: 224)
                .accessibilityLabel("Factory config file")
            SettingsHint("Read it before you share it: playbooks are in it word for word. No key or token you saved in Settings is added.")
            Button(model.copied ? "Copied" : "Copy") { model.copyFile() }
        }
    }

    // MARK: Import

    @ViewBuilder private var importer: some View {
        SettingsHint("Paste an exported file, or pick one. Nothing is saved until you have seen what it changes. Lines and playbooks it doesn't name stay as they are.")
        Group {
            Button("Pick a file…") { pickFile() }
            BorderedEditor(text: $model.importText, monospaced: true, minHeight: 224)
                .frame(height: 224)
                .accessibilityLabel("Factory config to import")
            Button("See what it changes") { Task { await model.check() } }
                .disabled(model.importText.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
        }
        .disabled(model.busy)
        if let checked = model.checked {
            FactoryImportPlan(plan: checked.plan, now: checked.now, confirmed: $model.confirmed)
            if checked.plan.isEmpty {
                SettingsHint("There is nothing to change.")
            } else {
                if !checked.plan.confirmations.isEmpty {
                    SettingsHint("Tick every box above to allow the import.")
                }
                Button("Import") { Task { await model.save(onSaved: onSaved) } }
                    .buttonStyle(.borderedProminent)
                    .disabled(!model.canImport)
            }
        }
    }

    private func pickFile() {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [.json]
        panel.allowsMultipleSelection = false
        guard panel.runModal() == .OK, let url = panel.url else { return }
        model.read(url)
    }
}

/// What an import would change. The file's own words are shown as plain text.
private struct FactoryImportPlan: View {
    let plan: FactoryConfigImport
    let now: FactoryConfigNow
    @Binding var confirmed: Set<String>

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            ForEach(plan.notes, id: \.self) { Text(verbatim: $0).foregroundStyle(.orange) }
            ForEach(plan.lines) { line in
                box {
                    Text(verbatim: "\(line.isNew ? "New line" : "Changed line"): \(line.name)").fontWeight(.medium)
                    ForEach(line.changes, id: \.self) { Text(verbatim: $0).foregroundStyle(.secondary) }
                    ForEach(line.loosens, id: \.self) { what in
                        Toggle(isOn: confirmation(line.confirmation(what))) {
                            Text(verbatim: what).foregroundStyle(.orange)
                        }
                    }
                }
            }
            ForEach(plan.repos) { change in
                box {
                    Text(verbatim: change.repo.configKey).fontWeight(.medium)
                    if !change.addedPaths.isEmpty {
                        Text(verbatim: "Adds protected paths: \(change.addedPaths.joined(separator: ", "))")
                            .foregroundStyle(.secondary)
                    }
                    ForEach(change.playbooks) { playbook in
                        Text("\(playbook.label) playbook\(playbook.replaces ? ", replacing yours" : ""):")
                            .foregroundStyle(.secondary)
                        Text(verbatim: playbook.text).monospaced()
                    }
                }
            }
            if let warning = plan.inFlightWarning {
                Text(verbatim: "Warn past this many building: \(now.inFlightWarning.map(String.init) ?? "no warning") → \(warning)")
            }
            if let minutes = plan.buildTimeoutMinutes {
                Text(verbatim: "Time limit (min): \(now.buildTimeoutMinutes) → \(minutes)")
            }
        }
        .font(.caption)
        .textSelection(.enabled)
    }

    private func confirmation(_ key: String) -> Binding<Bool> {
        Binding(get: { confirmed.contains(key) }, set: { on in
            if on { confirmed.insert(key) } else { confirmed.remove(key) }
        })
    }

    private func box(@ViewBuilder _ content: () -> some View) -> some View {
        VStack(alignment: .leading, spacing: 4, content: content)
            .padding(10)
            .frame(maxWidth: .infinity, alignment: .leading)
            .overlay(RoundedRectangle(cornerRadius: 6).stroke(.quaternary))
    }
}
