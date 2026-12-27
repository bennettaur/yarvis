import Foundation

// What a rendered page would hide in text a session wrote, as the web's
// `lib/hiddenText.ts`. Matching goes by scalar, never by `Character`, since an
// invisible scalar joins the character before it.

/// Characters that show as nothing, or change the direction text reads in.
private func isInvisible(_ scalar: Unicode.Scalar) -> Bool {
    switch scalar.value {
    case 0x00...0x08, 0x0B, 0x0C, 0x0E...0x1F, 0x7F...0x9F, 0xAD, 0x34F, 0x61C, 0x115F, 0x1160, 0x17B4, 0x17B5,
         0x180B...0x180F, 0x200B...0x200F, 0x202A...0x202E, 0x2060...0x206F, 0x2800, 0x3164, 0xFE00...0xFE0E,
         0xFEFF, 0xFFA0, 0xFFF9...0xFFFB, 0x1D173...0x1D17A, 0xE0000...0xE0FFF:
        return true
    default:
        return false
    }
}

/// `text` with each invisible character written out, such as `⟦U+200B⟧`.
public func showInvisible(_ text: String) -> String {
    var out = String.UnicodeScalarView()
    for scalar in text.unicodeScalars {
        if isInvisible(scalar) {
            out.append(contentsOf: String(format: "⟦U+%04X⟧", scalar.value).unicodeScalars)
        } else {
            out.append(scalar)
        }
    }
    return String(out)
}

private func matches(_ pattern: String, _ text: String, _ options: NSRegularExpression.Options = []) -> [NSTextCheckingResult] {
    guard let regex = try? NSRegularExpression(pattern: pattern, options: options) else { return [] }
    return regex.matches(in: text, range: NSRange(location: 0, length: (text as NSString).length))
}

/// The host a link's text or target names. A browser reads `a@b` as host `b`.
private func hostOf(_ text: String) -> String? {
    let url = text.trimmingCharacters(in: .whitespacesAndNewlines)
        .replacingOccurrences(of: #"^(https?://)?[^/\\?#\s]*@"#, with: "$1", options: [.regularExpression, .caseInsensitive])
    guard let match = matches(#"^(?:https?://)?((?:[a-z0-9-]+\.)+[a-z]{2,})(?:[/:?#]|\z)"#, url, .caseInsensitive).first
    else { return nil }
    return (url as NSString).substring(with: match.range(at: 1)).lowercased()
}

/// What a rendered page would hide in `text`, one line each.
public func hiddenParts(_ text: String) -> [String] {
    var found: [String] = []
    let invisible = text.unicodeScalars.filter(isInvisible).count
    if invisible > 0 { found.append("\(invisible) invisible or direction-changing character(s)") }
    let comments = matches("<!--", text).count
    if comments > 0 { found.append("\(comments) HTML comment(s)") }
    let collapsed = matches("<details", text, .caseInsensitive).count
    if collapsed > 0 { found.append("\(collapsed) collapsed section(s)") }
    let source = text as NSString
    for link in matches(#"\[([^\]\n]+)\]\(\s*<?([^)\s>]+)"#, text) {
        let label = source.substring(with: link.range(at: 1))
        let target = source.substring(with: link.range(at: 2))
        if let shown = hostOf(label), shown != hostOf(target) {
            found.append("a link that reads \"\(showInvisible(label))\" but goes to \(showInvisible(target))")
        }
    }
    return found
}
