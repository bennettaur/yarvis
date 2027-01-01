import { afterAll, afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { useRef } from "react";
import { flushSync } from "react-dom";
import { usePrDetail, usePrFiles } from "../lib/pr/cache";
import type { PrRef, ReviewThread } from "../lib/pr/types";
import { usePrViewedFiles } from "../lib/pr/viewed";
import { clearResourceCache } from "../lib/resourceCache";
import { mountForInteraction, typeInto, waitFor } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";
import PrDetailView from "./PrDetailView";
import { FLASH_ATTR } from "./pr/flashFile";
import PrFileDiffs from "./pr/PrFileDiffs";
import PrNewCommits from "./pr/PrNewCommits";
import { prFileAnchorId } from "./pr/shared";
import { useLivePr } from "./pr/useLivePr";
import { clearReplyDrafts } from "./pr/useThreadActions";

const ref: PrRef = { provider: "github", owner: "octo", repo: "repo", number: 7 };
const BASE = "/api/github/pr/octo/repo/7";
const azureRef: PrRef = { provider: "azure", org: "o", project: "p", repo: "r", prId: 7 };
const AZURE_BASE = "/api/azure/pr/p/r/7";
const OLD = "a".repeat(40);
const NEW = "b".repeat(40);

let head = OLD;
let author = "octo";
let patch = "@@ -1 +1 @@\n-old\n+first";
let viewed: string[] = [];
let detailFails = false;
let filesFail = false;
/** Whether the file list leaves its commit out, as when a push lands mid-read. */
let filesUnpinned = false;
let threads: ReviewThread[] = [];
let detailReads = 0;
let filesReads = 0;
/** The commit each Azure patch was asked for at. */
let patchRefs: (string | null)[] = [];
let comments = 0;
/** The commit each comment and question was sent with. */
let commentHeads: (string | undefined)[] = [];
let askHeads: (string | undefined)[] = [];
const MOVED = "New commits were pushed since these lines were loaded.";
/** Whether Azure's patches can't be read. */
let patchFails = false;
/** When set, the viewed list's read waits on it. */
let holdViewed: Promise<void> | null = null;
let viewedWrites: { path: string; viewed: boolean }[] = [];
/** The commit each merge and review was sent with. */
let sent: { action: string; headSha?: string }[] = [];
/** When set, the detail read waits on it. */
let holdDetail: Promise<void> | null = null;
/** When set, the files read waits on it. */
let holdFiles: Promise<void> | null = null;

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
  mergeMethods: ["SQUASH"],
  autoMergeEnabled: false,
  canEnableAutoMerge: false,
  canDisableAutoMerge: false,
  checks: [],
  reviewThreads: threads,
  reviewers: [],
});

/** Answers Azure's file list as a server without `withHead` does. */
let oldServer = false;
let filesCutShort = false;

stubSidecarApi({
  sidecarFetch: async (path: string, init?: RequestInit) => {
    const action = path.match(/\/(merge|reviews|vote)$/)?.[1];
    if (action) {
      sent.push({ action, headSha: JSON.parse(String(init?.body)).headSha });
      return json({ ok: true });
    }
    if (path === `${BASE}/detail` || path === `${AZURE_BASE}/detail`) {
      detailReads++;
      const answer = detail();
      if (holdDetail) await holdDetail;
      return detailFails ? json({ error: "rate limited" }, 502) : json(answer);
    }
    if (path.endsWith("/comments") && init?.method === "POST") {
      comments++;
      commentHeads.push(JSON.parse(String(init.body)).headSha);
      return json({ ok: true, placement: "line" });
    }
    if (path.startsWith(`${AZURE_BASE}/file?`)) {
      const query = new URLSearchParams(path.split("?")[1]);
      patchRefs.push(query.get("ref"));
      if (patchFails) return json({ error: "no push at that commit" }, 502);
      return json({
        filename: query.get("path"),
        status: "modified",
        additions: 1,
        deletions: 1,
        patch,
      });
    }
    if (path === `${BASE}/files` || path === `${AZURE_BASE}/files?withHead=true`) {
      filesReads++;
      const headSha = filesUnpinned ? null : head;
      if (holdFiles) await holdFiles;
      if (filesFail) return json({ error: "files refused" }, 502);
      const files = ["a.ts", "b.ts", "c.ts"].map((filename) => ({
        filename,
        status: "modified",
        additions: 1,
        deletions: 1,
        patch: patchFails ? null : patch,
      }));
      if (oldServer) return json(files);
      return json({ headSha, files, incomplete: filesCutShort });
    }
    if (path === `${BASE}/viewed`) {
      if (init?.method !== "POST") {
        if (holdViewed) await holdViewed;
        return json(viewed);
      }
      viewedWrites.push(JSON.parse(String(init.body)));
      return json({ ok: true });
    }
    if (path.startsWith("/api/pr/stack")) return json({ stack: null });
    if (path.startsWith("/api/pr/insights")) return json({ insights: [] });
    if (path === "/api/pr/insight") {
      askHeads.push(JSON.parse(String(init?.body)).headSha);
      return json({ error: MOVED }, 409);
    }
    return json([]);
  },
  streamSSE: async function* () {},
});
afterAll(resetSidecarApi);

let mounted: Awaited<ReturnType<typeof mountForInteraction>> | null = null;

beforeEach(() => {
  oldServer = false;
  filesCutShort = false;
  localStorage.clear();
  clearResourceCache();
  head = OLD;
  author = "octo";
  patch = "@@ -1 +1 @@\n-old\n+first";
  viewed = [];
  detailFails = false;
  filesFail = false;
  filesUnpinned = false;
  threads = [];
  patchRefs = [];
  comments = 0;
  commentHeads = [];
  askHeads = [];
  patchFails = false;
  clearReplyDrafts();
  sent = [];
  detailReads = 0;
  filesReads = 0;
  viewedWrites = [];
  holdDetail = null;
  holdFiles = null;
  holdViewed = null;
});
afterEach(() => {
  mounted?.unmount();
  mounted = null;
});

const press = (key: string, target: EventTarget = document.body, repeat = false) => {
  // Runs the effects of what was just rendered, which attach the listeners.
  flushSync(() => {});
  target.dispatchEvent(
    new KeyboardEvent("keydown", { key, repeat, bubbles: true, cancelable: true }),
  );
};

const mountView = (prRef: PrRef, onBack = () => {}) =>
  mountForInteraction(
    <PrDetailView
      pr={{
        ref: prRef,
        title: "Teach the parser",
        url: "https://github.com/octo/repo/pull/7",
        author: "octo",
        draft: false,
        state: "open",
        createdAt: "",
        updatedAt: "",
      }}
      onBack={onBack}
      wholePage
      starred={false}
      onToggleStar={async () => {}}
    />,
  );

const text = () => mounted?.host.textContent ?? "";
const clickButton = async (label: string) => {
  // The last match, since a prompt's own button comes after the one that opened it.
  const find = () =>
    [...(mounted?.host.querySelectorAll("button") ?? [])]
      .filter((b) => b.textContent === label && !b.disabled)
      .pop();
  await waitFor(() => find() !== undefined, `the ${label} button`);
  find()?.click();
};
const openComposer = async () => {
  mounted?.host.querySelector<HTMLElement>('button[aria-label^="Comment on this line"]')?.click();
  await waitFor(() => !!mounted?.host.querySelector("textarea"), "the composer");
  const box = mounted?.host.querySelector("textarea");
  if (!box) throw new Error("no composer");
  return box;
};
const openAsk = async () => {
  mounted?.host.querySelector<HTMLElement>('button[aria-label^="Ask about this line"]')?.click();
  await waitFor(() => !!mounted?.host.querySelector("textarea"), "the question box");
  const box = mounted?.host.querySelector("textarea");
  if (!box) throw new Error("no question box");
  return box;
};

describe("PrDetailView keys", () => {
  let backs = 0;

  beforeEach(async () => {
    backs = 0;
    viewed = ["b.ts"];
    mounted = await mountView(ref, () => {
      backs++;
    });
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

  it("marks a file once while V is held down", async () => {
    press("j");
    await landedOn("a.ts");
    press("v");
    press("v", document.body, true);
    press("v", document.body, true);
    await waitFor(() => viewedWrites.length > 0, "the write");
    press("n");
    await landedOn("c.ts");
    press("v");
    // Writes go out in order, so any from the held key would come before this one.
    await waitFor(() => viewedWrites.some((w) => w.path === "c.ts"), "the next file's write");
    expect(viewedWrites).toEqual([
      { path: "a.ts", viewed: true },
      { path: "c.ts", viewed: true },
    ]);
  });

  it("ignores V until it knows which files are viewed", async () => {
    mounted?.unmount();
    clearResourceCache();
    let release = () => {};
    holdViewed = new Promise((done) => {
      release = done;
    });
    mounted = await mountView(ref);
    await waitFor(() => fileEl("b.ts") !== null, "the diffs");
    press("j");
    await landedOn("a.ts");
    press("j");
    await landedOn("b.ts");
    press("v");
    release();
    await waitFor(() => text().includes("1/3"), "the viewed files");
    expect(viewedWrites).toEqual([]);

    press("v");
    await waitFor(() => viewedWrites.length === 1, "the write");
    expect(viewedWrites).toEqual([{ path: "b.ts", viewed: false }]);
  });

  it("goes back on Esc, but not from under a comment being written", async () => {
    const box = await openComposer();
    typeInto(box, "half a thought");
    box.blur();
    press("Escape");
    expect(backs).toBe(0);

    typeInto(box, "");
    press("Escape");
    expect(backs).toBe(1);
  });

  it("leaves a file open on V while a comment is being written in it", async () => {
    press("j");
    await landedOn("a.ts");
    const box = await openComposer();
    typeInto(box, "half a thought");
    box.blur();
    press("v");
    expect(fileEl("a.ts")?.open).toBe(true);
    expect(mounted?.host.querySelector("textarea")?.value).toBe("half a thought");

    typeInto(box, "");
    press("v");
    await waitFor(() => viewedWrites.length === 1, "the write");
    expect(viewedWrites).toEqual([{ path: "a.ts", viewed: true }]);
  });

  it("closes the merge menu on Esc before it goes back", async () => {
    const menuOpen = () => text().includes("Squash and merge");
    await clickButton("Merge");
    await waitFor(menuOpen, "the menu");
    press("j");
    press("Escape");
    await waitFor(() => !menuOpen(), "the menu to close");
    expect(backs).toBe(0);
    expect(fileEl("a.ts")?.querySelector("summary")?.hasAttribute(FLASH_ATTR)).toBe(false);

    press("Escape");
    expect(backs).toBe(1);
  });
});

const prompt = () => mounted?.host.querySelector('[role="dialog"]');
const openApprove = async () => {
  await clickButton("Approve");
  await waitFor(() => !!prompt(), "the prompt");
  await clickButton("Approve");
};
const approve = async () => {
  await openApprove();
  await waitFor(() => !prompt(), "the prompt to close");
};

describe("PrDetailView after a push", () => {
  it("merges and approves the commit on screen until the new ones are loaded", async () => {
    mounted = await mountView(ref);
    await waitFor(() => text().includes("first"), "the diff");
    head = NEW;
    patch = "@@ -1 +1 @@\n-old\n+second";

    await approve();
    // Approving reads the detail again, which brings the new commit's checks.
    await waitFor(() => text().includes("New commits were pushed"), "the notice");
    expect(text()).toContain("first");
    await waitFor(() => text().includes("for the new commits, not this diff"), "the label");
    await clickButton("Merge");
    await clickButton("Squash and merge");
    await waitFor(() => sent.length === 2, "the merge");
    expect(sent).toEqual([
      { action: "reviews", headSha: OLD },
      { action: "merge", headSha: OLD },
    ]);

    await clickButton("Load new commits");
    await waitFor(() => text().includes("second"), "the new diff");
    await waitFor(() => !text().includes("New commits were pushed"), "the notice to go");
    await clickButton("Merge");
    await clickButton("Squash and merge");
    await waitFor(() => sent.length === 3, "the second merge");
    expect(sent[2]).toEqual({ action: "merge", headSha: NEW });
  });

  it("keeps an Azure review on the diff's commit when a newer detail lands", async () => {
    mounted = await mountView(azureRef);
    await waitFor(() => text().includes("first"), "the diff");
    await clickButton("Approve");
    await waitFor(() => !!prompt(), "the prompt");
    expect(text()).not.toContain("moved on from");
    await clickButton("Cancel");
    head = NEW;
    await approve();
    await waitFor(() => text().includes("New commits were pushed"), "the notice");
    await approve();
    await waitFor(() => sent.length === 2, "both votes");
    expect(sent.map((s) => s.headSha)).toEqual([OLD, OLD]);
    expect(text()).toContain("vote covers the whole PR, so load them");
    await clickButton("Approve");
    await waitFor(() => text().includes("Yarvis refuses this one"), "the form's notice");
    await clickButton("Cancel");
    expect(new Set(patchRefs)).toEqual(new Set([OLD]));

    patch = "@@ -1 +1 @@\n-old\n+second";
    patchRefs = [];
    await clickButton("Load new commits");
    await waitFor(() => text().includes("second"), "the new patch");
    expect(new Set(patchRefs)).toEqual(new Set([NEW]));
    await waitFor(() => !text().includes("New commits were pushed"), "the notice to go");
    await approve();
    await waitFor(() => sent.length === 3, "the third vote");
    expect(sent[2]?.headSha).toBe(NEW);
  });

  for (const prRef of [ref, azureRef]) {
    it(`sends ${prRef.provider} comments and questions with the diff's commit`, async () => {
      mounted = await mountView(prRef);
      await waitFor(() => text().includes("first"), "the diff");
      head = NEW;
      await approve();
      await waitFor(() => text().includes("New commits were pushed"), "the notice");

      typeInto(await openComposer(), "why?");
      await clickButton("Comment");
      await waitFor(() => commentHeads.length === 1, "the comment");
      expect(commentHeads).toEqual([OLD]);
      await waitFor(() => !mounted?.host.querySelector("textarea"), "the composer to close");

      const box = await openAsk();
      typeInto(box, "what calls this?");
      await clickButton("Ask");
      await waitFor(() => text().includes(MOVED), "the refusal");
      expect(askHeads).toEqual([OLD]);
      expect(box.value).toBe("what calls this?");
    });
  }

  it("keeps the diff on its commit when the file list is hidden and shown", async () => {
    mounted = await mountView(ref);
    await waitFor(() => text().includes("first"), "the diff");
    head = NEW;
    patch = "@@ -1 +1 @@\n-old\n+second";
    // Old enough for the cache to read the files again for whatever mounts.
    const realNow = Date.now;
    const now = spyOn(Date, "now").mockImplementation(() => realNow() + 5 * 60_000);
    try {
      const toggle = (label: string) =>
        mounted?.host.querySelector<HTMLElement>(`button[aria-label="${label}"]`);
      toggle("Collapse file list")?.click();
      await waitFor(() => !!toggle("Show file list"), "the list to hide");
      await approve();
      toggle("Show file list")?.click();
      await waitFor(() => !!toggle("Collapse file list"), "the list to show");
      await approve();
    } finally {
      now.mockRestore();
    }
    expect(filesReads).toBe(1);
    expect(text()).toContain("first");
    expect(sent.map((s) => s.headSha)).toEqual([OLD, OLD]);
  });

  it("says why an Azure file's diff couldn't be read", async () => {
    patchFails = true;
    mounted = await mountView(azureRef);
    await waitFor(() => text().includes("no push at that commit"), "the reason");
    expect(text()).not.toContain("No textual diff");

    patchFails = false;
    mounted.host
      .querySelector<HTMLElement>('button[aria-label="Refresh this pull request"]')
      ?.click();
    await waitFor(() => text().includes("first"), "the diff after a refresh");
  });

  it("asks at the commit the lines were picked on, not one loaded since", async () => {
    mounted = await mountView(ref);
    await waitFor(() => text().includes("first"), "the diff");
    (await openAsk()).blur();
    head = NEW;
    await approve();
    await clickButton("Load new commits");
    await waitFor(() => !text().includes("New commits were pushed"), "the new commits");
    const box = mounted.host.querySelector("textarea");
    if (!box) throw new Error("the question box closed");
    typeInto(box, "what calls this?");
    await clickButton("Ask");
    await waitFor(() => askHeads.length === 1, "the question");
    expect(askHeads).toEqual([OLD]);
  });
});

describe("PrDetailView with a diff whose commit isn't known", () => {
  for (const prRef of [ref, azureRef]) {
    it(`refuses reviews and comments on ${prRef.provider} until it is reloaded`, async () => {
      filesUnpinned = true;
      mounted = await mountView(prRef);
      await waitFor(() => text().includes("first"), "the diff");

      await openApprove();
      await waitFor(() => text().includes("nothing to review yet"), "the refusal");
      await clickButton("Cancel");

      const box = await openComposer();
      typeInto(box, "half a thought");
      await clickButton("Comment");
      await waitFor(() => text().includes("could land on the wrong line"), "the refusal");
      expect(box.value).toBe("half a thought");
      expect(sent).toEqual([]);
      expect(comments).toBe(0);
      await clickButton("Cancel");

      typeInto(await openAsk(), "what calls this?");
      await clickButton("Ask");
      await waitFor(() => text().includes("answer could land on the wrong line"), "the refusal");
      expect(askHeads).toEqual([]);
      await clickButton("Cancel");

      filesUnpinned = false;
      await clickButton("Reload the diff");
      await waitFor(() => !text().includes("commit isn't known, most"), "the notice to go");
      await approve();
      expect(sent.map((s) => s.headSha)).toEqual([OLD]);
    });
  }

  it("says to update a server that can't name the commit, and offers no reload", async () => {
    oldServer = true;
    mounted = await mountView(azureRef);
    await waitFor(() => text().includes("first"), "the diff");
    const times = () => text().split("Update the server").length - 1;
    expect(times()).toBe(1);
    expect(text()).not.toContain("Reload");

    await openApprove();
    await waitFor(() => times() === 2, "the refused approval");
    await clickButton("Cancel");
    typeInto(await openComposer(), "half a thought");
    await clickButton("Comment");
    await waitFor(() => times() === 3, "the refused comment");
    await clickButton("Cancel");
    await waitFor(() => !mounted?.host.querySelector("textarea"), "the composer to close");
    typeInto(await openAsk(), "what calls this?");
    await clickButton("Ask");
    // The refused approval's reason is still up in the header.
    await waitFor(() => times() === 3, "the refused question");
    expect(askHeads).toEqual([]);
    expect(text()).not.toContain("eload");
    expect(sent).toEqual([]);
    expect(comments).toBe(0);
  });

  for (const [prRef, limit] of [
    [ref, "GitHub lists at most 3,000 files"],
    [azureRef, "the list from Azure DevOps was too long"],
  ] as const) {
    it(`says why a ${prRef.provider} file list is cut short`, async () => {
      filesCutShort = true;
      mounted = await mountView(prRef);
      await waitFor(() => text().includes("the rest aren't shown"), "the note");
      expect(text()).toContain(limit);
    });
  }

  it("still has no commit to merge on Azure", async () => {
    mounted = await mountView(azureRef);
    await waitFor(() => text().includes("first"), "the diff");
    await clickButton("Merge");
    await clickButton("Squash and merge");
    await waitFor(() => text().includes("no reviewed commit to merge"), "the refusal");
    expect(sent).toEqual([]);
  });
});

describe("PrDetailView reply drafts", () => {
  it("keeps a half-written reply when its thread turns outdated", async () => {
    const thread: ReviewThread = {
      id: "T1",
      path: "a.ts",
      line: 1,
      side: "RIGHT",
      isResolved: false,
      isOutdated: false,
      canReply: true,
      canResolve: false,
      canUnresolve: false,
      comments: [{ id: "1", author: "dana", body: "why?", createdAt: "", url: "" }],
    };
    threads = [thread];
    mounted = await mountView(ref);
    await clickButton("Reply");
    const boxes = () => [...(mounted?.host.querySelectorAll("textarea") ?? [])];
    await waitFor(() => boxes().length === 1, "the reply box");
    typeInto(boxes()[0] as HTMLTextAreaElement, "because");

    threads = [{ ...thread, line: null, isOutdated: true }];
    await approve();
    await waitFor(() => text().includes("outdated"), "the outdated thread");
    expect(boxes().map((box) => box.value)).toEqual(["because"]);

    await clickButton("Cancel");
    await clickButton("Reply");
    await waitFor(() => boxes().length === 1, "a new reply box");
    expect(boxes()[0]?.value).toBe("");
  });
});

describe("PrDetailView refresh button", () => {
  const refresh = () =>
    mounted?.host
      .querySelector<HTMLElement>('button[aria-label="Refresh this pull request"]')
      ?.click();

  it("keeps the diff under a comment being written, and still reads the rest", async () => {
    mounted = await mountView(ref);
    await waitFor(() => text().includes("first"), "the diff");
    const box = await openComposer();
    typeInto(box, "half a thought");
    box.blur();

    author = "dana";
    patch = "@@ -5 +5 @@\n-old\n+second";
    refresh();
    await waitFor(() => text().includes("dana"), "the new detail");
    expect(filesReads).toBe(1);

    head = NEW;
    refresh();
    await waitFor(() => text().includes("New commits were pushed"), "the notice");
    expect(filesReads).toBe(1);
    expect(mounted.host.querySelector("textarea")?.value).toBe("half a thought");
    expect(text()).toContain("first");

    typeInto(box, "");
    refresh();
    await waitFor(() => text().includes("second"), "the new diff");
  });

  it("drops a new diff that lands after a comment was started", async () => {
    mounted = await mountView(ref);
    await waitFor(() => text().includes("first"), "the diff");
    patch = "@@ -5 +5 @@\n-old\n+second";
    let release = () => {};
    holdFiles = new Promise<void>((resolve) => {
      release = resolve;
    });
    refresh();
    await waitFor(() => filesReads === 2, "the files read");
    typeInto(await openComposer(), "half a thought");
    release();
    await waitFor(() => text().includes("Post or clear the comment"), "the reason");
    expect(mounted.host.querySelector("textarea")?.value).toBe("half a thought");
    expect(text()).toContain("first");
  });

  it("keeps what an approval read back over a slower refresh", async () => {
    mounted = await mountView(ref);
    await waitFor(() => text().includes("first"), "the diff");
    let release = () => {};
    holdFiles = new Promise<void>((resolve) => {
      release = resolve;
    });
    const before = detailReads;
    refresh();
    await waitFor(() => detailReads > before, "the refresh's read");
    author = "dana";
    await approve();
    await waitFor(() => text().includes("dana"), "the detail read after the approval");
    patch = "@@ -1 +1 @@\n-old\n+second";
    release();
    await waitFor(() => text().includes("second"), "the refreshed diff");
    expect(text()).toContain("dana");
  });

  it("keeps the diff beside the reason when the files can't be read", async () => {
    mounted = await mountView(ref);
    await waitFor(() => text().includes("first"), "the diff");
    filesFail = true;
    refresh();
    await waitFor(() => text().includes("files refused"), "the failure");
    expect(text()).toContain("first");
  });

  it("tries again when the first read of the detail failed", async () => {
    detailFails = true;
    mounted = await mountView(ref);
    await waitFor(() => text().includes("rate limited"), "the failure");
    await waitFor(() => text().includes("first"), "the diff");
    typeInto(await openComposer(), "half a thought");
    detailFails = false;
    head = NEW;
    refresh();
    await waitFor(() => !text().includes("rate limited"), "the failure to clear");
    await waitFor(() => text().includes("shown are for the new commits"), "the newer detail");
    expect(mounted.host.querySelector("textarea")?.value).toBe("half a thought");
  });
});

const POLL_MS = 15;

function Live() {
  const root = useRef<HTMLDivElement>(null);
  const detailRes = usePrDetail(ref);
  const files = usePrFiles(ref);
  const viewedFiles = usePrViewedFiles(ref);
  const { error, newCommits, refresh } = useLivePr(
    ref,
    root,
    { detail: detailRes, files, reloadViewed: viewedFiles.reload },
    POLL_MS,
  );
  return (
    <div ref={root}>
      <p>by {detailRes.data?.author}</p>
      <p>{error}</p>
      <button type="button" onClick={refresh}>
        Refresh
      </button>
      {newCommits && (
        <PrNewCommits
          newCommits={newCommits}
          diffHead={files.data?.headSha ?? null}
          provider="github"
        />
      )}
      <p>{viewedFiles.viewed.size} viewed</p>
      <PrFileDiffs prRef={ref} viewed={viewedFiles.viewed} onToggleViewed={() => {}} />
    </div>
  );
}

describe("useLivePr", () => {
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

  it("reloads the diff and the viewed files when the new commits are asked for", async () => {
    viewed = ["a.ts"];
    mounted = await mountForInteraction(<Live />);
    await waitFor(() => text().includes("1 viewed"), "the viewed files");

    viewed = [];
    patch = "@@ -1 +1 @@\n-old\n+second";
    head = NEW;
    await waitFor(() => text().includes("New commits were pushed"), "the notice");
    await morePolls();
    expect(filesReads).toBe(1);
    expect(text()).toContain(`stays at ${OLD.slice(0, 7)}`);
    expect(text()).toContain("first");

    await clickButton("Load new commits");
    await waitFor(() => text().includes("second"), "the new diff");
    await waitFor(() => text().includes("0 viewed"), "the viewed files to reload");
    expect(filesReads).toBe(2);
  });

  it("doesn't call the old commit new when a slow poll answers after a refresh", async () => {
    mounted = await mountForInteraction(<Live />);
    const hold = () => {
      let release = () => {};
      holdDetail = new Promise<void>((resolve) => {
        release = resolve;
      });
      return release;
    };
    const releaseSlowPoll = hold();
    await morePolls(1);
    holdDetail = null;
    head = NEW;
    patch = "@@ -1 +1 @@\n-old\n+second";
    await clickButton("Refresh");
    await waitFor(() => text().includes("second"), "the new diff");

    // The next poll starts once the slow one's answer has been dealt with, and
    // is held so it can't put things right.
    const releaseNextPoll = hold();
    const reads = detailReads;
    releaseSlowPoll();
    await waitFor(() => detailReads > reads, "the next poll");
    expect(text()).not.toContain("New commits were pushed");
    // Answered before the test ends, so it can't land in the next one's cache.
    holdDetail = null;
    releaseNextPoll();
    await morePolls(1);
  });

  it("keeps a failed load's reason on screen while later polls succeed", async () => {
    mounted = await mountForInteraction(<Live />);
    head = NEW;
    filesFail = true;
    await clickButton("Load new commits");
    await waitFor(() => text().includes("files refused"), "the failure");
    await morePolls();
    expect(text()).toContain("files refused");
    expect(text()).toContain("first");

    filesFail = false;
    await clickButton("Load new commits");
    await waitFor(() => !text().includes("New commits were pushed"), "the notice to go");
    expect(text()).not.toContain("files refused");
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

  it("holds everything while a comment is being written, then catches up", async () => {
    mounted = await mountForInteraction(<Live />);
    const box = await openComposer();
    typeInto(box, "half a thought");
    box.blur();

    author = "dana";
    await new Promise((resolve) => setTimeout(resolve, POLL_MS * 5));
    expect(mounted.host.querySelector("textarea")?.value).toBe("half a thought");
    expect(text()).toContain("by octo");

    typeInto(box, "");
    await waitFor(() => text().includes("by dana"), "the new detail");
  });

  it("won't load new commits over a comment being written", async () => {
    mounted = await mountForInteraction(<Live />);
    head = NEW;
    await waitFor(() => text().includes("New commits were pushed"), "the notice");
    const box = await openComposer();
    typeInto(box, "half a thought");
    box.blur();
    await clickButton("Load new commits");
    await waitFor(() => text().includes("Post or clear the comment"), "the reason");
    expect(filesReads).toBe(1);
    expect(mounted.host.querySelector("textarea")?.value).toBe("half a thought");
  });

  it("drops an answer that lands after a comment was started", async () => {
    mounted = await mountForInteraction(<Live />);
    let release = () => {};
    holdDetail = new Promise<void>((resolve) => {
      release = resolve;
    });
    author = "dana";
    await morePolls(1);
    const box = await openComposer();
    typeInto(box, "half a thought");
    release();
    await new Promise((resolve) => setTimeout(resolve, POLL_MS * 5));

    expect(mounted.host.querySelector("textarea")?.value).toBe("half a thought");
    expect(text()).toContain("by octo");
  });

  it("drops new commits that land after a comment was started", async () => {
    mounted = await mountForInteraction(<Live />);
    head = NEW;
    patch = "@@ -5 +5 @@\n-old\n+second";
    let release = () => {};
    holdFiles = new Promise<void>((resolve) => {
      release = resolve;
    });
    await clickButton("Load new commits");
    await waitFor(() => filesReads === 2, "the files read");
    const box = await openComposer();
    typeInto(box, "half a thought");
    release();
    await waitFor(() => text().includes("Post or clear the comment"), "the reason");

    expect(mounted.host.querySelector("textarea")?.value).toBe("half a thought");
    expect(text()).toContain("first");
  });
});
