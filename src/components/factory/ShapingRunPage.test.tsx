import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import type { ShapingDoc, ShapingRun } from "../../lib/factoryShaping";
import { clearResourceCache } from "../../lib/resourceCache";
import { resetPtyApi, stubPtyApi } from "../../test/ptyApi";
import { mountForInteraction, typeInto, waitFor } from "../../test/render";
import { resetSidecarApi, stubSidecarApi } from "../../test/sidecarApi";
import ShapingRunPage from "./ShapingRunPage";
import ShapingSection from "./ShapingSection";

const RUN: ShapingRun = {
  id: "s1",
  kind: "pitch",
  title: "Faster refunds",
  pitch: "Refunds take days.",
  status: "active",
  workspaceId: "w1",
  workspaceStatus: "active",
  workspaceError: null,
  createdAt: "2026-12-21T10:00:00Z",
  finishedAt: null,
};

let run = RUN;
let doc: ShapingDoc = { content: null, hash: null, problem: null };
let saveRefusal: string | null = null;
let calls: { method: string; path: string; body: unknown }[] = [];
let unmount = () => {};

beforeEach(() => {
  clearResourceCache();
  run = RUN;
  doc = { content: "# Problem", hash: "h1", problem: null };
  saveRefusal = null;
  calls = [];
  stubPtyApi({ ptyExists: async () => false });
  stubSidecarApi({
    sidecarFetch: async (path: string, init?: RequestInit) => {
      const method = init?.method ?? "GET";
      const body = init?.body ? JSON.parse(String(init.body)) : undefined;
      if (method !== "GET") calls.push({ method, path, body });
      if (path === "/api/factory/shaping") {
        return Response.json(method === "POST" ? { run } : { runs: [run] });
      }
      if (path.endsWith("/doc")) {
        if (saveRefusal) return Response.json({ error: saveRefusal }, { status: 409 });
        doc = { content: (body as { content: string }).content, hash: "h2", problem: null };
        return Response.json({ hash: "h2" });
      }
      if (path.endsWith("/finish")) {
        run = { ...run, status: "done", workspaceStatus: "archived" };
        doc = { ...doc, hash: null };
        return Response.json({ ok: true });
      }
      return Response.json({ run, doc });
    },
  });
});
afterEach(() => unmount());
afterAll(() => {
  resetSidecarApi();
  resetPtyApi();
});

const button = (host: HTMLElement, text: string) =>
  [...host.querySelectorAll("button")].filter((b) => b.textContent === text).pop();
const shows = (host: HTMLElement, text: string) =>
  waitFor(() => host.textContent?.includes(text) ?? false, text);

async function mountPage() {
  const view = await mountForInteraction(
    createElement(ShapingRunPage, { runId: "s1", onBack: () => {}, onOpenWorkspace: () => {} }),
  );
  unmount = view.unmount;
  await shows(view.host, "Faster refunds");
  return view.host;
}

describe("ShapingRunPage", () => {
  it("saves an edit over the version it was made from", async () => {
    const host = await mountPage();
    button(host, "Edit")?.click();
    await waitFor(() => host.querySelector("textarea") !== null, "the editor");
    typeInto(host.querySelector("textarea") as HTMLTextAreaElement, "# Better problem");
    button(host, "Save")?.click();
    await shows(host, "Better problem");
    expect(calls).toEqual([
      {
        method: "PUT",
        path: "/api/factory/shaping/s1/doc",
        body: { content: "# Better problem", hash: "h1" },
      },
    ]);
  });

  it("keeps the edit on screen when the session changed the doc first", async () => {
    saveRefusal = "file changed on disk since it was opened";
    const host = await mountPage();
    button(host, "Edit")?.click();
    await waitFor(() => host.querySelector("textarea") !== null, "the editor");
    typeInto(host.querySelector("textarea") as HTMLTextAreaElement, "mine");
    button(host, "Save")?.click();
    await shows(host, "file changed on disk");
    expect(host.querySelector("textarea")?.value).toBe("mine");
  });

  it("finishes only after a confirmation, and keeps the doc without editing", async () => {
    const host = await mountPage();
    button(host, "Finish")?.click();
    await shows(host, "deletes its workspace");
    expect(calls).toEqual([]);
    button(host, "Finish")?.click();
    await shows(host, "Refunds take days.");
    expect(calls.map((c) => c.path)).toEqual(["/api/factory/shaping/s1/finish"]);
    expect(host.textContent).toContain("Problem");
    expect(button(host, "Edit")).toBeUndefined();
  });

  it("says why the doc can't be shown", async () => {
    doc = { content: null, hash: null, problem: "the doc isn't plain text" };
    await shows(await mountPage(), "the doc isn't plain text");
  });

  it("doesn't attach a terminal while there is no session", async () => {
    await shows(await mountPage(), "No session is running");
  });
});

describe("ShapingSection", () => {
  it("starts a run and opens it", async () => {
    const opened: string[] = [];
    const view = await mountForInteraction(
      createElement(ShapingSection, { onOpen: (id: string) => opened.push(id) }),
    );
    unmount = view.unmount;
    const { host } = view;
    await shows(host, "Faster refunds");
    expect(button(host, "Start")?.disabled).toBe(true);
    host.querySelectorAll<HTMLInputElement>("input[type=radio]")[1]?.click();
    typeInto(host.querySelector("[aria-label=Title]") as HTMLInputElement, " Refunds ");
    typeInto(host.querySelector("textarea") as HTMLTextAreaElement, "See https://a.test/x");
    await waitFor(() => button(host, "Start")?.disabled === false, "the button enabled");
    button(host, "Start")?.click();
    await waitFor(() => opened.length === 1, "the run opened");
    expect(opened).toEqual(["s1"]);
    expect(calls[0]?.body).toEqual({
      kind: "feature",
      title: "Refunds",
      pitch: "See https://a.test/x",
    });
  });
});
