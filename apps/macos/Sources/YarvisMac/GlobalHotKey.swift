import Carbon.HIToolbox
import YarvisClient

/// A shortcut that works while another app is in front, through Carbon's
/// `RegisterEventHotKey`. Unlike a global `NSEvent` monitor it needs no
/// Accessibility permission, and the key press goes only to this app.
@MainActor
final class GlobalHotKey {
    // Unsafe only so deinit can reach them; the class is main-actor bound.
    nonisolated(unsafe) private var hotKey: EventHotKeyRef?
    nonisolated(unsafe) private var handler: EventHandlerRef?
    private static let id = EventHotKeyID(signature: OSType(0x5952_5653), id: 1)
    private let action: @MainActor () -> Void

    /// Nil when macOS refuses the shortcut, usually because another app
    /// already holds it.
    init?(_ combo: HotKeyCombo, action: @escaping @MainActor () -> Void) {
        self.action = action
        var pressed = EventTypeSpec(eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
        let installed = InstallEventHandler(GetApplicationEventTarget(), { _, event, userData in
            guard let userData else { return OSStatus(eventNotHandledErr) }
            var pressedId = EventHotKeyID()
            let read = GetEventParameter(event, EventParamName(kEventParamDirectObject), EventParamType(typeEventHotKeyID),
                                         nil, MemoryLayout<EventHotKeyID>.size, nil, &pressedId)
            guard read == noErr, pressedId.signature == GlobalHotKey.id.signature,
                  pressedId.id == GlobalHotKey.id.id else { return OSStatus(eventNotHandledErr) }
            let hotKey = Unmanaged<GlobalHotKey>.fromOpaque(userData).takeUnretainedValue()
            // Carbon delivers application events on the main thread.
            MainActor.assumeIsolated { hotKey.action() }
            return noErr
        }, 1, &pressed, Unmanaged.passUnretained(self).toOpaque(), &handler)
        guard installed == noErr else { return nil }
        // 'YRVS': the id only has to tell this app's shortcuts apart.
        let registered = RegisterEventHotKey(combo.keyCode, combo.modifiers, Self.id, GetApplicationEventTarget(),
                                             0, &hotKey)
        guard registered == noErr else {
            unregister()
            return nil
        }
    }

    /// The handler holds an unretained pointer to this object, so it goes first.
    deinit {
        if let hotKey { UnregisterEventHotKey(hotKey) }
        if let handler { RemoveEventHandler(handler) }
    }

    /// Gives the shortcut back.
    func unregister() {
        if let hotKey { UnregisterEventHotKey(hotKey) }
        if let handler { RemoveEventHandler(handler) }
        hotKey = nil
        handler = nil
    }
}
