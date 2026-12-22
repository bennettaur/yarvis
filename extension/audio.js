// Turns captured samples into what the server's /browser/chat/listen takes,
// kept apart from the capture itself so it can be tested.

/** The turn detector's rate. */
export const SPEECH_SAMPLE_RATE = 16_000;

/** A quarter second a post: quick enough for a pause to be noticed, few enough requests. */
const MIN_POST_SAMPLES = SPEECH_SAMPLE_RATE / 4;

/** Past this the server isn't keeping up, and the panel's memory would only grow. */
const MAX_WAITING_SAMPLES = SPEECH_SAMPLE_RATE * 60;

/** The server refuses a post over 1 MiB, which is about 24 s. */
const MAX_POST_SAMPLES = SPEECH_SAMPLE_RATE * 10;

/** Little-endian 16-bit PCM, as base64. */
export function toPcmBase64(samples) {
  const bytes = new Uint8Array(samples.length * 2);
  const view = new DataView(bytes.buffer);
  for (let i = 0; i < samples.length; i++) {
    // The tab and the microphone are added together, which can pass full scale.
    const clamped = Math.max(-1, Math.min(1, samples[i]));
    view.setInt16(i * 2, clamped < 0 ? clamped * 0x8000 : clamped * 0x7fff, true);
  }
  let binary = "";
  // In slices, since a call takes a limited number of arguments.
  for (let i = 0; i < bytes.length; i += 8192)
    binary += String.fromCharCode(...bytes.subarray(i, i + 8192));
  return btoa(binary);
}

/**
 * Posts samples in order, one request at a time: the native host runs requests
 * side by side, so two in flight could arrive swapped. What comes in during a
 * post goes with the next one. `onLost` is called when audio is dropped,
 * because a post failed or too much was waiting.
 */
export function createAudioSender(post, onLost) {
  let waiting = [];
  let waitingSamples = 0;
  let running = null;

  function take() {
    const chunk = new Float32Array(Math.min(waitingSamples, MAX_POST_SAMPLES));
    let filled = 0;
    while (filled < chunk.length) {
      const next = waiting[0];
      const count = Math.min(next.length, chunk.length - filled);
      chunk.set(next.subarray(0, count), filled);
      filled += count;
      if (count === next.length) waiting.shift();
      else waiting[0] = next.subarray(count);
    }
    waitingSamples -= chunk.length;
    return chunk;
  }

  function drop() {
    waiting = [];
    waitingSamples = 0;
    onLost();
  }

  async function postWhile(minimum) {
    while (waitingSamples >= minimum) await post(toPcmBase64(take()));
  }

  return {
    push(samples) {
      if (waitingSamples > MAX_WAITING_SAMPLES) drop();
      waiting.push(samples);
      waitingSamples += samples.length;
      if (running || waitingSamples < MIN_POST_SAMPLES) return;
      running = postWhile(MIN_POST_SAMPLES)
        .catch(drop)
        .finally(() => {
          running = null;
        });
    },
    /** Resolves once everything pushed so far has been posted. */
    async drain() {
      await running;
      await postWhile(1);
    },
  };
}
