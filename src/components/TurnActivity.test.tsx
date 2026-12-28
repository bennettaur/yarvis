import { afterEach, describe, expect, it } from "bun:test";
import type { ToolActivity } from "../lib/chat";
import { mountForInteraction, renderToHtml, textOf } from "../test/render";
import TurnActivity from "./TurnActivity";

let cleanup: (() => void) | null = null;
afterEach(() => {
  cleanup?.();
  cleanup = null;
});

function entry(overrides: Partial<ToolActivity> = {}): ToolActivity {
  return {
    id: "c1",
    name: "search_pages",
    server: "Notion",
    args: { query: "roadmap" },
    status: "ok",
    result: '{"pages":2}',
    durationMs: 1400,
    ...overrides,
  };
}

describe("TurnActivity", () => {
  it("renders nothing when the turn did nothing worth showing", async () => {
    expect(await renderToHtml(<TurnActivity activity={[]} />)).toBe("");
  });

  it("names each tool, its server and how long it took, with details collapsed", async () => {
    const html = await renderToHtml(<TurnActivity activity={[entry()]} />);
    const text = textOf(html);
    expect(text).toContain("search_pages");
    expect(text).toContain("on Notion");
    expect(text).toContain("1.4s");
    expect(text).not.toContain("roadmap");
  });

  it("shows the arguments and result once expanded", async () => {
    const mounted = await mountForInteraction(<TurnActivity activity={[entry()]} />);
    cleanup = mounted.unmount;
    mounted.host.querySelector<HTMLButtonElement>("button[aria-expanded]")?.click();
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(mounted.host.textContent).toContain("roadmap");
    expect(mounted.host.textContent).toContain('{"pages":2}');
  });

  it("offers nothing to open on a call with no arguments or result", async () => {
    const mounted = await mountForInteraction(
      <TurnActivity activity={[entry({ args: undefined, result: undefined })]} />,
    );
    cleanup = mounted.unmount;
    expect(mounted.host.textContent).toContain("search_pages");
    expect(mounted.host.textContent).toContain("Completed");
    expect(mounted.host.querySelector("button")).toBeNull();
  });

  it("marks a denial as such rather than as a completed call", async () => {
    const html = await renderToHtml(
      <TurnActivity activity={[entry({ status: "denied", result: undefined })]} />,
    );
    expect(textOf(html)).toContain("Denied");
    expect(textOf(html)).not.toContain("Completed");
  });

  it.each([
    ["ok", "Completed"],
    ["error", "Error"],
    ["denied", "Denied"],
    ["pending", "Running"],
  ] as const)("labels a %s call %s", async (status, label) => {
    const html = await renderToHtml(<TurnActivity activity={[entry({ status })]} />);
    expect(textOf(html)).toContain(label);
  });

  it("heads a failed call's output as an error", async () => {
    const mounted = await mountForInteraction(
      <TurnActivity activity={[entry({ status: "error", result: "boom" })]} />,
    );
    cleanup = mounted.unmount;
    mounted.host.querySelector<HTMLButtonElement>("button[aria-expanded]")?.click();
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(mounted.host.textContent).toContain("Errorboom");
  });

  it("shows a call that hasn't come back as pending", async () => {
    const html = await renderToHtml(
      <TurnActivity
        activity={[entry({ status: "pending", durationMs: undefined, result: undefined })]}
        running
      />,
    );
    const text = textOf(html);
    expect(text).toContain("search_pages");
    expect(text).toContain("Running");
  });

  it("shows reasoning while it streams and keeps a finished turn's behind a disclosure", async () => {
    const live = await renderToHtml(
      <TurnActivity activity={[]} thinking="weighing it up" running />,
    );
    expect(textOf(live)).toContain("Thinking…");
    expect(textOf(live)).toContain("weighing it up");

    const done = await renderToHtml(<TurnActivity activity={[]} thinking="weighing it up" />);
    expect(textOf(done)).toContain("Thought about it");
    expect(textOf(done)).not.toContain("weighing it up");
  });

  it("folds the rows under a summary when collapsed, and reopens on click", async () => {
    const mounted = await mountForInteraction(
      <TurnActivity activity={[entry(), entry({ id: "c2", status: "error" })]} collapsed />,
    );
    cleanup = mounted.unmount;
    const toggle = mounted.host.querySelector<HTMLButtonElement>("button[aria-expanded]");
    expect(toggle?.textContent).toContain("Used 2 tool calls · 1 failed");
    expect(toggle?.getAttribute("aria-expanded")).toBe("false");
    expect(mounted.host.querySelector("[inert]")).not.toBeNull();

    toggle?.click();
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(toggle?.getAttribute("aria-expanded")).toBe("true");
    expect(mounted.host.querySelector("[inert]")).toBeNull();
  });

  it("shows no summary while the turn is still open", async () => {
    const html = await renderToHtml(<TurnActivity activity={[entry()]} running />);
    expect(textOf(html)).not.toContain("tool call");
    expect(textOf(html)).toContain("search_pages");
    expect(html).not.toContain("inert");
  });

  it("words the summary for reasoning, a single call and a denial", async () => {
    const single = await mountForInteraction(<TurnActivity activity={[entry()]} collapsed />);
    cleanup = single.unmount;
    expect(single.host.querySelector("button[aria-expanded]")?.textContent).toBe(
      "Used 1 tool call",
    );

    const mixed = await renderToHtml(
      <TurnActivity
        activity={[entry(), entry({ id: "c2", status: "denied" })]}
        thinking="hmm"
        collapsed
      />,
    );
    expect(textOf(mixed)).toContain("Thought, 2 tool calls · 1 failed");
  });

  it("flags a page the decision model warned about, on its row and in the summary", async () => {
    const page = (result: string, overrides: Partial<ToolActivity> = {}) =>
      entry({ name: "read_web_page", server: undefined, result, ...overrides });
    const injection = page('{"check":"injection","checkReason":"<web-pa…');
    const activity = [injection, page('{"check":"malicious"', { id: "c2" })];
    const text = textOf(await renderToHtml(<TurnActivity activity={activity} collapsed />));
    expect(text).toContain("Used 2 tool calls · 2 pages flagged");
    expect(text).toContain("Possible prompt injection");
    expect(text).toContain("Possibly malicious page");
    const one = textOf(await renderToHtml(<TurnActivity activity={[injection]} collapsed />));
    expect(one).toContain("Used 1 tool call · 1 page flagged");

    const unflagged = [
      page('{"check":"clean","content":"{\\"check\\":\\"injection\\""}'),
      page('{"check":"unanswered"'),
      page('{"content":"x"}'),
      { ...injection, server: "Fetcher" },
      { ...injection, name: "web_search" },
      { ...injection, status: "error" as const },
      page(`Page: ${injection.result}`),
    ].map((call, i) => ({ ...call, id: `u${i}` }));
    const quiet = textOf(await renderToHtml(<TurnActivity activity={unflagged} collapsed />));
    expect(quiet).not.toContain("flagged");
    expect(quiet).not.toContain("Possib");
  });

  it("folds again on a second click", async () => {
    const mounted = await mountForInteraction(<TurnActivity activity={[entry()]} collapsed />);
    cleanup = mounted.unmount;
    const toggle = mounted.host.querySelector<HTMLButtonElement>("button[aria-expanded]");
    expect(toggle).not.toBeNull();
    toggle?.click();
    await new Promise((resolve) => setTimeout(resolve, 20));
    toggle?.click();
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(toggle?.getAttribute("aria-expanded")).toBe("false");
    expect(mounted.host.querySelector("[inert]")).not.toBeNull();
  });
});
