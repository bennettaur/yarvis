import SwiftUI
import YarvisClient

/// Settings → Telegram: the bot token, the chat-id allowlist and the OTP gate.
/// The token and allowlist are write-only secrets; saving any of them restarts
/// the sidecar so the bot picks the change up.
struct SettingsTelegramTab: View {
    let settings: SettingsModel
    private var client: YarvisClient { settings.client }
    @State private var secrets: [SecretStatus] = []
    @State private var window = TelegramOtpWindow(minutes: nil, defaultMinutes: nil)
    @State private var error: String?
    @State private var busy = false
    /// A fresh OTP secret being enrolled, held only until it's saved or cancelled.
    @State private var pendingOtpSecret: String?
    @State private var otpWindow = ""

    var body: some View {
        VStack(alignment: .leading, spacing: 18) {
            SettingsSectionHeader(title: "Telegram", blurb: "Chat with Yarvis from Telegram. Create a bot with @BotFather, paste its token below, then message your bot /whoami to get your chat id and add it to the allowlist. Only listed chat ids can talk to the bot.")
            SecretField(label: "Bot token", helper: "The HTTP API token @BotFather gives you (e.g. 123456:ABC-DEF...).",
                        present: isPresent(TelegramSettings.botTokenKey), placeholder: "123456:ABC-DEF1234ghIkl...",
                        busy: busy,
                        onSave: { v in await save(TelegramSettings.botTokenKey, v) },
                        onClear: { Task { await clear(TelegramSettings.botTokenKey) } })
            SecretField(label: "Allowed chat ids", helper: "Comma-separated Telegram chat ids allowed to use the bot. Until one is set, the bot replies only to /whoami so you can discover yours.",
                        present: isPresent(TelegramSettings.allowedChatIdsKey), placeholder: "123456789, 987654321",
                        masked: false, busy: busy,
                        onSave: { v in await save(TelegramSettings.allowedChatIdsKey, v) },
                        onClear: { Task { await clear(TelegramSettings.allowedChatIdsKey) } })
            otp
            ErrorLine(text: error)
        }
        .task { await refresh() }
        // The secret isn't saved until enrollment finishes, so it doesn't outlive this screen either.
        .onDisappear { pendingOtpSecret = nil }
    }

    private var otp: some View {
        let enabled = isPresent(TelegramSettings.otpSecretKey)
        return VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text("Two-factor unlock (OTP)").font(.callout.weight(.medium))
                Spacer()
                StatusDot(state: enabled)
                Text(enabled ? "enabled" : "disabled").font(.caption).foregroundStyle(.secondary)
            }
            SettingsHint("Require a one-time code before the bot will act. Send /unlock <code> in Telegram with the current code from your authenticator to open a window; it relocks when the window expires and on restart.")
            if let secret = pendingOtpSecret {
                SettingsCard {
                    SettingsHint("Add this to your authenticator app (type the setup key, or paste the otpauth URI), then save. The code never leaves your authenticator.")
                    VStack(alignment: .leading, spacing: 2) {
                        Text("Setup key").font(.caption).foregroundStyle(.secondary)
                        Text(TelegramSettings.formatSecretForDisplay(secret))
                            .font(.system(.body, design: .monospaced)).textSelection(.enabled)
                    }
                    VStack(alignment: .leading, spacing: 2) {
                        Text("otpauth URI").font(.caption).foregroundStyle(.secondary)
                        Text(TelegramSettings.otpauthUri(secret: secret, account: "Telegram"))
                            .font(.system(.caption, design: .monospaced)).textSelection(.enabled)
                    }
                    HStack {
                        Text("Re-auth window (min)").font(.caption).foregroundStyle(.secondary)
                        TextField("Re-auth window (min)", text: $otpWindow,
                                  prompt: Text(window.defaultMinutes.map(String.init) ?? ""))
                            .labelsHidden().textFieldStyle(.roundedBorder).frame(width: 80)
                            .help("How many minutes a chat stays unlocked after a valid code before it has to send one again.")
                        Button("Save & enable") { Task { await enableOtp(secret) } }
                            .buttonStyle(.borderedProminent).disabled(busy)
                        Button("Cancel") { pendingOtpSecret = nil }.disabled(busy)
                    }
                }
            } else if enabled {
                HStack {
                    Button("Regenerate") { pendingOtpSecret = TelegramSettings.generateOtpSecret() }.disabled(busy)
                    Button("Disable", role: .destructive) { Task { await disableOtp() } }.disabled(busy)
                }
            } else {
                Button("Enable OTP") { pendingOtpSecret = TelegramSettings.generateOtpSecret() }
                    .buttonStyle(.borderedProminent).disabled(busy)
            }
        }
    }

    private func isPresent(_ key: String) -> Bool {
        secrets.first { $0.key == key }?.present ?? false
    }

    private func refresh() async {
        do {
            async let status = client.secretStatus()
            async let saved = client.telegramOtpWindow()
            (secrets, window) = try await (status, saved)
            otpWindow = window.minutes.map(String.init) ?? ""
            error = nil
        } catch {
            self.error = error.localizedDescription
        }
    }

    /// Runs one change, restarts the sidecar so the bot sees it, and reloads.
    /// Answers whether the change was stored and the sidecar restarted.
    @discardableResult
    private func change(_ action: () async throws -> Void) async -> Bool {
        busy = true
        error = nil
        defer { busy = false }
        do {
            try await action()
            try await client.restartSidecarAndWait()
            settings.sidecarRestarted()
            await refresh()
            return true
        } catch {
            self.error = error.localizedDescription
            return false
        }
    }

    private func save(_ key: String, _ value: String) async -> Bool {
        await change { try await client.setSecret(key, value: value) }
    }

    private func clear(_ key: String) async {
        await change { try await client.deleteSecret(key) }
    }

    /// The window is saved before the secret, so the gate never turns on with
    /// a stale or missing window.
    private func enableOtp(_ secret: String) async {
        let minutes: Int?
        switch TelegramSettings.otpWindow(otpWindow) {
        case .success(let m): minutes = m
        case .failure(let problem):
            error = problem.localizedDescription
            return
        }
        await change {
            try await client.setTelegramOtpWindowMinutes(minutes)
            try await client.setSecret(TelegramSettings.otpSecretKey, value: secret)
            pendingOtpSecret = nil
        }
    }

    private func disableOtp() async {
        await change {
            try await client.deleteSecret(TelegramSettings.otpSecretKey)
            try await client.setTelegramOtpWindowMinutes(nil)
        }
    }
}
