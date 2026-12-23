import { afterAll, afterEach, expect, it } from "bun:test";
import { mountForInteraction, waitFor } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";

let requests = 0;
let failing = false;
stubSidecarApi({
  sidecarFetch: async () => {
    requests++;
    if (failing) throw new Error("offline");
    return new Response(
      JSON.stringify([
        { id: "a", source: "pr", title: "Retries", subtitle: null, navTarget: null },
      ]),
    );
  },
});
const { useWip } = await import("./useWip");

function Probe({ active }: { active: boolean }) {
  const { wip } = useWip(active, 20, 5);
  return <p>{wip.map((item) => item.title).join()}</p>;
}

let mounted: Awaited<ReturnType<typeof mountForInteraction>> | undefined;
afterEach(() => {
  mounted?.unmount();
  requests = 0;
  failing = false;
});
afterAll(() => resetSidecarApi());

it("loads only while active, and keeps reloading", async () => {
  mounted = await mountForInteraction(<Probe active={false} />, 40);
  expect(requests).toBe(0);
  mounted.rerender(<Probe active />);
  await waitFor(() => requests >= 3, "the reloads");
  expect(mounted.host.textContent).toBe("Retries");
});

it("keeps the list when a reload fails", async () => {
  const quiet = console.error;
  console.error = () => {};
  try {
    mounted = await mountForInteraction(<Probe active />, 0);
    await waitFor(() => mounted?.host.textContent === "Retries", "the list");
    failing = true;
    const before = requests;
    await waitFor(() => requests > before + 1, "a failed reload");
    expect(mounted.host.textContent).toBe("Retries");
    mounted.unmount();
  } finally {
    console.error = quiet;
  }
});
