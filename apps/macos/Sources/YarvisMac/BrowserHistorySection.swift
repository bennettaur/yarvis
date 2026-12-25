import SwiftUI
import YarvisClient

/// How long recorded Chrome pages are kept, and the button that deletes them
/// all. In Settings → Assistant, as on the web.
struct BrowserHistorySection: View {
    let client: YarvisClient
    @State private var status: BrowserHistoryStatus?
    @State private var days = ""
    @State private var busy = false
    @State private var confirming = false
    @State private var notice: String?
    @State private var error: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            SettingsSectionHeader(title: "Browsing history", blurb: "Yarvis can remember which pages you view in Chrome, so you can ask it what you were doing. It's off until you turn it on in the Yarvis extension's popup, in each Chrome profile. The popup also pauses it and lists the sites to leave out.")
            if let status {
                Text(status.stored())
                HStack {
                    Text("Delete pages after (days)")
                    TextField("Delete pages after (days)", text: $days)
                        .labelsHidden().textFieldStyle(.roundedBorder).frame(width: 80)
                        .onSubmit(save)
                    Button("Save", action: save).disabled(busy)
                    Button("Delete everything", role: .destructive) { confirming = true }.disabled(busy)
                }
            }
            if let notice { Text(notice).font(.caption).foregroundStyle(.secondary) }
            ErrorLine(text: error)
        }
        .task { await run(nil) { try await client.browserHistory() } }
        .confirmationDialog("Delete every page visit Yarvis has recorded? This can't be undone.",
                            isPresented: $confirming) {
            Button("Delete everything", role: .destructive) {
                Task { await run("Deleted.") { try await client.deleteBrowserHistory() } }
            }
        }
    }

    private func save() {
        guard let value = BrowserHistoryStatus.retentionDays(from: days) else {
            notice = nil
            error = "Enter a whole number of days from 1 to \(BrowserHistoryStatus.maxRetentionDays)."
            return
        }
        Task { await run("Saved.") { try await client.saveBrowserHistoryRetention(days: value) } }
    }

    private func run(_ done: String?, _ action: () async throws -> BrowserHistoryStatus) async {
        busy = true
        error = nil
        notice = nil
        defer { busy = false }
        do {
            let next = try await action()
            status = next
            days = String(next.retentionDays)
            notice = done
        } catch {
            self.error = error.localizedDescription
        }
    }
}
