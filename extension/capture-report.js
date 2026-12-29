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
 * loudest level seen, `microphoneLabel` is null when the microphone is left out,
 * and `textTurns` counts the turns that came back with words in them.
 */
export function createCaptureStats() {
  return {
    samples: 0,
    tabPeak: 0,
    microphoneLabel: null,
    microphonePeak: 0,
    speechStarts: 0,
    textTurns: 0,
  };
}

/** Why a capture produced no text, or null when it did. */
export function explainNoText(stats) {
  if (stats.textTurns > 0) return null;
  if (stats.samples === 0)
    return "Chrome didn't pass on any sound, so nothing was heard. Reload the extension and try again.";

  const usesMicrophone = stats.microphoneLabel !== null;
  const tabSilent = stats.tabPeak < SILENT_LEVEL;
  const microphoneSilent = usesMicrophone && stats.microphonePeak < SILENT_LEVEL;
  const parts = [];
  if (stats.speechStarts > 0)
    parts.push(
      "Something sounded like speech, but no words came back. If people were talking, check Settings → Voice in Yarvis.",
    );
  else if (tabSilent && (microphoneSilent || !usesMicrophone)) parts.push("Only silence came in.");
  else parts.push("Sound came in, but no speech was detected in it.");
  if (tabSilent)
    parts.push(
      "The tab was silent. If others were talking, check you pressed Listen on their tab.",
    );
  if (microphoneSilent)
    parts.push(
      `Your microphone (${stats.microphoneLabel}) was silent. Pick the one your meeting uses, then try again.`,
    );
  return parts.join(" ");
}
