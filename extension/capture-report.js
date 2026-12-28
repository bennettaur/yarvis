// Measures what a capture hears and explains one that ended without any text,
// kept apart from the capture itself so it can be tested.

/**
 * Loudness (RMS, 0..1) under which a source counts as silent. That is -60 dBFS,
 * well below quiet speech; a wrong or muted microphone gives zeros or close to it.
 */
const SILENT_LEVEL = 0.001;

/** Loudness of some samples, 0..1. */
export function loudness(samples) {
  let sum = 0;
  for (const sample of samples) sum += sample * sample;
  return Math.sqrt(sum / Math.max(1, samples.length));
}

/**
 * What one capture has received so far. `tabPeak` and `microphonePeak` are the
 * loudest level seen, and `microphone` is its name, or null when it is left out.
 */
export function createCaptureStats() {
  return {
    samples: 0,
    tabPeak: 0,
    microphone: null,
    microphonePeak: 0,
    speechStarts: 0,
    turns: 0,
  };
}

/** Why a capture produced no text, or null when it did. */
export function explainNoText(stats) {
  if (stats.turns > 0) return null;
  if (stats.samples === 0)
    return "Chrome didn't pass on any sound, so nothing was heard. Reload the extension and try again.";
  if (stats.speechStarts > 0)
    return "Yarvis heard speech, but speech to text found no words in it. Check Settings → Voice in Yarvis.";

  const usesMicrophone = stats.microphone !== null;
  const microphoneSilent = usesMicrophone && stats.microphonePeak < SILENT_LEVEL;
  const microphoneNote = `Your microphone (${stats.microphone}) was silent. Pick the one your meeting uses, then try again.`;
  if (stats.tabPeak < SILENT_LEVEL && (microphoneSilent || !usesMicrophone))
    return usesMicrophone
      ? `Only silence came in. ${microphoneNote}`
      : "Only silence came in from the tab. Tick Include my microphone to add your side.";
  const heard = "Sound came in, but no speech was detected in it.";
  return microphoneSilent ? `${heard} ${microphoneNote}` : heard;
}
