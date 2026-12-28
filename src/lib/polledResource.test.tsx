import { afterEach, expect, it } from "bun:test";
import { createElement } from "react";
import { mountForInteraction, waitFor } from "../test/render";
import { usePolledResource } from "./polledResource";
import { clearResourceCache } from "./resourceCache";

let unmount = () => {};
afterEach(() => {
  unmount();
  clearResourceCache();
});

it("shows each new answer, and keeps the last one when a poll fails", async () => {
  let answer: string | null = "first";
  let failed = 0;
  const load = async () => {
    if (answer !== null) return answer;
    failed++;
    throw new Error("the server is restarting");
  };
  const Probe = () => usePolledResource("test:polled", load, 10).data;
  const mounted = await mountForInteraction(createElement(Probe), 0);
  unmount = mounted.unmount;
  await waitFor(() => mounted.host.textContent === "first", "the first answer");
  answer = null;
  await waitFor(() => failed > 1, "polls that fail");
  expect(mounted.host.textContent).toBe("first");
  answer = "second";
  await waitFor(() => mounted.host.textContent === "second", "the new answer");
});
