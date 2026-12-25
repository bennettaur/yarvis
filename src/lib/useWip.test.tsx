import { afterAll, afterEach, expect, it } from "bun:test";
import { mountForInteraction, waitFor } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";

let requests = 0;
let refreshes = 0;
let failing = false;
stubSidecarApi({
  sidecarFetch: async (path: string) => {
    requests++;
    if (path.endsWith("?refresh=true")) refreshes++;
    if (failing) throw new Error("offline");
    return new Response(
      JSON.stringify({
        items: [{ id: "a", source: "pr", title: "Retries", subtitle: null, navTarget: null }],
        unavailable: [],
      }),
    );
  },
});
const { useWip } = await import("./useWip");

function Probe({ active }: { active: boolean }) {
  const { wip, error, refresh } = useWip(active, 20, 5);
  return (
    <>
      <p>{wip.map((item) => item.title).join()}</p>
      <i>{error}</i>
      <button type="button" onClick={refresh} />
    </>
  );
}

let mounted: Awaited<ReturnType<typeof mountForInteraction>> | undefined;
afterEach(() => {
  mounted?.unmount();
  requests = 0;
  refreshes = 0;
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

it("asks for fresh answers only when the user refreshes", async () => {
  mounted = await mountForInteraction(<Probe active />, 0);
  await waitFor(() => requests >= 3, "the reloads");
  expect(refreshes).toBe(0);
  mounted.host.querySelector("button")?.click();
  await waitFor(() => refreshes === 1, "the refresh");
});

it("keeps the list when a reload fails, and says so", async () => {
  const quiet = console.error;
  console.error = () => {};
  try {
    mounted = await mountForInteraction(<Probe active />, 0);
    await waitFor(() => mounted?.host.textContent === "Retries", "the list");
    failing = true;
    const before = requests;
    await waitFor(() => requests > before + 1, "a failed reload");
    await waitFor(() => mounted?.host.textContent === "Retriesoffline", "the error");
    mounted.unmount();
  } finally {
    console.error = quiet;
  }
});
