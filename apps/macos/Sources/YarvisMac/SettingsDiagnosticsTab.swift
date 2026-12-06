import SwiftUI
import YarvisClient

/// Settings → Diagnostics: the sidecar's log tail. It's the sidecar's
/// in-memory buffer, which resets on a restart; the file named at the bottom
/// is the copy that survives a crash.
struct SettingsDiagnosticsTab: View {
    let client: YarvisClient
    @State private var entries: [LogEntry] = []
    @State private var scopes: [String] = []
    @State private var minLevel = "info"
    @State private var scope = ""
    @State private var contains = ""
    @State private var follow = true
    @State private var error: String?

    /// How often the tail refreshes while following.
    private static let poll: Duration = .seconds(2)

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text("Server log").font(.headline)
                Text("\(entries.count) lines").font(.caption).foregroundStyle(.secondary)
                Spacer()
                Picker("Minimum level", selection: $minLevel) {
                    ForEach(LogLevels.all, id: \.self) { Text("\($0) and above").tag($0) }
                }
                .help("Hide log lines below this level.")
                Picker("Scope", selection: $scope) {
                    Text("all scopes").tag("")
                    ForEach(scopes, id: \.self) { Text($0).tag($0) }
                }
                .help("Show only lines from one part of the server.")
                TextField("Filter text", text: $contains, prompt: Text("filter text"))
                    .textFieldStyle(.roundedBorder).frame(width: 130)
                    .help("Show only lines containing this text.")
            }
            .labelsHidden()
            .controlSize(.small)
            HStack {
                Toggle("Follow", isOn: $follow).help("Keep refreshing the log and scroll to the newest line.")
                Button("Refresh") { Task { await refresh() } }
                Button("Copy") { copyToPasteboard(entries.map(\.formatted).joined(separator: "\n")) }
                    .help("Copy log")
                Spacer()
            }
            .controlSize(.small)
            ErrorLine(text: error)
            tail
            Text("Kept across restarts in server.log, in ~/Library/Logs/com.mikebennett.yarvis/ when the app runs the server. A server you run yourself logs to its standard output.")
                .font(.caption).foregroundStyle(.secondary)
        }
        .task(id: "\(minLevel)|\(scope)|\(contains)|\(follow)") {
            await refresh()
            while follow, !Task.isCancelled {
                try? await Task.sleep(for: Self.poll)
                if Task.isCancelled { break }
                await refresh()
            }
        }
    }

    private var tail: some View {
        ScrollViewReader { proxy in
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 1) {
                    if entries.isEmpty {
                        Text("Nothing logged at this level yet.").foregroundStyle(.tertiary)
                    }
                    ForEach(entries) { entry in
                        (Text("\(entry.clock) ").foregroundColor(.secondary)
                            + Text("\(entry.level.uppercased()) ").foregroundColor(Self.color(entry.level))
                            + Text(entry.scope.map { "[\($0)] " } ?? "").foregroundColor(.blue)
                            + Text(entry.message))
                            .font(.system(size: 11, design: .monospaced))
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .id(entry.seq)
                    }
                }
                .textSelection(.enabled)
                .padding(6)
            }
            .frame(height: 320)
            .background(.background.opacity(0.6), in: RoundedRectangle(cornerRadius: 6))
            .overlay(RoundedRectangle(cornerRadius: 6).strokeBorder(.quaternary))
            // Keep the newest line in view while following, not while reading back.
            .onChange(of: entries.last?.seq) { _, last in
                if follow, let last { proxy.scrollTo(last, anchor: .bottom) }
            }
        }
    }

    private static func color(_ level: String) -> Color {
        switch level {
        case "warn": return .orange
        case "error": return .red
        default: return .secondary
        }
    }

    private func refresh() async {
        do {
            let page = try await client.logs(minLevel: minLevel, scope: scope, contains: contains)
            entries = page.entries
            scopes = page.scopes
            error = nil
        } catch {
            // A filter change cancels the load in flight; that isn't a failure to show.
            if Task.isCancelled { return }
            self.error = error.localizedDescription
        }
    }
}
