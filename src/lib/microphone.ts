/**
 * Which microphone this browser records from.
 *
 * Kept in localStorage rather than with the server's voice settings: a device
 * id only means something to the browser and origin that issued it.
 */

const MICROPHONE_KEY = "yarvis.microphone";

export const NO_SPEECH_MESSAGE =
  "Didn't hear anything, so the recording was dropped. Check your microphone in Settings → Voice.";

export interface Microphone {
  id: string;
  /** Blank until the user has allowed this page to use a microphone. */
  label: string;
}

/** The picked microphone's id; "" leaves the choice to the browser. */
export function savedMicrophoneId(): string {
  return localStorage.getItem(MICROPHONE_KEY) ?? "";
}

export function saveMicrophoneId(id: string): void {
  if (id) localStorage.setItem(MICROPHONE_KEY, id);
  else localStorage.removeItem(MICROPHONE_KEY);
}

export async function listMicrophones(): Promise<Microphone[]> {
  const devices = (await navigator.mediaDevices?.enumerateDevices?.()) ?? [];
  return (
    devices
      // Chrome lists its default and communications picks again under these ids,
      // and a browser hides every id until the microphone is allowed.
      .filter(
        (d) => d.kind === "audioinput" && !["", "default", "communications"].includes(d.deviceId),
      )
      .map((d) => ({ id: d.deviceId, label: d.label }))
  );
}

/** Opens the picked microphone, or the browser's own choice when it isn't connected. */
export async function openMicrophone(): Promise<MediaStream> {
  const processing = { echoCancellation: true, noiseSuppression: true, autoGainControl: true };
  const id = savedMicrophoneId();
  if (id) {
    try {
      // `exact`, because Chrome can open its default microphone despite an `ideal` id.
      return await navigator.mediaDevices.getUserMedia({
        audio: { ...processing, deviceId: { exact: id } },
      });
    } catch (e) {
      const missing =
        e instanceof Error && (e.name === "OverconstrainedError" || e.name === "NotFoundError");
      if (!missing) throw e;
    }
  }
  return navigator.mediaDevices.getUserMedia({ audio: processing });
}
