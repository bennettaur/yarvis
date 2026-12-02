import Foundation

/// The Telegram bot's secret keys and OTP enrollment, matching the web's
/// `TelegramSection` and `lib/otp.ts`. The secret is made here so it can be
/// shown for enrollment; only the sidecar ever checks a code against it.
public enum TelegramSettings {
    public static let botTokenKey = "telegram_bot_token"
    public static let allowedChatIdsKey = "telegram_allowed_chat_ids"
    public static let otpSecretKey = "telegram_otp_secret"

    private static let base32 = Array("ABCDEFGHIJKLMNOPQRSTUVWXYZ234567")

    /// A base32 TOTP secret. 256 is a multiple of 32, so `% 32` on each random
    /// byte is unbiased; 32 characters is about 160 bits, the RFC's SHA1 key size.
    public static func generateOtpSecret(length: Int = 32) -> String {
        var rng = SystemRandomNumberGenerator()
        return String((0..<length).map { _ in base32[Int(UInt8.random(in: .min ... .max, using: &rng) % 32)] })
    }

    /// The otpauth:// URI authenticator apps import.
    public static func otpauthUri(secret: String, account: String, issuer: String = "Yarvis") -> String {
        var label = CharacterSet.alphanumerics
        label.insert(charactersIn: "-_.!~*'()")
        let path = "\(issuer):\(account)".addingPercentEncoding(withAllowedCharacters: label) ?? ""
        let params = [("secret", secret), ("issuer", issuer), ("algorithm", "SHA1"), ("digits", "6"), ("period", "30")]
        return "otpauth://totp/\(path)?" + params.map { "\($0.0)=\(encodeQueryValue($0.1))" }.joined(separator: "&")
    }

    /// Groups of 4, for typing into an authenticator.
    public static func formatSecretForDisplay(_ secret: String) -> String {
        stride(from: 0, to: secret.count, by: 4).map { i in
            let start = secret.index(secret.startIndex, offsetBy: i)
            return String(secret[start..<(secret.index(start, offsetBy: 4, limitedBy: secret.endIndex) ?? secret.endIndex)])
        }.joined(separator: " ")
    }

    /// The window to save: nil for blank, which tracks the sidecar's default
    /// rather than pinning today's.
    public static func otpWindow(_ raw: String) -> Result<Int?, OtpWindowProblem> {
        let trimmed = raw.trimmingCharacters(in: .whitespaces)
        if trimmed.isEmpty { return .success(nil) }
        guard let minutes = Int(trimmed), minutes >= 1 else {
            return .failure(OtpWindowProblem())
        }
        return .success(minutes)
    }

    public struct OtpWindowProblem: Error, Equatable, LocalizedError {
        public var errorDescription: String? { "OTP window must be a whole number of minutes (≥ 1)." }
    }
}

/// The two Telegram values `get_settings` holds.
public struct TelegramOtpWindow: Sendable, Equatable {
    public var minutes: Int?
    /// The window that applies while `minutes` is nil.
    public var defaultMinutes: Int?

    public init(minutes: Int? = nil, defaultMinutes: Int? = nil) {
        self.minutes = minutes
        self.defaultMinutes = defaultMinutes
    }
}

extension YarvisClient {
    public func telegramOtpWindow() async throws -> TelegramOtpWindow {
        let settings = try Self.decode(JSONValue.self, await core("get_settings"))
        func int(_ key: String) -> Int? {
            if case .number(let n)? = settings[key] { return Int(n) }
            return nil
        }
        return TelegramOtpWindow(minutes: int("telegramOtpWindowMinutes"),
                                 defaultMinutes: int("defaultTelegramOtpWindowMinutes"))
    }

    public func setTelegramOtpWindowMinutes(_ minutes: Int?) async throws {
        _ = try await core("set_telegram_otp_window_minutes",
                           ["value": minutes.map { .number(Double($0)) } ?? .null])
    }
}
