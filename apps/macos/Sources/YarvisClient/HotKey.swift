import Foundation

/// The shortcut that summons Omni Chat from anywhere, as the Tauri app
/// registers it (`OMNI_CHAT_SHORTCUT` in `src-tauri/src/lib.rs`).
public let omniChatHotKey = "Control+Shift+Space"

/// A global shortcut in the form Carbon's `RegisterEventHotKey` takes: a
/// virtual key code and its modifier mask. The values are Carbon's
/// (`kVK_*`, `controlKey` and so on), written out so this module stays
/// free of AppKit and Carbon.
public struct HotKeyCombo: Equatable, Sendable {
    public var keyCode: UInt32
    public var modifiers: UInt32
    /// How a Mac menu writes it, such as "⌃⇧Space".
    public var display: String

    public static let command: UInt32 = 1 << 8
    public static let shift: UInt32 = 1 << 9
    public static let option: UInt32 = 1 << 11
    public static let control: UInt32 = 1 << 13
}

/// Reads an accelerator in the Tauri app's form, such as
/// "Control+Shift+Space": modifiers then one key, joined by "+", in any
/// case. The key is a letter, a digit, Space, Return or Tab. Nil when it
/// has no modifier, no key, two keys, a repeated modifier, or a key or
/// modifier it doesn't know.
public func parseHotKey(_ accelerator: String) -> HotKeyCombo? {
    var modifiers: UInt32 = 0
    var key: (code: UInt32, name: String)?
    for part in accelerator.split(separator: "+", omittingEmptySubsequences: false) {
        let token = part.trimmingCharacters(in: .whitespaces).lowercased()
        if let modifier = hotKeyModifiers[token] {
            guard modifiers & modifier == 0 else { return nil }
            modifiers |= modifier
        } else if let found = hotKeyCodes[token] {
            guard key == nil else { return nil }
            key = (found, token.count == 1 ? token.uppercased() : token.capitalized)
        } else {
            return nil
        }
    }
    guard let key, modifiers != 0 else { return nil }
    // Apple's menu order: Control, Option, Shift, Command.
    let symbols = [(HotKeyCombo.control, "⌃"), (HotKeyCombo.option, "⌥"),
                   (HotKeyCombo.shift, "⇧"), (HotKeyCombo.command, "⌘")]
        .filter { modifiers & $0.0 != 0 }.map(\.1).joined()
    return HotKeyCombo(keyCode: key.code, modifiers: modifiers, display: symbols + key.name)
}

private let hotKeyModifiers: [String: UInt32] = [
    "control": HotKeyCombo.control, "ctrl": HotKeyCombo.control,
    "shift": HotKeyCombo.shift,
    "option": HotKeyCombo.option, "alt": HotKeyCombo.option,
    "command": HotKeyCombo.command, "cmd": HotKeyCombo.command, "super": HotKeyCombo.command,
]

/// Carbon's `kVK_ANSI_*` codes, which follow the keys' places on a US
/// keyboard rather than the alphabet.
private let hotKeyCodes: [String: UInt32] = [
    "a": 0x00, "s": 0x01, "d": 0x02, "f": 0x03, "h": 0x04, "g": 0x05, "z": 0x06, "x": 0x07,
    "c": 0x08, "v": 0x09, "b": 0x0B, "q": 0x0C, "w": 0x0D, "e": 0x0E, "r": 0x0F, "y": 0x10,
    "t": 0x11, "1": 0x12, "2": 0x13, "3": 0x14, "4": 0x15, "6": 0x16, "5": 0x17, "9": 0x19,
    "7": 0x1A, "8": 0x1C, "0": 0x1D, "o": 0x1F, "u": 0x20, "i": 0x22, "p": 0x23, "l": 0x25,
    "j": 0x26, "k": 0x28, "n": 0x2D, "m": 0x2E,
    "return": 0x24, "enter": 0x24, "tab": 0x30, "space": 0x31,
]
