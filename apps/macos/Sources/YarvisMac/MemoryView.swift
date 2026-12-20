import SwiftUI
import YarvisClient

/// The Memory page: a tab strip over the memories, activity log, agent
/// todos, artifacts and projects.
struct MemoryView: View {
    @Bindable var model: MemoryModel

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Picker("Tab", selection: $model.tab) {
                ForEach(MemoryModel.Tab.allCases) { Text($0.title).tag($0) }
            }
            .pickerStyle(.segmented)
            .labelsHidden()
            .fixedSize()
            switch model.tab {
            case .memories: MemoryLibraryView(model: model.library)
            case .events: MemoryEventsView(model: model.events)
            case .todos: AgentTodosView(model: model.todos)
            case .artifacts: MemoryArtifactsView(model: model.artifacts)
            case .projects: MemoryProjectsView(model: model.projects)
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
        .onAppear { model.appeared() }
    }
}

// MARK: - Shared pieces

/// A timestamp as the web's `toLocaleString` shows it, or the raw text when
/// it doesn't parse.
func memoryDateTime(_ iso: String) -> String {
    parseISODate(iso)?.formatted(date: .numeric, time: .standard) ?? iso
}

/// A date alone, as the web's `toLocaleDateString` shows it.
func memoryDate(_ iso: String) -> String {
    parseISODate(iso)?.formatted(date: .numeric, time: .omitted) ?? iso
}

/// A small coloured label, like the web's kind and status pills.
struct MemoryPill: View {
    let text: String
    let color: Color

    var body: some View {
        Text(text)
            .font(.caption)
            .padding(.horizontal, 5)
            .padding(.vertical, 1)
            .background(color.opacity(0.25), in: RoundedRectangle(cornerRadius: 4))
    }
}

/// The section headings the web writes in small uppercase.
struct MemoryHeading: View {
    let text: String

    init(_ text: String) {
        self.text = text
    }

    var body: some View {
        Text(text.uppercased()).font(.caption.weight(.medium)).foregroundStyle(.secondary)
    }
}

struct MemoryLoading: View {
    let label: String

    var body: some View {
        HStack(spacing: 6) {
            ProgressView().controlSize(.small)
            Text(label).foregroundStyle(.secondary)
        }
    }
}

/// The spinner that shows a load running behind data already on screen.
struct MemoryRefreshing: View {
    let active: Bool

    var body: some View {
        if active { ProgressView().controlSize(.small) }
    }
}

extension View {
    /// Asks before a delete, since none of these can be undone. `item` is
    /// what is waiting on the answer; nil when nothing is.
    func confirmDeletion<Item>(of item: Binding<Item?>, title: String, preview: KeyPath<Item, String>,
                               delete: @escaping (Item) -> Void) -> some View {
        confirmationDialog(title, isPresented: Binding(get: { item.wrappedValue != nil },
                                                       set: { if !$0 { item.wrappedValue = nil } }),
                           presenting: item.wrappedValue) { value in
            Button("Delete", role: .destructive) { delete(value) }
        } message: { value in
            Text("“\(String(value[keyPath: preview].prefix(140)))”\n\nThis can't be undone.")
        }
    }
}

struct MemoryError: View {
    let text: String?

    var body: some View {
        if let text { Text(text).font(.callout).foregroundStyle(.red).textSelection(.enabled) }
    }
}

func memoryKindColor(_ kind: String) -> Color {
    if kind == "note" { return .blue }
    if kind == "doc" { return .purple }
    if kind.hasSuffix("summary") { return .green }
    if kind == "project" { return .orange }
    return .gray
}

// MARK: - Memories

private struct MemoryLibraryView: View {
    @Bindable var model: MemoryLibraryModel
    @State private var pendingDelete: MemoryRecord?

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 20) {
                recap
                quickNote
                ingest
                list
                MemoryError(text: model.error)
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .confirmDeletion(of: $pendingDelete, title: "Delete this memory?", preview: \.content) { memory in
            Task { await model.delete(memory.id) }
        }
    }

    private var recap: some View {
        VStack(alignment: .leading, spacing: 8) {
            MemoryHeading("Recap")
            HStack {
                Button("Today") { Task { await model.runRecap(.day) } }
                    .help("Summarize the tasks you finished and notes you saved since midnight")
                Button("This week") { Task { await model.runRecap(.week) } }
                    .help("Summarize the tasks you finished and notes you saved since Monday")
            }
            .disabled(model.recapBusy)
            if model.recapBusy {
                MemoryLoading(label: "Summarizing…")
            } else if let recap = model.recap {
                VStack(alignment: .leading, spacing: 4) {
                    Text(recap.header.uppercased()).font(.caption).foregroundStyle(.secondary)
                    MarkdownText(recap.recap)
                }
                .padding(12)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: 10))
            }
        }
    }

    private var quickNote: some View {
        VStack(alignment: .leading, spacing: 8) {
            MemoryHeading("Quick note")
            HStack {
                TextField("Note", text: $model.note, prompt: Text("Jot something down…"))
                    .labelsHidden()
                    .onSubmit { Task { await model.addNote() } }
                Button("Add note") { Task { await model.addNote() } }
                    .disabled(model.addingNote)
            }
        }
    }

    private var ingest: some View {
        VStack(alignment: .leading, spacing: 8) {
            MemoryHeading("Ingest document")
            TextField("URL", text: $model.ingestURL, prompt: Text("https://… (fetches and stores the page text)"))
                .labelsHidden()
            TextField("Text", text: $model.ingestText, prompt: Text("…or paste text to ingest"), axis: .vertical)
                .labelsHidden()
                .lineLimit(3...8)
            HStack(spacing: 8) {
                Button("Ingest") { Task { await model.ingest() } }
                    .disabled(model.ingesting)
                if model.ingesting {
                    MemoryLoading(label: "Ingesting…")
                } else if let status = model.status {
                    Text(status).foregroundStyle(.secondary)
                }
            }
        }
    }

    private var list: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                MemoryHeading(model.searching ? "Search results" : "All memories")
                MemoryRefreshing(active: !model.searching && model.refreshing && model.page != nil)
                Picker("Filter memories by kind", selection: $model.kind) {
                    Text("All kinds").tag("")
                    ForEach(memoryFilterKinds, id: \.self) { Text($0).tag($0) }
                }
                .labelsHidden()
                .fixedSize()
                // A search is answered across every kind, so the filter has nothing to act on.
                .disabled(model.searching)
                Spacer()
                TextField("Search memories", text: $model.query, prompt: Text("Search memories…"))
                    .labelsHidden()
                    .frame(minWidth: 120, idealWidth: 200, maxWidth: 280)
                    .onSubmit { Task { await model.runSearch() } }
                Button("Search") { Task { await model.runSearch() } }
                    .disabled(model.searchBusy)
                if model.searchBusy { ProgressView().controlSize(.small) }
                if model.searching {
                    Button("Clear") { model.clearSearch() }.buttonStyle(.link)
                }
            }
            if model.loading {
                MemoryLoading(label: "Loading memories…")
            } else if model.items.isEmpty {
                // A failed first load has nothing to say about what is stored.
                if model.searching || model.page != nil {
                    Text("Nothing stored yet.").foregroundStyle(.secondary)
                }
            } else {
                VStack(spacing: 0) {
                    ForEach(model.items) { m in
                        MemoryRow(memory: m) { pendingDelete = m }
                        if m.id != model.items.last?.id { Divider() }
                    }
                }
                .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: 10))
            }
            // A search returns its own ranked top slice, so paging is the browse's alone.
            if !model.searching, let page = model.page, page.total > MemoryLibraryModel.pageSize {
                HStack {
                    Button("Newer") { model.offset = max(0, model.offset - MemoryLibraryModel.pageSize) }
                        .disabled(model.offset == 0)
                    Button("Older") { model.offset += MemoryLibraryModel.pageSize }
                        .disabled(model.offset + MemoryLibraryModel.pageSize >= page.total)
                    Text("\(model.offset + 1)–\(min(model.offset + MemoryLibraryModel.pageSize, page.total)) of \(page.total)")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                }
            }
        }
    }
}

private struct MemoryRow: View {
    let memory: MemoryRecord
    let delete: () -> Void

    var body: some View {
        HStack(alignment: .top, spacing: 10) {
            MemoryPill(text: memory.kind, color: memoryKindColor(memory.kind))
            VStack(alignment: .leading, spacing: 2) {
                HStack(alignment: .firstTextBaseline, spacing: 6) {
                    if memory.validity != "current" {
                        MemoryPill(text: memory.validity, color: .gray)
                    }
                    Text(memory.content)
                        .foregroundStyle(memory.validity == "current" ? .primary : .secondary)
                        .textSelection(.enabled)
                }
                HStack(spacing: 0) {
                    Text(memoryDateTime(memory.createdAt)
                        + (memory.source.map { " · \($0)" } ?? "")
                        + memoryValidityNote(memory, format: memoryDateTime))
                    if let match = memory.matchPercent {
                        Text(" · \(match)").help(memory.scoreBreakdown ?? "")
                    }
                }
                .font(.caption)
                .foregroundStyle(.tertiary)
            }
            Spacer(minLength: 0)
            Button(action: delete) { Image(systemName: "xmark") }
                .buttonStyle(.borderless)
                .foregroundStyle(.secondary)
                .help("Delete")
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
    }
}
