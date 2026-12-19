import SwiftUI
import YarvisClient

/// The sidebar's Keep awake switch: the server keeps its Mac from sleeping
/// while idle. Hidden on a server that can't (anything but macOS) and until
/// it has answered. Filled whenever the Mac is kept awake, heads-down mode
/// included. Re-read every 30 seconds, since heads-down mode can change it.
struct KeepAwakeToggle: View {
    let client: YarvisClient
    @State private var status: KeepAwakeStatus?
    @State private var busy = false

    var body: some View {
        // A stack rather than a Group, so `.task` runs while nothing shows yet.
        VStack(spacing: 0) {
            if let status, status.supported {
                Button { toggle(status) } label: {
                    Label("Keep awake", systemImage: status.active ? "cup.and.saucer.fill" : "cup.and.saucer")
                        .foregroundStyle(status.active ? Color.accentColor : .primary)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .padding(.vertical, 4)
                .padding(.horizontal, 6)
                .disabled(busy)
                .help("Keep awake: \(status.hint)")
                .accessibilityValue(status.active ? "On" : "Off")
            }
        }
        .task {
            while !Task.isCancelled {
                if let next = try? await client.keepAwake() { status = next }
                try? await Task.sleep(for: .seconds(30))
            }
        }
    }

    private func toggle(_ current: KeepAwakeStatus) {
        busy = true
        Task {
            defer { busy = false }
            // Left as it was on a failure; the next read shows where it stands.
            if let next = try? await client.setKeepAwake(!current.on) { status = next }
        }
    }
}

/// How the Keep awake switch keeps the server's Mac up, and whether
/// heads-down mode turns it on by itself. In Settings → Assistant and on the
/// Heads down page, as on the web; each tick saves at once.
struct KeepAwakeSection: View {
    let client: YarvisClient
    @State private var config: KeepAwakeConfig?
    @State private var saving = false
    @State private var error: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            SettingsSectionHeader(title: "Keep awake", blurb: "The Keep awake button in the nav stops the Mac Yarvis's server runs on from sleeping while idle, so its agents keep working. Closing a laptop's lid still puts it to sleep, and it turns off when the server stops.")
            if let config {
                check("Keep the display on too",
                      hint: "Otherwise the screen can still turn off and lock while Yarvis keeps working.",
                      isOn: config.keepDisplayOn) { var next = config; next.keepDisplayOn = $0; save(next) }
                check("Keep awake while heads-down mode runs",
                      hint: "Turns on by itself while a heads-down run is going, and off once it stops or pauses.",
                      isOn: config.duringHeadsDown) { var next = config; next.duringHeadsDown = $0; save(next) }
            }
            ErrorLine(text: error)
        }
        .task {
            do { config = try await client.keepAwakeConfig() } catch { self.error = error.localizedDescription }
        }
    }

    private func check(_ label: String, hint: String, isOn: Bool, set: @escaping (Bool) -> Void) -> some View {
        Toggle(isOn: Binding(get: { isOn }, set: set)) {
            VStack(alignment: .leading, spacing: 1) {
                Text(label)
                Text(hint).font(.caption).foregroundStyle(.secondary)
            }
        }
        .disabled(saving)
    }

    private func save(_ next: KeepAwakeConfig) {
        saving = true
        error = nil
        Task {
            defer { saving = false }
            do { config = try await client.saveKeepAwakeConfig(next) } catch { self.error = error.localizedDescription }
        }
    }
}
