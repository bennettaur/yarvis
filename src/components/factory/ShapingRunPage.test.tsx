import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import {
  type PlanBuild,
  type PlanReview,
  SHAPING_CACHE_KEYS,
  type ShapingDoc,
  type ShapingRun,
} from "../../lib/factoryShaping";
import { clearResourceCache, invalidate } from "../../lib/resourceCache";
import { resetShapingEdits } from "../../lib/shapingEdits";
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
let plan: PlanReview;
let builds: PlanBuild[] = [];
let openedBuilds: string[] = [];
let acceptRefusal: string | null = null;
let saveRefusal: string | null = null;
/** Holds plan loads, accepts and doc saves until it resolves. */
let held: Promise<void> | null;
let calls: { method: string; path: string; body: unknown }[] = [];
let unmount = () => {};

/** xterm needs one, and happy-dom has none. */
class NoopIntersectionObserver {
  observe() {}
  unobserve() {}
  disconnect() {}
}
const globalWithObserver = globalThis as { IntersectionObserver?: unknown };
const hadObserver = "IntersectionObserver" in globalWithObserver;
const realObserver = globalWithObserver.IntersectionObserver;

beforeEach(() => {
  globalWithObserver.IntersectionObserver = NoopIntersectionObserver;
  clearResourceCache();
  resetShapingEdits();
  run = RUN;
  doc = { content: "# Problem", hash: "h1", problem: null };
  saveRefusal = null;
  acceptRefusal = null;
  builds = [];
  openedBuilds = [];
  plan = {
    hash: "p1",
    doc: "# Problem\u200B",
    title: "Faster refunds",
    repos: [
      {
        cloneUrl: "git@github.com:acme/widget.git",
        criteria: ["Refunds post the same day", "Failures show an error"],
        buildAndTest: "bun test",
        tooling: "",
        registered: null,
      },
      {
        cloneUrl: "git@github.com:acme/api.git",
        criteria: ["The API says when"],
        buildAndTest: "",
        tooling: "",
        registered: "acme/api",
      },
    ],
    lines: [
      { id: "_default", name: "Default", repos: null },
      { id: "api", name: "API work", repos: ["acme/api"] },
    ],
    problem: null,
  };
  calls = [];
  held = null;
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
        await held;
        if (saveRefusal) return Response.json({ error: saveRefusal }, { status: 409 });
        doc = { content: (body as { content: string }).content, hash: "h2", problem: null };
        return Response.json({ hash: "h2" });
      }
      if (path.endsWith("/finish")) {
        run = { ...run, status: "done", workspaceStatus: "archived" };
        doc = { ...doc, hash: null };
        return Response.json({ ok: true });
      }
      if (path.endsWith("/plan")) {
        await held;
        return Response.json(plan);
      }
      if (path.endsWith("/accept")) {
        await held;
        if (acceptRefusal) return Response.json({ error: acceptRefusal }, { status: 409 });
        builds = [{ id: "f1", repo: "acme/widget", status: "queued" }];
        return Response.json({ builds });
      }
      return Response.json({ run, doc, builds });
    },
  });
});
afterEach(() => unmount());
afterAll(() => {
  if (hadObserver) globalWithObserver.IntersectionObserver = realObserver;
  else delete globalWithObserver.IntersectionObserver;
  resetSidecarApi();
  resetPtyApi();
});

const button = (host: HTMLElement, text: string) =>
  [...host.querySelectorAll("button")].filter((b) => b.textContent === text).pop();
const shows = (host: HTMLElement, text: string) =>
  waitFor(() => host.textContent?.includes(text) ?? false, text);

async function mountPage() {
  const view = await mountForInteraction(
    createElement(ShapingRunPage, {
      runId: "s1",
      onBack: () => {},
      onOpenWorkspace: () => {},
      onOpenBuild: (id: string) => openedBuilds.push(id),
    }),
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
    expect(button(host, "Finish")?.disabled).toBe(true);
    typeInto(host.querySelector("textarea") as HTMLTextAreaElement, "# Better problem");
    button(host, "Save")?.click();
    await waitFor(() => host.querySelector("textarea") === null, "the editor closed");
    await shows(host, "Better problem");
    expect(calls).toEqual([
      {
        method: "PUT",
        path: "/api/factory/shaping/s1/doc",
        body: { content: "# Better problem", hash: "h1" },
      },
    ]);
  });

  it("won't save an edit once the page has read a newer version", async () => {
    const host = await mountPage();
    button(host, "Edit")?.click();
    await waitFor(() => host.querySelector("textarea") !== null, "the editor");
    typeInto(host.querySelector("textarea") as HTMLTextAreaElement, "mine");
    doc = { content: "the session's", hash: "h3", problem: null };
    invalidate(SHAPING_CACHE_KEYS.run("s1"));
    await shows(host, "The session has changed the doc");
    expect(button(host, "Save")?.disabled).toBe(true);
    expect(host.querySelector("textarea")?.value).toBe("mine");
    expect(calls).toEqual([]);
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

  it("returns focus to Finish when the confirmation is cancelled", async () => {
    const host = await mountPage();
    const finish = button(host, "Finish");
    finish?.click();
    await shows(host, "deletes its workspace");
    button(host, "Cancel")?.click();
    await waitFor(() => document.activeElement === finish, "focus back on Finish");
    expect(calls).toEqual([]);
  });

  it("accepts the plan as reviewed and edited, then links to its builds", async () => {
    const host = await mountPage();
    button(host, "Build it")?.click();
    await shows(host, "New to Yarvis");
    // The invisible character is written out, not hidden.
    expect(host.textContent).toContain("# Problem⟦U+200B⟧");
    expect(host.textContent).toContain("1 invisible");
    const areas = host.querySelectorAll("textarea");
    typeInto(areas[0] as HTMLTextAreaElement, "Refunds post the same day\n\n");
    [...host.querySelectorAll("button")].filter((b) => b.textContent === "Drop")[1]?.click();
    await waitFor(() => !host.textContent?.includes("Already in Yarvis"), "the repo dropped");
    button(host, "Accept and build")?.click();
    await waitFor(() => button(host, "acme/widget: queued") !== undefined, "the build's link");
    expect(calls).toEqual([
      {
        method: "POST",
        path: "/api/factory/shaping/s1/accept",
        body: {
          hash: "p1",
          title: "Faster refunds",
          lineId: "_default",
          repos: [
            {
              cloneUrl: "git@github.com:acme/widget.git",
              criteria: ["Refunds post the same day"],
              buildAndTest: "bun test",
              tooling: "",
            },
          ],
        },
      },
    ]);
    button(host, "acme/widget: queued")?.click();
    expect(openedBuilds).toEqual(["f1"]);
    unmount();
    const again = await mountPage();
    await waitFor(() => button(again, "Build it") !== undefined, "the session, not the plan");
    expect(again.textContent).not.toContain("Review the plan");
  });

  it("offers a line only once it builds in every repo of the plan", async () => {
    const host = await mountPage();
    button(host, "Build it")?.click();
    await shows(host, "New to Yarvis");
    const lines = () => [...host.querySelectorAll("option")].map((o) => o.textContent);
    expect(lines()).toEqual(["Default"]);
    button(host, "Drop")?.click();
    [...host.querySelectorAll("button")].find((b) => b.textContent === "Drop")?.click();
    await waitFor(() => host.querySelectorAll("fieldset").length === 0, "both dropped");
    expect(button(host, "Accept and build")?.disabled).toBe(true);
    plan = { ...plan, repos: plan.repos.slice(1) };
    button(host, "Load the latest")?.click();
    await waitFor(() => lines().length === 2, "the second line offered");
    expect(lines()).toEqual(["Default", "API work"]);
  });

  it("keeps the review on screen when the plan changed underneath it", async () => {
    acceptRefusal = "the session changed the plan while you were reviewing it; review it again";
    const host = await mountPage();
    button(host, "Build it")?.click();
    await shows(host, "New to Yarvis");
    button(host, "Accept and build")?.click();
    await shows(host, "the session changed the plan");
    expect(button(host, "Accept and build")?.disabled).toBe(false);
  });

  it("keeps an unsaved doc edit when the page is left and opened again", async () => {
    let host = await mountPage();
    button(host, "Edit")?.click();
    await waitFor(() => host.querySelector("textarea") !== null, "the editor");
    typeInto(host.querySelector("textarea") as HTMLTextAreaElement, "half a thought");
    unmount();
    host = await mountPage();
    expect(host.querySelector("textarea")?.value).toBe("half a thought");
    expect(button(host, "Finish")?.disabled).toBe(true);
    button(host, "Cancel")?.click();
    await waitFor(() => host.querySelector("textarea") === null, "the editor closed");
    unmount();
    host = await mountPage();
    await waitFor(() => button(host, "Edit") !== undefined, "the doc");
    expect(host.querySelector("textarea")).toBeNull();
  });

  it("keeps an edited plan until the latest is loaded, and reads an unedited one again", async () => {
    const title = (host: HTMLElement) =>
      host.querySelector<HTMLInputElement>('section[aria-label="Review the plan"] input');
    let host = await mountPage();
    button(host, "Build it")?.click();
    await waitFor(() => title(host) !== null, "the plan");
    unmount();
    host = await mountPage();
    expect(title(host)).toBeNull();

    button(host, "Build it")?.click();
    await waitFor(() => title(host) !== null, "the plan again");
    typeInto(title(host) as HTMLInputElement, "Refunds today");
    unmount();
    plan = { ...plan, hash: "p2", title: "The session's new title" };
    host = await mountPage();
    expect(title(host)?.value).toBe("Refunds today");
    button(host, "Back to the session")?.click();
    await waitFor(() => title(host) === null, "the session");
    button(host, "Build it")?.click();
    await waitFor(() => title(host)?.value === "Refunds today", "the edited plan");
    acceptRefusal = "the session changed the plan while you were reviewing it; review it again";
    button(host, "Accept and build")?.click();
    await shows(host, "the session changed the plan");
    // Sent as the version it was made from, and still there once refused.
    expect(calls[calls.length - 1]?.body).toMatchObject({ hash: "p1", title: "Refunds today" });
    expect(title(host)?.value).toBe("Refunds today");
    button(host, "Load the latest")?.click();
    await waitFor(() => title(host)?.value === "The session's new title", "the latest plan");
  });

  it("shows the plan when a load from before the page was left clears the edits", async () => {
    const title = (host: HTMLElement) =>
      host.querySelector<HTMLInputElement>('section[aria-label="Review the plan"] input');
    let host = await mountPage();
    button(host, "Build it")?.click();
    await waitFor(() => title(host) !== null, "the plan");
    typeInto(title(host) as HTMLInputElement, "Refunds today");
    let release = () => {};
    held = new Promise((resolve) => {
      release = resolve;
    });
    button(host, "Load the latest")?.click();
    unmount();
    host = await mountPage();
    expect(title(host)?.value).toBe("Refunds today");
    release();
    await waitFor(() => title(host)?.value === "Faster refunds", "the plan loaded");
  });

  it("closes the review when an accept from before the page was left goes through", async () => {
    let host = await mountPage();
    button(host, "Build it")?.click();
    await shows(host, "New to Yarvis");
    button(host, "Drop")?.click();
    await waitFor(() => host.querySelectorAll("fieldset").length === 1, "a repo dropped");
    let release = () => {};
    held = new Promise((resolve) => {
      release = resolve;
    });
    button(host, "Accept and build")?.click();
    unmount();
    host = await mountPage();
    await shows(host, "Review the plan");
    release();
    await waitFor(() => button(host, "Build it") !== undefined, "the session");
    expect(host.textContent).not.toContain("Review the plan");
  });

  it("keeps what is typed in the doc while a save is on its way", async () => {
    const host = await mountPage();
    button(host, "Edit")?.click();
    await waitFor(() => host.querySelector("textarea") !== null, "the editor");
    let release = () => {};
    held = new Promise((resolve) => {
      release = resolve;
    });
    button(host, "Save")?.click();
    typeInto(host.querySelector("textarea") as HTMLTextAreaElement, "typed during the save");
    release();
    await waitFor(() => button(host, "Save")?.disabled === false, "the save landed");
    expect(host.querySelector("textarea")?.value).toBe("typed during the save");
    expect(host.textContent).not.toContain("The session has changed the doc");
    button(host, "Save")?.click();
    await waitFor(() => host.querySelector("textarea") === null, "the second save");
    expect(calls.map((c) => (c.body as { hash: string }).hash)).toEqual(["h1", "h2"]);
  });

  it("drops an edited plan once its run is over", async () => {
    let host = await mountPage();
    button(host, "Build it")?.click();
    await shows(host, "New to Yarvis");
    button(host, "Drop")?.click();
    await waitFor(() => host.querySelectorAll("fieldset").length === 1, "a repo dropped");
    unmount();
    run = { ...RUN, status: "done", workspaceStatus: "archived" };
    clearResourceCache();
    host = await mountPage();
    await shows(host, "Refunds take days.");
    unmount();
    run = RUN;
    clearResourceCache();
    host = await mountPage();
    await waitFor(() => button(host, "Build it") !== undefined, "the session");
    expect(host.textContent).not.toContain("Review the plan");
  });

  it("can't build before there is a doc", async () => {
    doc = { content: null, hash: null, problem: null };
    expect(button(await mountPage(), "Build it")?.disabled).toBe(true);
  });

  it("says why the doc can't be shown", async () => {
    doc = { content: null, hash: null, problem: "the doc isn't plain text" };
    await shows(await mountPage(), "the doc isn't plain text");
  });

  it("attaches to the workspace's agent session once it exists", async () => {
    const attached: string[] = [];
    stubPtyApi({
      ptyExists: async (id: string) => id === "ws-claude:w1",
      onPtyOutput: async () => () => {},
      onPtyExit: async () => () => {},
      killPty: async () => {},
      resizePty: async () => {},
      attachPty: async (id: string) => {
        attached.push(id);
        return { scrollback: [], endOffset: 0 };
      },
    });
    await mountPage();
    await waitFor(() => attached.length > 0, "the terminal to attach");
    expect(attached[0]).toBe("ws-claude:w1");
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
