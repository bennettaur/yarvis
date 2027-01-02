import { afterEach, describe, expect, it } from "bun:test";
import { type ComponentProps, createElement } from "react";
import { mountForInteraction, renderToHtml, textOf, waitFor } from "../test/render";
import ChatMessages from "./ChatMessages";

const EMPTY_HINT = "Start a conversation.";

let cleanup: (() => void) | null = null;
afterEach(() => {
  cleanup?.();
  cleanup = null;
});

const settle = () => new Promise((resolve) => setTimeout(resolve, 20));

/** Finds a button by its visible text or its screen-reader label. */
function button(host: HTMLElement, name: string): HTMLButtonElement | undefined {
  return Array.from(host.querySelectorAll("button")).find((b) => b.textContent === name);
}

async function mount(props: Partial<ComponentProps<typeof ChatMessages>>) {
  const mounted = await mountForInteraction(
    createElement(ChatMessages, {
      messages: [],
      streaming: "",
      busy: false,
      emptyHint: EMPTY_HINT,
      ...props,
    }),
  );
  cleanup = mounted.unmount;
  return mounted.host;
}

function render(props: Partial<ComponentProps<typeof ChatMessages>>) {
  return renderToHtml(
    createElement(ChatMessages, {
      messages: [],
      streaming: "",
      busy: false,
      emptyHint: EMPTY_HINT,
      ...props,
    }),
  );
}

describe("ChatMessages", () => {
  it("renders assistant markdown as formatted HTML", async () => {
    const html = await render({
      messages: [{ role: "assistant", content: "## Plan\n\n- **first** step\n- `bun test`\n" }],
    });
    expect(html).toContain(">Plan</h2>");
    expect(html).toContain("<li");
    expect(html).toContain("<strong");
    expect(html).toContain("<code");
  });

  it("renders GitHub-flavored tables from the assistant", async () => {
    const html = await render({
      messages: [{ role: "assistant", content: "| a | b |\n| --- | --- |\n| 1 | 2 |" }],
    });
    expect(html).toContain("<table");
    expect(html).toContain("<th");
    expect(html).toContain("<td");
  });

  it("renders fenced code from the assistant as a code block", async () => {
    const html = await render({
      messages: [{ role: "assistant", content: '```ts\nconst x = "hi";\n```' }],
    });
    expect(html).toContain("<pre");
    expect(html).toContain('const x = "hi";');
    expect(html).not.toContain("```");
  });

  it("escapes raw HTML in an assistant reply instead of rendering it", async () => {
    const html = await render({
      messages: [{ role: "assistant", content: 'hi <img src=x onerror="alert(1)"> there' }],
    });
    expect(html).toContain("&lt;img");
    expect(html).not.toContain("<img");
  });

  it("does not fetch images an assistant reply asks for", async () => {
    const html = await render({
      messages: [{ role: "assistant", content: "![leak](https://elsewhere.example/p.png?q=1)" }],
    });
    expect(html).not.toContain("<img");
    expect(html).not.toContain("src=");
    // Shown as a placeholder whose title carries the destination.
    expect(html).toContain("leak");
    expect(html).toContain('title="https://elsewhere.example/p.png?q=1"');
  });

  it("opens a PR link from an assistant reply inside Yarvis instead of the browser", async () => {
    const html = await render({
      messages: [{ role: "assistant", content: "See [#12](https://github.com/o/r/pull/12)" }],
    });
    expect(html).toContain('aria-label="Open in Yarvis: https://github.com/o/r/pull/12"');
    expect(html).toContain('aria-label="Open in browser"');
  });

  it("keeps user text verbatim while formatting the assistant's reply", async () => {
    const html = await render({
      messages: [
        { role: "user", content: "rename __init__ to *setup*" },
        { role: "assistant", content: "renamed *setup*" },
      ],
    });
    expect(html).toContain("rename __init__ to *setup*");
    expect(html).toContain("<em>setup</em>");
  });

  it("formats the in-flight streaming reply as markdown, replacing hint and indicator", async () => {
    const html = await render({ streaming: "**partly** there", busy: true });
    expect(html).toContain("<strong");
    expect(html).not.toContain(EMPTY_HINT);
    expect(html).not.toContain("Thinking…");
  });

  it("shows the waiting indicator while a reply has yet to produce text", async () => {
    const html = await render({
      messages: [{ role: "user", content: "hello" }],
      busy: true,
    });
    expect(html).toContain("Thinking…");
  });

  it("drops the waiting indicator once reasoning or tool calls arrive", async () => {
    // The reasoning trigger says "Thinking…" too, so one match means the indicator is gone.
    const reasoning = await render({ busy: true, thinking: "weighing it up" });
    expect(textOf(reasoning).match(/Thinking…/g)).toHaveLength(1);
    const tools = await render({
      busy: true,
      activity: [{ id: "c1", name: "search_pages", status: "pending" as const }],
    });
    expect(textOf(tools)).not.toContain("Thinking…");
  });

  it("labels Telegram-relayed messages by sender", async () => {
    const html = await render({
      messages: [
        {
          role: "user",
          content: "check *this*",
          metadata: { source: "telegram" as const, telegramUsername: "mike" },
        },
      ],
    });
    expect(html).toContain("Telegram · @mike");
    expect(html).toContain("check *this*");
  });

  it("folds a scheduled task's prompt away from the user's words, and opens it on request", async () => {
    const prompt = "[Scheduled task: Check CI]\nLook at CI again\u202e";
    const host = await mount({
      messages: [
        { role: "user", content: prompt, metadata: { source: "scheduled-task" as const } },
        // The same text typed by the user is the user's: only the stored source counts.
        { role: "user", content: prompt },
      ],
    });
    const [scheduled, typed] = host.querySelectorAll<HTMLElement>('[data-slot="message"]');
    expect(scheduled.dataset.align).toBe("start");
    expect(scheduled.querySelector('[data-slot="bubble"]')).toBeNull();
    expect(scheduled.textContent).not.toContain("Look at CI again");
    expect(typed.querySelector('[data-slot="bubble"]')?.textContent).toBe(prompt);

    button(scheduled, "Yarvis · scheduled task")?.click();
    await waitFor(() => scheduled.textContent?.includes("Look at CI again") ?? false);
    // Written out, so nothing in the assistant's own note is hidden from the user.
    expect(scheduled.textContent).toContain("U+202E");
  });

  it("shows the empty hint until there is something to render", async () => {
    const html = await render({});
    expect(html).toContain(EMPTY_HINT);
    expect(await render({ messages: [{ role: "user", content: "hello" }] })).not.toContain(
      EMPTY_HINT,
    );
  });

  it("offers Resend and Edit on persisted user messages when the thread can rewind", async () => {
    const html = await render({
      messages: [
        { id: "m1", role: "user", content: "hello" },
        { id: "m2", role: "assistant", content: "hi" },
      ],
      onRewind: () => {},
    });
    expect(html).toContain(">Resend</span>");
    expect(html).toContain(">Edit</span>");
    // Only the one user message gets them.
    expect(html.match(/>Resend</g)).toHaveLength(1);
  });

  it("resends a user message as it was", async () => {
    const rewound: Array<[string, string]> = [];
    const host = await mount({
      messages: [{ id: "m1", role: "user", content: "hello" }],
      onRewind: (id, text) => rewound.push([id, text]),
    });
    button(host, "Resend")?.click();
    expect(rewound).toEqual([["m1", "hello"]]);
  });

  it("resends a scheduled task's prompt whole, though it is folded away", async () => {
    const rewound: Array<[string, string]> = [];
    const host = await mount({
      messages: [
        { id: "m1", role: "user", content: "check CI", metadata: { source: "scheduled-task" } },
      ],
      onRewind: (id, text) => rewound.push([id, text]),
    });
    button(host, "Resend")?.click();
    expect(rewound).toEqual([["m1", "check CI"]]);
  });

  it("resends a user message as edited, and not while the edit is blank", async () => {
    const rewound: Array<[string, string]> = [];
    const host = await mount({
      messages: [{ id: "m1", role: "user", content: "hello" }],
      onRewind: (id, text) => rewound.push([id, text]),
    });
    button(host, "Edit")?.click();
    await settle();
    const box = host.querySelector<HTMLTextAreaElement>('textarea[aria-label="Edit message"]');
    expect(box?.value).toBe("hello");

    const type = async (text: string) => {
      const setValue = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")?.set;
      setValue?.call(box, text);
      box?.dispatchEvent(new Event("input", { bubbles: true }));
      await settle();
    };
    await type("  ");
    expect(button(host, "Save & resend")?.disabled).toBe(true);

    await type("hello there");
    button(host, "Save & resend")?.click();
    expect(rewound).toEqual([["m1", "hello there"]]);
  });

  it("puts the message back unchanged when the edit is cancelled", async () => {
    const rewound: Array<[string, string]> = [];
    const host = await mount({
      messages: [{ id: "m1", role: "user", content: "hello" }],
      onRewind: (id, text) => rewound.push([id, text]),
    });
    button(host, "Edit")?.click();
    await settle();
    button(host, "Cancel")?.click();
    await settle();
    expect(host.querySelector('textarea[aria-label="Edit message"]')).toBeNull();
    expect(host.textContent).toContain("hello");
    expect(rewound).toEqual([]);
  });

  it("hides the rewind controls without a handler, without an id, or while busy", async () => {
    const withId = [{ id: "m1", role: "user", content: "hello" }];
    expect(await render({ messages: withId })).not.toContain("Resend");
    expect(
      await render({ messages: [{ role: "user", content: "hello" }], onRewind: () => {} }),
    ).not.toContain("Resend");
    expect(await render({ messages: withId, onRewind: () => {}, busy: true })).not.toContain(
      "Resend",
    );
  });

  it("folds the in-flight tool calls once the reply text starts", async () => {
    const activity = [{ id: "c1", name: "search_pages", status: "ok" as const }];
    const open = await render({ busy: true, activity });
    expect(textOf(open)).not.toContain("tool call");
    const folded = await render({ busy: true, activity, streaming: "found it" });
    expect(textOf(folded)).toContain("Used 1 tool call");
  });

  it("folds a finished turn's tool calls and tells the speakers apart", async () => {
    const html = await render({
      messages: [
        { role: "user", content: "hi" },
        {
          role: "assistant",
          content: "done",
          activity: [{ id: "c1", name: "search_pages", status: "ok" as const }],
        },
      ],
    });
    expect(textOf(html)).toContain("Used 1 tool call");
    expect(html).toContain("is-assistant");
    expect(html).toContain("is-user");
  });

  it("puts the user's words in a bubble at the end and a reply bare at the start", async () => {
    const page = document.createElement("div");
    page.innerHTML = await render({
      messages: [
        { role: "user", content: "hi" },
        { role: "assistant", content: "done" },
      ],
    });
    const turns = [...page.querySelectorAll<HTMLElement>('[data-slot="message"]')].map((turn) => {
      const bubble = turn.querySelector<HTMLElement>('[data-slot="bubble"]');
      return [bubble?.textContent, turn.dataset.align, bubble?.dataset.variant];
    });
    expect(turns).toEqual([
      ["hi", "end", "muted"],
      ["done", "start", "ghost"],
    ]);
  });
});
