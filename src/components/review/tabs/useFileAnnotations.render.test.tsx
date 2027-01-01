import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { act, createElement, Fragment, useState } from "react";
import { prDetailKey } from "../../../lib/pr/cache";
import type { PrDetail, PrRef, SeenCommits } from "../../../lib/pr/types";
import { primeCache } from "../../../lib/resourceCache";
import { resetPrApi, stubPrApi } from "../../../test/prApi";
import { mountForInteraction, typeInto, waitFor } from "../../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../../test/sidecarApi";
import { type FileAnnotations, useFileAnnotations } from "./useFileAnnotations";

const ref: PrRef = { provider: "github", owner: "acme", repo: "widgets", number: 7 };
let latest: FileAnnotations | null = null;

const FILE = { content: "one\ntwo\nthree\n", sha: "h" };
let showFile: (file: typeof FILE) => void = () => {};

function Harness({ canComment }: { canComment: boolean }) {
  const [head, setHead] = useState(FILE);
  showFile = setHead;
  latest = useFileAnnotations({
    prRef: ref,
    // The checkout is already past the commit the file was read at.
    pr: { headSha: "checkout", baseSha: "base", mergeBaseSha: "merge" },
    path: "src/a.ts",
    head,
    canComment,
  });
  // Rendered in place of the editor's view zones, so a test can use the composer.
  return createElement(
    Fragment,
    null,
    latest.zones.map((z) => createElement(Fragment, { key: z.id }, z.render())),
  );
}

let unmount = () => {};
let host: HTMLElement | null = null;
afterEach(() => {
  unmount();
  latest = null;
});
afterAll(() => {
  resetPrApi();
  resetSidecarApi();
});

async function mount(canComment: boolean) {
  primeCache(prDetailKey(ref), { reviewThreads: [] } as unknown as PrDetail);
  const mounted = await mountForInteraction(createElement(Harness, { canComment }));
  unmount = mounted.unmount;
  host = mounted.host;
}

describe("useFileAnnotations.onLineAction", () => {
  it("says why a comment can't go on a file the PR doesn't change", async () => {
    await mount(false);
    await act(async () =>
      latest?.onLineAction({ kind: "comment", side: "RIGHT", startLine: 2, endLine: 2 }),
    );
    expect(latest?.notice).toBe("Comments go on files the pull request changes.");
    await act(async () => latest?.dismissNotice());
    expect(latest?.notice).toBeNull();
  });

  it("opens a composer on a changed file, with no notice", async () => {
    await mount(true);
    await act(async () =>
      latest?.onLineAction({ kind: "comment", side: "LEFT", startLine: 1, endLine: 3 }),
    );
    expect(latest?.notice).toBeNull();
    expect(latest?.zones.some((z) => z.id.startsWith("comment:"))).toBe(true);
  });

  it("asks questions only about the new version of the file", async () => {
    await mount(true);
    await act(async () =>
      latest?.onLineAction({ kind: "ask", side: "LEFT", startLine: 1, endLine: 1 }),
    );
    expect(latest?.notice).toBe("Questions are asked about the new version of the file.");
  });

  it("asks a question at the commit its lines were picked at, and shows why it was refused", async () => {
    let asked: Record<string, unknown> | null = null;
    stubSidecarApi({
      sidecarFetch: async (path: string, init?: RequestInit) => {
        if (path !== "/api/pr/insight") return new Response(JSON.stringify({ insights: [] }));
        asked = JSON.parse(String(init?.body));
        return new Response(JSON.stringify({ error: "New commits were pushed" }), { status: 409 });
      },
    });
    await mount(true);
    await act(async () =>
      latest?.onLineAction({ kind: "ask", side: "RIGHT", startLine: 2, endLine: 3 }),
    );
    await waitFor(() => host?.querySelector("textarea") != null, "the question box");
    await act(async () => showFile({ content: "zero\none\ntwo\nthree\n", sha: "newer" }));
    typeInto(host?.querySelector("textarea") as HTMLTextAreaElement, "why?");
    const ask = () =>
      Array.from(host?.querySelectorAll("button") ?? []).find(
        (b) => b.textContent === "Ask" && !b.disabled,
      );
    await waitFor(() => ask() !== undefined, "the Ask button");
    ask()?.click();
    await waitFor(
      () => (host?.textContent ?? "").includes("New commits were pushed"),
      "the refusal",
    );
    expect(asked).toMatchObject({
      headSha: "h",
      startLine: 2,
      endLine: 3,
      selection: "two\nthree",
      question: "why?",
    });
  });
});

describe("useFileAnnotations comment zones", () => {
  it("fills a suggested change from the head's lines a selection covers", async () => {
    await mount(true);
    await act(async () =>
      latest?.onLineAction({ kind: "comment", side: "RIGHT", startLine: 2, endLine: 3 }),
    );
    await waitFor(() => host?.querySelector("textarea") != null, "the composer");
    const suggest = Array.from(host?.querySelectorAll("button") ?? []).find(
      (b) => b.textContent === "Suggest change",
    );
    await act(async () => suggest?.click());
    expect(host?.querySelector("textarea")?.value).toBe("```suggestion\ntwo\nthree\n```\n");
  });

  it("posts a comment at the commit its lines were picked at after a newer file loads", async () => {
    let sent: SeenCommits | undefined;
    stubPrApi({
      postPrComment: async (_ref, _comment, seen) => {
        sent = seen;
        return { ok: true, placement: "line" };
      },
    });
    await mount(true);
    await act(async () =>
      latest?.onLineAction({ kind: "comment", side: "RIGHT", startLine: 2, endLine: 2 }),
    );
    await waitFor(() => host?.querySelector("textarea") != null, "the composer");
    await act(async () => showFile({ content: "zero\none\ntwo\nthree\n", sha: "newer" }));
    typeInto(host?.querySelector("textarea") as HTMLTextAreaElement, "about two");
    const post = () =>
      Array.from(host?.querySelectorAll("button") ?? []).find(
        (b) => b.textContent === "Comment" && !b.disabled,
      );
    await waitFor(() => post() !== undefined, "the Comment button");
    post()?.click();
    await waitFor(() => sent !== undefined, "the comment");
    expect(sent).toEqual({ headSha: "h" });
  });

  it("keeps a zone under the line for the note when GitHub moved the comment onto the file", async () => {
    stubPrApi({ postPrComment: async () => ({ ok: true, placement: "file" }) });
    await mount(true);
    await act(async () =>
      latest?.onLineAction({ kind: "comment", side: "RIGHT", startLine: 2, endLine: 2 }),
    );
    await waitFor(() => host?.querySelector("textarea") != null, "the composer");
    const box = host?.querySelector("textarea");
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")?.set?.call(
        box,
        "outside the diff",
      );
      box?.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () =>
      Array.from(host?.querySelectorAll("button") ?? [])
        .find((b) => b.textContent === "Comment")
        ?.click(),
    );

    await waitFor(
      () => (host?.textContent ?? "").includes("Posted on the whole file instead"),
      "the moved-to-file note",
    );
    expect(latest?.zones.map((z) => z.id)).toContain("comment:RIGHT:2");
  });
});
