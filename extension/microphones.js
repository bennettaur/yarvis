// Which microphone the side panel records from. A meeting has its own picker, so
// the one it uses is often not Chrome's default. The app's src/lib/microphone.ts
// does the same; the extension is loaded from its own folder, so it can't share it.

/** The microphones to choose from. Empty until Chrome has allowed the extension to use one. */
export async function listMicrophones() {
  const devices = await navigator.mediaDevices.enumerateDevices();
  return (
    devices
      // Chrome lists its default and communications picks again under these ids,
      // and hides every id until the microphone is allowed.
      .filter(
        (device) =>
          device.kind === "audioinput" &&
          !["", "default", "communications"].includes(device.deviceId),
      )
      .map((device) => ({ id: device.deviceId, label: device.label }))
  );
}

/**
 * What the picker offers, as `{ id, label }`; "" is Chrome's default. A picked
 * microphone that isn't connected stays in the list, since it is used again once
 * it is plugged back in.
 */
export function microphoneChoices(microphones, pickedId) {
  if (microphones.length === 0) return [];
  const choices = [
    { id: "", label: "Chrome's default microphone" },
    ...microphones.map(({ id, label }) => ({ id, label: label || "Microphone" })),
  ];
  if (!choices.some(({ id }) => id === pickedId))
    choices.push({ id: pickedId, label: "Your pick (not connected, using the default)" });
  return choices;
}

/** Opens the picked microphone, or Chrome's default when `id` is "" or isn't connected. */
export async function openMicrophone(id) {
  const processing = { echoCancellation: true, noiseSuppression: true, autoGainControl: true };
  if (id) {
    try {
      // `exact`, because Chrome can open its default microphone despite an `ideal` id.
      return await navigator.mediaDevices.getUserMedia({
        audio: { ...processing, deviceId: { exact: id } },
      });
    } catch (error) {
      if (!["OverconstrainedError", "NotFoundError"].includes(error.name)) throw error;
    }
  }
  return navigator.mediaDevices.getUserMedia({ audio: processing });
}
