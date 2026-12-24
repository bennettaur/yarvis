import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { useRef } from "react";
import { flushSync } from "react-dom";
import { usePrDetail, usePrFiles } from "../lib/pr/cache";
import type { PrRef } from "../lib/pr/types";
import { usePrViewedFiles } from "../lib/pr/viewed";
import { clearResourceCache } from "../lib/resourceCache";
import { mountForInteraction, typeInto, waitFor } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";
import PrDetailView from "./PrDetailView";
import { FLASH_ATTR } from "./pr/flashFile";
import PrFileDiffs from "./pr/PrFileDiffs";
import { prFileAnchorId } from "./pr/shared";
import { useLivePr } from "./pr/useLivePr";

const ref: PrRef = { provider: "github", owner: "octo", repo: "repo", number: 7 };
const BASE = "/api/github/pr/octo/repo/7";

let head = "aaa";
let author = "octo";
let patch = "@@ -1 +1 @@\n-old\n+first";
let viewed: string[] = [];
let detailFails = false;
let detailReads = 0;
let filesReads = 0;
let viewedWrites: { path: string; viewed: boolean }[] = [];
/** When set, the detail read waits on it. */
let holdDetail: Promise<void> | null = null;

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });

const detail = () => ({
  number: 7,
  title: "Teach the parser",
  body: "",
  state: "open",
  draft: false,
  author,
  baseRef: "main",
  headRef: "topic",
  fromFork: false,
  headSha: head,
  additions: 0,
  deletions: 0,
  mergeable: "MERGEABLE",
  mergeMethods: [],
  autoMergeEnabled: false,
  canEnableAutoMerge: false,
  canDisableAutoMerge: false,
  checks: [],
  reviewThreads: [],
  reviewers: [],
});

stubSidecarApi({
  sidecarFetch: async (path: string, init?: RequestInit) => {
    if (path === `${BASE}/detail`) {
      detailReads++;
      const answer = detail();
      if (holdDetail) await holdDetail;
      return detailFails ? json({ error: "rate limited" }, 502) : json(answer);
    }
    if (path === `${BASE}/files`) {
      filesReads++;
      const files = ["a.ts", "b.ts", "c.ts"].map((filename) => ({
        filename,
        status: "modified",
        additions: 1,
        deletions: 1,
        patch,
      }));
      return json({ headSha: head, files, incomplete: false });
    }
    if (path === `${BASE}/viewed`) {
      if (init?.method !== "POST") return json(viewed);
      viewedWrites.push(JSON.parse(String(init.body)));
      return json({ ok: true });
    }
    if (path.startsWith("/api/pr/stack")) return json({ stack: null });
    if (path.startsWith("/api/pr/insights")) return json({ insights: [] });
    return json([]);
  },
  streamSSE: async function* () {},
});
afterAll(resetSidecarApi);

let mounted: Awaited<ReturnType<typeof mountForInteraction>> | null = null;

beforeEach(() => {
  localStorage.clear();
  clearResourceCache();
  head = "aaa";
  author = "octo";
  patch = "@@ -1 +1 @@\n-old\n+first";
  viewed = [];
  detailFails = false;
  detailReads = 0;
  filesReads = 0;
  viewedWrites = [];
  holdDetail = null;
});
afterEach(() => {
  mounted?.unmount();
  mounted = null;
});

const press = (key: string, target: EventTarget = document.body) => {
  // Runs the effects of what was just rendered, which attach the listeners.
  flushSync(() => {});
  target.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }));
};

describe("PrDetailView keys", () => {
  let backs = 0;

  beforeEach(async () => {
    backs = 0;
    viewed = ["b.ts"];
    mounted = await mountForInteraction(
      <PrDetailView
        pr={{
          ref,
          title: "Teach the parser",
          url: "https://github.com/octo/repo/pull/7",
          author: "octo",
          draft: false,
          state: "open",
          createdAt: "",
          updatedAt: "",
        }}
        onBack={() => {
          backs++;
        }}
        wholePage
        starred={false}
        onToggleStar={async () => {}}
      />,
    );
    await waitFor(() => fileEl("a.ts") !== null, "the diffs");
  });

  const fileEl = (path: string) =>
    document.getElementById(prFileAnchorId(ref, path)) as HTMLDetailsElement | null;
  const landedOn = (path: string) =>
    waitFor(
      () => fileEl(path)?.querySelector("summary")?.hasAttribute(FLASH_ATTR) === true,
      `a jump to ${path}`,
    );

  it("walks the files with J and K", async () => {
    press("j");
    await landedOn("a.ts");
    press("j");
    await landedOn("b.ts");
    expect(fileEl("b.ts")?.open).toBe(true);
    fileEl("a.ts")?.querySelector("summary")?.removeAttribute(FLASH_ATTR);
    press("k");
    await landedOn("a.ts");
  });

  it("skips viewed files with N, and marks the picked one with V", async () => {
    press("j");
    await landedOn("a.ts");
    press("n");
    await landedOn("c.ts");

    press("v");
    await waitFor(() => viewedWrites.length === 1, "the write");
    expect(viewedWrites).toEqual([{ path: "c.ts", viewed: true }]);
    await waitFor(() => fileEl("c.ts")?.open === false, "the diff to fold");
  });

  it("goes back on Esc, but not from under a comment being written", async () => {
    mounted?.host.querySelector<HTMLElement>('button[aria-label^="Comment on this line"]')?.click();
    await waitFor(() => !!mounted?.host.querySelector("textarea"), "the composer");
    const box = mounted?.host.querySelector("textarea");
    if (!box) throw new Error("no composer");
    typeInto(box, "half a thought");
    box.blur();
    press("Escape");
    expect(backs).toBe(0);

    typeInto(box, "");
    press("Escape");
    expect(backs).toBe(1);
  });
});

describe("useLivePr", () => {
  const POLL_MS = 15;

  function Live() {
    const root = useRef<HTMLDivElement>(null);
    const detailRes = usePrDetail(ref);
    const files = usePrFiles(ref);
    const viewedFiles = usePrViewedFiles(ref);
    const error = useLivePr(
      ref,
      root,
      { detail: detailRes, files, reloadViewed: viewedFiles.reload },
      POLL_MS,
    );
    return (
      <div ref={root}>
        <p>by {detailRes.data?.author}</p>
        <p>{error}</p>
        <p>{viewedFiles.viewed.size} viewed</p>
        <PrFileDiffs prRef={ref} viewed={viewedFiles.viewed} onToggleViewed={() => {}} />
      </div>
    );
  }

  const text = () => mounted?.host.textContent ?? "";
  const morePolls = async (n = 3) => {
    const from = detailReads;
    await waitFor(() => detailReads >= from + n, "more polls");
  };

  it("picks up new detail without reloading the diff", async () => {
    mounted = await mountForInteraction(<Live />);
    author = "dana";
    await waitFor(() => text().includes("by dana"), "the new detail");
    expect(filesReads).toBe(1);
  });

  it("reloads the diff and the viewed files once when the head moves", async () => {
    viewed = ["a.ts"];
    mounted = await mountForInteraction(<Live />);
    await waitFor(() => text().includes("1 viewed"), "the viewed files");

    viewed = [];
    patch = "@@ -1 +1 @@\n-old\n+second";
    head = "bbb";
    await waitFor(() => text().includes("second"), "the new diff");
    await waitFor(() => text().includes("0 viewed"), "the viewed files to reload");
    await morePolls();
    expect(filesReads).toBe(2);
  });

  it("keeps what is on screen and says why when a read fails", async () => {
    mounted = await mountForInteraction(<Live />);
    detailFails = true;
    await waitFor(() => text().includes("rate limited"), "the failure");
    expect(text()).toContain("by octo");
    expect(text()).toContain("first");

    detailFails = false;
    await waitFor(() => !text().includes("rate limited"), "the failure to clear");
  });

  const openComposer = async () => {
    mounted?.host.querySelector<HTMLElement>('button[aria-label^="Comment on this line"]')?.click();
    await waitFor(() => !!mounted?.host.querySelector("textarea"), "the composer");
    const box = mounted?.host.querySelector("textarea");
    if (!box) throw new Error("no composer");
    return box;
  };

  it("holds everything while a comment is being written, then catches up", async () => {
    mounted = await mountForInteraction(<Live />);
    const box = await openComposer();
    typeInto(box, "half a thought");
    box.blur();

    patch = "@@ -1 +1 @@\n-old\n+second";
    head = "bbb";
    await new Promise((resolve) => setTimeout(resolve, POLL_MS * 5));
    expect(mounted.host.querySelector("textarea")?.value).toBe("half a thought");
    expect(text()).toContain("first");

    typeInto(box, "");
    await waitFor(() => text().includes("second"), "the new diff");
  });

  it("drops an answer that lands after a comment was started", async () => {
    mounted = await mountForInteraction(<Live />);
    let release = () => {};
    holdDetail = new Promise<void>((resolve) => {
      release = resolve;
    });
    patch = "@@ -5 +5 @@\n-old\n+second";
    head = "bbb";
    await morePolls(1);
    const box = await openComposer();
    typeInto(box, "half a thought");
    release();
    await new Promise((resolve) => setTimeout(resolve, POLL_MS * 5));

    expect(mounted.host.querySelector("textarea")?.value).toBe("half a thought");
    expect(text()).toContain("first");
  });
});
