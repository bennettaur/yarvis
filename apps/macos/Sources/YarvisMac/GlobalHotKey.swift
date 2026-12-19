import Carbon.HIToolbox
import YarvisClient

/// A shortcut that works while another app is in front, through Carbon's
/// `RegisterEventHotKey`. Unlike a global `NSEvent` monitor it needs no
/// Accessibility permission, and the key press goes only to this app.
@MainActor
final class GlobalHotKey {
    private var hotKey: EventHotKeyRef?
    private var handler: EventHandlerRef?
    private let action: @MainActor () -> Void

    /// Nil when macOS refuses the shortcut, usually because another app
    /// already holds it.
    init?(_ combo: HotKeyCombo, action: @escaping @MainActor () -> Void) {
        self.action = action
        var pressed = EventTypeSpec(eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
        let installed = InstallEventHandler(GetApplicationEventTarget(), { _, _, userData in
            guard let userData else { return OSStatus(eventNotHandledErr) }
            let hotKey = Unmanaged<GlobalHotKey>.fromOpaque(userData).takeUnretainedValue()
            // Carbon delivers application events on the main thread.
            MainActor.assumeIsolated { hotKey.action() }
            return noErr
        }, 1, &pressed, Unmanaged.passUnretained(self).toOpaque(), &handler)
        guard installed == noErr else { return nil }
        // 'YRVS': the id only has to tell this app's shortcuts apart.
        let id = EventHotKeyID(signature: OSType(0x5952_5653), id: 1)
        let registered = RegisterEventHotKey(combo.keyCode, combo.modifiers, id, GetApplicationEventTarget(),
                                             0, &hotKey)
        guard registered == noErr else {
            unregister()
            return nil
        }
    }

    /// Gives the shortcut back. Called before dropping the object, since the
    /// handler holds an unretained pointer to it.
    func unregister() {
        if let hotKey { UnregisterEventHotKey(hotKey) }
        if let handler { RemoveEventHandler(handler) }
        hotKey = nil
        handler = nil
    }
}
