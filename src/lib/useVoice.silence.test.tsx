import { afterAll, afterEach, expect, it } from "bun:test";
import { createElement } from "react";
import { type FakeMicrophone, installFakeMicrophone } from "../test/fakeMicrophone";
import { mountForInteraction, waitFor } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";
import { type UseVoiceResult, useVoice } from "./useVoice";
import { DEFAULT_VOICE_CONFIG } from "./voiceConfig";

/**
 * Push-to-talk with the hook's real recording and encoding. The other
 * `useVoice` tests replace the encoding step, which is where silence is caught.
 */

let mic: FakeMicrophone | null = null;
let unmount: (() => void) | null = null;

afterEach(() => {
  unmount?.();
  unmount = null;
  mic?.restore();
  mic = null;
});
afterAll(resetSidecarApi);

function Probe({
  onVoice,
  onSend,
}: {
  onVoice: (voice: UseVoiceResult) => void;
  onSend: (text: string) => void;
}) {
  onVoice(
    useVoice({
      send: onSend,
      streaming: "",
      busy: false,
      holdSpoken: false,
      conversation: 0,
      visible: true,
    }),
  );
  return null;
}

it("tells the user a silent recording heard nothing, and doesn't transcribe it", async () => {
  const paths: string[] = [];
  stubSidecarApi({
    sidecarFetch: async (path: string) => {
      paths.push(path);
      return Response.json({ ...DEFAULT_VOICE_CONFIG, sttProvider: "custom:a", sttModel: "stt" });
    },
  });
  mic = installFakeMicrophone({ amplitude: 0 });
  const sent: string[] = [];
  let voice = null as UseVoiceResult | null;
  const mounted = await mountForInteraction(
    createElement(Probe, {
      onVoice: (next) => {
        voice = next;
      },
      onSend: (text) => sent.push(text),
    }),
  );
  unmount = mounted.unmount;
  await waitFor(() => voice?.ready.stt === true, "the config to load");

  voice?.startListening();
  await waitFor(() => voice?.recording === true, "the recording to start");
  voice?.stopListening();
  await waitFor(() => voice?.error?.includes("Didn't hear anything") ?? false, "the message");
  expect(paths.some((p) => p.includes("transcribe"))).toBe(false);
  expect(sent).toEqual([]);

  // Trying again clears the old message.
  voice?.startListening();
  await waitFor(() => voice?.recording === true && voice.error === null, "a clean retry");
});
