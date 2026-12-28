// Captures a tab's sound, and the user's microphone, and streams it to the
// server, which answers with the text of each finished turn.
//
// A meeting's tab plays everyone but the user, so the microphone is mixed in to
// hear both sides. The capture lives in the side panel: closing it stops it.

import { createAudioSender, SPEECH_SAMPLE_RATE } from "./audio.js";
import { createCaptureStats, explainNoText, loudness } from "./capture-report.js";
import { openMicrophone } from "./microphones.js";

const LEVEL_INTERVAL_MS = 100;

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

/** Logged to the panel's console, to tell a source that sends nothing from one that isn't heard. */
function describeTrack(stream) {
  const track = stream.getAudioTracks()[0];
  const { label, muted, enabled, readyState } = track;
  // Not all the settings: they hold Chrome's device ids, and this log gets shared.
  const { sampleRate, channelCount, echoCancellation, noiseSuppression, autoGainControl } =
    track.getSettings();
  return {
    label,
    muted,
    enabled,
    readyState,
    sampleRate,
    channelCount,
    echoCancellation,
    noiseSuppression,
    autoGainControl,
  };
}

/** Returns a function that gives the source's current loudness, 0..1. */
function createLoudnessReader(source) {
  const analyser = new AnalyserNode(source.context, { fftSize: 2048 });
  source.connect(analyser);
  const samples = new Float32Array(analyser.fftSize);
  return () => {
    analyser.getFloatTimeDomainData(samples);
    return loudness(samples);
  };
}

/**
 * Opens the sources and calls `onSamples` with 16 kHz mono samples of them mixed,
 * and `onLevels` with how loud each one is, the microphone's null when it is left out.
 */
async function openCapture(options) {
  const { tabId, includeMicrophone, microphoneId, onSamples, onLevels, onEnded } = options;
  const streams = [];
  const contexts = [];
  let levelTimer = null;
  const close = () => {
    clearInterval(levelTimer);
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
      microphone = await openMicrophone(microphoneId);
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
    const listenTo = (stream) => {
      const source = speech.createMediaStreamSource(stream);
      source.connect(capture);
      return createLoudnessReader(source);
    };
    const readTab = listenTo(tab);
    const readMicrophone = microphone && listenTo(microphone);
    levelTimer = setInterval(
      () => onLevels({ tab: readTab(), microphone: readMicrophone?.() ?? null }),
      LEVEL_INTERVAL_MS,
    );
    console.info("[listen] capturing", {
      tab: describeTrack(tab),
      microphone: microphone && describeTrack(microphone),
      contexts: contexts.map((context) => `${context.state} at ${context.sampleRate} Hz`),
    });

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
  const microphoneLabel = microphone && (microphone.getAudioTracks()[0].label || "unnamed");
  return { close, microphoneLabel };
}

/**
 * Starts listening. Rejects when the sound can't be captured; after that,
 * `onEnd` is called once, with a message when it failed or no text came
 * of it, and null otherwise or when it was stopped before listening began.
 *
 * `ask(op, fields, onEvent)` and `cancel(id)` are the panel's requests to the
 * server. `onState` gets "listening", "hearing" or "finishing", and `onTurn`
 * the text of each turn. `onLevels` gets `{ tab, microphone }` loudness, 0..1,
 * about ten times a second. `onWarning` says that something was missed; the
 * capture goes on unless its tab or microphone is what stopped.
 */
export async function listenToTab(options) {
  const { tabId, includeMicrophone, microphoneId, ask, cancel } = options;
  const { onState, onTurn, onLevels, onEnd } = options;
  const stats = createCaptureStats();
  let warning = null;
  const onWarning = (message) => {
    warning = message;
    options.onWarning(message);
  };
  let listenId = null;
  let finishing = false;
  let ended = false;
  const sender = createAudioSender(
    (pcm) => ask("audio", { listenId, pcm }).promise,
    () => {
      if (!ended) onWarning("Some of the sound didn't reach Yarvis, so part of it was missed.");
    },
  );

  const capture = await openCapture({
    tabId,
    includeMicrophone,
    microphoneId,
    onSamples: (samples) => {
      if (!listenId || finishing) return;
      stats.samples += samples.length;
      sender.push(samples);
    },
    onLevels: (levels) => {
      if (!listenId || finishing) return;
      stats.tabPeak = Math.max(stats.tabPeak, levels.tab);
      stats.microphonePeak = Math.max(stats.microphonePeak, levels.microphone ?? 0);
      onLevels(levels);
    },
    onEnded: (message) => {
      onWarning(message);
      finish();
    },
  });

  stats.microphoneLabel = capture.microphoneLabel;

  const end = (message) => {
    if (ended) return;
    ended = true;
    capture.close();
    console.info("[listen] ended", { ...stats, error: message });
    const reason = message ?? (listenId ? explainNoText(stats) : null);
    // The panel shows one note, so the warning on screen goes in front of the reason.
    onEnd(reason && warning ? `${warning} ${reason}` : reason);
  };

  const request = ask("listen", {}, (event) => {
    if (event?.type === "listening") listenId = event.id;
    if (event?.type === "speech_start") stats.speechStarts += 1;
    // A turn that was only noise comes back empty.
    if (event?.type === "turn" && event.text) {
      stats.textTurns += 1;
      onTurn(event.text);
    } else if (event?.type === "warning") onWarning(event.message);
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
    capture.close();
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
