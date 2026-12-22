// Captures a tab's sound, and the user's microphone, and streams it to the
// server, which answers with the text of each finished turn.
//
// A meeting's tab plays everyone but the user, so the microphone is mixed in to
// hear both sides. The capture lives in the side panel: closing it stops it.

import { createAudioSender, SPEECH_SAMPLE_RATE } from "./audio.js";

/**
 * Chrome shows no permission prompt for a side panel, so the first request is
 * made from a page of its own.
 */
async function requireMicrophone() {
  const { state } = await navigator.permissions.query({ name: "microphone" });
  if (state === "granted") return;
  await chrome.tabs.create({ url: chrome.runtime.getURL("microphone.html") });
  throw new Error(
    "Allow the microphone in the tab that opened, then go back to your meeting and press Listen again.",
  );
}

async function openTab(tabId) {
  let streamId;
  try {
    streamId = await chrome.tabCapture.getMediaStreamId({ targetTabId: tabId });
  } catch (error) {
    // Chrome only allows this on a tab where the user has used the extension.
    if (/not been invoked/i.test(error.message))
      throw new Error("Click the Yarvis icon in the toolbar on this tab, then press Listen again.");
    throw error;
  }
  return navigator.mediaDevices.getUserMedia({
    audio: { mandatory: { chromeMediaSource: "tab", chromeMediaSourceId: streamId } },
  });
}

/** Opens the sources and calls `onSamples` with 16 kHz mono samples of them mixed. */
async function openCapture({ tabId, includeMicrophone, onSamples, onEnded }) {
  const streams = [];
  const contexts = [];
  const close = () => {
    for (const stream of streams) for (const track of stream.getTracks()) track.stop();
    for (const context of contexts) context.close().catch(() => {});
  };
  let microphone = null;
  try {
    if (includeMicrophone) await requireMicrophone();
    const tab = await openTab(tabId);
    streams.push(tab);

    // Chrome mutes a captured tab, so its sound is played back from here.
    const playback = new AudioContext();
    contexts.push(playback);
    playback.createMediaStreamSource(tab).connect(playback.destination);

    if (includeMicrophone) {
      microphone = await navigator.mediaDevices.getUserMedia({
        audio: { echoCancellation: true, noiseSuppression: true, autoGainControl: true },
      });
      streams.push(microphone);
    }

    // A context of its own, so Chrome does the resampling and playback keeps
    // its full quality.
    const speech = new AudioContext({ sampleRate: SPEECH_SAMPLE_RATE });
    contexts.push(speech);
    await speech.audioWorklet.addModule("pcm-capture-worklet.js");
    const capture = new AudioWorkletNode(speech, "pcm-capture", {
      channelCount: 1,
      channelCountMode: "explicit",
    });
    capture.port.onmessage = (event) => onSamples(event.data);
    // A node with no path to the output may never be processed.
    const mute = new GainNode(speech, { gain: 0 });
    capture.connect(mute).connect(speech.destination);
    for (const stream of streams) speech.createMediaStreamSource(stream).connect(capture);

    tab
      .getAudioTracks()[0]
      ?.addEventListener("ended", () => onEnded("The tab stopped sharing its sound."));
    microphone
      ?.getAudioTracks()[0]
      ?.addEventListener("ended", () => onEnded("The microphone stopped."));
    // An `ended` event from before those listeners is gone.
    if (streams.some((stream) => stream.getAudioTracks()[0]?.readyState === "ended"))
      throw new Error("The sound stopped before Yarvis could listen. Try again.");
  } catch (error) {
    close();
    throw error;
  }
  return close;
}

/**
 * Starts listening. Rejects when the sound can't be captured; after that,
 * `onEnd` is called once, with a message when it wasn't the user who stopped.
 *
 * `ask(op, fields, onEvent)` and `cancel(id)` are the panel's requests to the
 * server. `onState` gets "listening", "hearing" or "finishing", and `onTurn`
 * the text of each turn. `onWarning` says that something was missed; the
 * capture goes on unless its tab or microphone is what stopped.
 */
export async function listenToTab(options) {
  const { tabId, includeMicrophone, ask, cancel, onState, onTurn, onWarning, onEnd } = options;
  let listenId = null;
  let finishing = false;
  let ended = false;
  const sender = createAudioSender(
    (pcm) => ask("audio", { listenId, pcm }).promise,
    () => {
      if (!ended) onWarning("Some of the sound didn't reach Yarvis, so part of it was missed.");
    },
  );

  const closeCapture = await openCapture({
    tabId,
    includeMicrophone,
    onSamples: (samples) => {
      if (listenId && !finishing) sender.push(samples);
    },
    onEnded: (message) => {
      onWarning(message);
      finish();
    },
  });

  const end = (message) => {
    if (ended) return;
    ended = true;
    closeCapture();
    onEnd(message);
  };

  const request = ask("listen", {}, (event) => {
    if (event?.type === "listening") listenId = event.id;
    // A turn that was only noise comes back empty.
    if (event?.type === "turn" && event.text) onTurn(event.text);
    else if (event?.type === "warning") onWarning(event.message);
    else if (event?.type === "error") end(event.message);
    if (finishing || ended) return;
    if (event?.type === "speech_start") onState("hearing");
    else if (["listening", "turn", "warning"].includes(event?.type)) onState("listening");
  });
  request.promise.then(
    () => end(null),
    (error) => end(error.message),
  );

  /** Stops capturing, then waits for the last words to come back as text. */
  async function finish() {
    if (finishing || ended) return;
    finishing = true;
    closeCapture();
    if (!listenId) {
      cancel(request.id);
      end(null);
      return;
    }
    onState("finishing");
    try {
      await sender.drain();
      await ask("finish_listening", { listenId }).promise;
    } catch (error) {
      cancel(request.id);
      end(error.message);
    }
  }

  return { finish };
}
