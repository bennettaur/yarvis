import AVFoundation
import CoreAudio
import Foundation

/// The microphones on this Mac, and which one Yarvis records from. The pick is
/// kept on this Mac, since a device's id means nothing on another one.
enum Microphones {
    struct Microphone: Identifiable, Equatable {
        let id: String
        let name: String
    }

    private static let pickedKey = "voice.microphone"

    /// The picked microphone's id; "" follows the system's default input.
    static var picked: String {
        get { UserDefaults.standard.string(forKey: pickedKey) ?? "" }
        set { UserDefaults.standard.set(newValue, forKey: pickedKey) }
    }

    static func all() -> [Microphone] {
        AVCaptureDevice.DiscoverySession(deviceTypes: [.microphone], mediaType: .audio, position: .unspecified)
            .devices.map { Microphone(id: $0.uniqueID, name: $0.localizedName) }
    }

    /// Core Audio's id for the picked microphone, or nil when none is picked
    /// or it isn't connected, which leaves the system's default input.
    static func pickedDevice() -> AudioDeviceID? {
        guard !picked.isEmpty else { return nil }
        var address = AudioObjectPropertyAddress(mSelector: kAudioHardwarePropertyTranslateUIDToDevice,
                                                 mScope: kAudioObjectPropertyScopeGlobal,
                                                 mElement: kAudioObjectPropertyElementMain)
        var uid = picked as CFString
        var device = AudioDeviceID(kAudioObjectUnknown)
        var size = UInt32(MemoryLayout<AudioDeviceID>.size)
        let status = withUnsafeMutablePointer(to: &uid) {
            AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &address,
                                       UInt32(MemoryLayout<CFString>.size), $0, &size, &device)
        }
        return status == noErr && device != kAudioObjectUnknown ? device : nil
    }
}
