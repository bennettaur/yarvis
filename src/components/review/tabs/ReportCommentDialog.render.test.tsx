import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { prDetailKey } from "../../../lib/pr/cache";
import type { PrRef } from "../../../lib/pr/types";
import { clearResourceCache, primeCache, resourceCacheSize } from "../../../lib/resourceCache";
import type { ReportCommentPreview } from "../../../lib/reviewWorkspaces/reportComment";
import { mountForInteraction, waitFor } from "../../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../../test/sidecarApi";
import ReportCommentDialog from "./ReportCommentDialog";

const prRef: PrRef = { provider: "github", owner: "acme", repo: "widgets", number: 7 };
const available: ReportCommentPreview["available"] = [
  { part: "summary", label: "Summary" },
  { part: "claims", label: "Claim ledger" },
];

let sent: unknown[] = [];
let closed = 0;
let preview: (parts: string) => Partial<ReportCommentPreview>;
let answer: () => Response;
let previewing: () => Promise<Response | undefined>;
let unmount = () => {};

beforeEach(() => {
  sent = [];
  closed = 0;
  preview = (parts) => ({ body: parts && `text of ${parts}` });
  answer = () => Response.json({ ok: true }, { status: 201 });
  previewing = async () => undefined;
  stubSidecarApi({
    sidecarFetch: async (path: string, init?: RequestInit) => {
      expect(path).toStartWith("/api/review-workspaces/ws/prs/pr1/report-comment");
      if (init?.method === "POST") {
        sent.push(JSON.parse(String(init.body)));
        return answer();
      }
      const parts = new URL(path, "http://x").searchParams.get("parts") ?? "";
      const instead = await previewing();
      if (instead) return instead;
      return Response.json({ available, body: "", ...preview(parts) });
    },
  });
});
afterEach(() => {
  unmount();
  clearResourceCache();
});
afterAll(resetSidecarApi);

async function mount() {
  const mounted = await mountForInteraction(
    createElement(ReportCommentDialog, {
      workspaceId: "ws",
      prId: "pr1",
      prRef,
      onClose: () => closed++,
    }),
  );
  unmount = mounted.unmount;
  const { host } = mounted;
  const boxes = () => [...host.querySelectorAll<HTMLInputElement>('input[type="checkbox"]')];
  await waitFor(() => boxes().length > 0, "the parts");
  const button = (label: string) =>
    [...host.querySelectorAll("button")].find((b) => b.textContent === label);
  return { host, boxes, button };
}

describe("ReportCommentDialog", () => {
  it("offers the report's parts, none ticked, and can't post until one is", async () => {
    const { host, boxes, button } = await mount();
    expect([...host.querySelectorAll("label")].map((l) => l.textContent)).toEqual([
      "Summary",
      "Claim ledger",
    ]);
    expect(boxes().some((b) => b.checked)).toBe(false);
    expect(button("Post comment")?.disabled).toBe(true);
    expect(host.querySelector("pre")).toBeNull();
  });

  it("posts exactly the text it shows, and only on the button", async () => {
    const { host, boxes, button } = await mount();
    boxes()[0]?.click();
    boxes()[1]?.click();
    await waitFor(() => button("Post comment")?.disabled === false, "the preview");
    expect(host.querySelector("pre")?.textContent).toBe("text of summary,claims");
    expect(sent).toEqual([]);
    primeCache(prDetailKey(prRef), "the PR without the comment");
    button("Post comment")?.click();
    await waitFor(() => host.querySelector('[role="status"]') !== null, "the post");
    expect(sent).toEqual([{ parts: ["summary", "claims"], shown: "text of summary,claims" }]);
    expect(resourceCacheSize()).toBe(0);
    expect(button("Post comment")).toBeUndefined();
    button("Close")?.click();
    expect(closed).toBe(1);
  });

  it("shows the new text, unposted, when the report changed since it was shown", async () => {
    const { host, boxes, button } = await mount();
    boxes()[0]?.click();
    await waitFor(() => button("Post comment")?.disabled === false, "the preview");
    answer = () => Response.json({ error: "It changed." }, { status: 409 });
    preview = () => ({ body: "newer text", notice: "The PR has changed." });
    button("Post comment")?.click();
    await waitFor(() => host.querySelector("pre")?.textContent === "newer text", "the new text");
    // A refusal posted nothing, so there is no need to check the PR.
    expect(host.querySelector('[role="alert"]')?.textContent).toBe("It changed.");
    expect(host.textContent).toContain("The PR has changed.");
    expect(sent).toHaveLength(1);
  });

  it("says to check the PR when a failed post may have gone up", async () => {
    const { host, boxes, button } = await mount();
    boxes()[0]?.click();
    await waitFor(() => button("Post comment")?.disabled === false, "the preview");
    answer = () => Response.json({ error: "timed out" }, { status: 502 });
    primeCache(prDetailKey(prRef), "the PR without the comment");
    button("Post comment")?.click();
    await waitFor(() => host.querySelector('[role="alert"]') !== null, "the failure");
    expect(host.querySelector('[role="alert"]')?.textContent).toContain(
      "The comment may have been posted. Check the pull request before posting again",
    );
    await waitFor(() => resourceCacheSize() === 0, "the PR to be read again");
  });

  it("can't post the last text while the newly picked parts are being read", async () => {
    const { host, boxes, button } = await mount();
    boxes()[0]?.click();
    await waitFor(() => button("Post comment")?.disabled === false, "the preview");
    let read = (_: undefined) => {};
    previewing = () => new Promise((resolve) => (read = resolve));
    boxes()[1]?.click();
    await waitFor(() => button("Post comment")?.disabled === true, "the button to turn off");
    read(undefined);
    await waitFor(() => button("Post comment")?.disabled === false, "the new preview");
    expect(host.querySelector("pre")?.textContent).toBe("text of summary,claims");
  });

  it("reads the comment again after a failure, which leaves no old text up", async () => {
    const { host, boxes, button } = await mount();
    boxes()[0]?.click();
    await waitFor(() => button("Post comment")?.disabled === false, "the preview");
    previewing = async () => Response.json({ error: "Still being fetched." }, { status: 409 });
    boxes()[1]?.click();
    await waitFor(() => button("Try again") !== undefined, "the failure");
    expect(host.querySelector('[role="alert"]')?.textContent).toBe("Still being fetched.");
    expect(host.querySelector("pre")).toBeNull();
    previewing = async () => undefined;
    button("Try again")?.click();
    await waitFor(() => button("Post comment")?.disabled === false, "the new preview");
    expect(host.querySelector('[role="alert"]')).toBeNull();
    expect(button("Try again")).toBeUndefined();
  });

  it("won't post a comment the server says is a problem", async () => {
    preview = (parts) => ({ body: parts, problem: "Too long." });
    const { host, boxes, button } = await mount();
    boxes()[0]?.click();
    await waitFor(() => host.textContent?.includes("Too long.") === true, "the problem");
    await waitFor(() => host.querySelector("pre")?.textContent === "summary", "the preview");
    expect(button("Post comment")?.disabled).toBe(true);
  });
});
