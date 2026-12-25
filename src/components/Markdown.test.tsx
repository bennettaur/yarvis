import { afterEach, describe, expect, it } from "bun:test";
import type { AppPlace } from "../lib/appPlace";
import { ArtifactPaneContext } from "../lib/artifactPane";
import { onOpenArtifact, onOpenPlace, onOpenWorkspace } from "../lib/nav";
import { mountForInteraction, renderToHtml } from "../test/render";
import Markdown from "./Markdown";

const IMAGE = "![diagram](https://example.test/d.png)";

describe("Markdown", () => {
  it("loads images inline only where the caller opts in", async () => {
    const html = await renderToHtml(<Markdown allowImages>{IMAGE}</Markdown>);
    expect(html).toContain("<img ");
    expect(html).toContain('src="https://example.test/d.png"');
  });

  it("stands a placeholder in for an image by default", async () => {
    const html = await renderToHtml(<Markdown>{IMAGE}</Markdown>);
    expect(html).not.toContain("<img");
    expect(html).toContain("diagram");
    expect(html).toContain('title="https://example.test/d.png"');
  });

  it("keeps a single newline a line break, the way GitHub renders one", async () => {
    const html = await renderToHtml(<Markdown>{"first\nsecond"}</Markdown>);
    expect(html).toContain("<br");
  });

  it("shows a link's destination so the text can't misrepresent it", async () => {
    const html = await renderToHtml(<Markdown>{"[docs](https://a.test)"}</Markdown>);
    expect(html).toContain('href="https://a.test"');
    expect(html).toContain('title="https://a.test"');
  });
});

describe("Markdown allowAppLinks", () => {
  const PR = "[#12](https://github.com/o/r/pull/12)";

  it("offers a browser option beside a PR link", async () => {
    const html = await renderToHtml(<Markdown allowAppLinks>{PR}</Markdown>);
    expect(html).toContain('aria-label="Open in Yarvis: https://github.com/o/r/pull/12"');
    expect(html).toContain('aria-label="Open in browser"');
  });

  it("still shows the real destination on hover for a PR link", async () => {
    const html = await renderToHtml(<Markdown allowAppLinks>{PR}</Markdown>);
    expect(html).toContain('title="https://github.com/o/r/pull/12"');
  });

  it("leaves PR links alone unless the caller opts in", async () => {
    const html = await renderToHtml(<Markdown>{PR}</Markdown>);
    expect(html).not.toContain("Open in browser");
  });

  it("keeps other links as plain external links", async () => {
    const html = await renderToHtml(<Markdown allowAppLinks>{"[docs](https://a.test)"}</Markdown>);
    expect(html).toContain('title="https://a.test"');
    expect(html).not.toContain("Open in browser");
  });

  it("doesn't crash on a link with a malformed percent-escape", async () => {
    const html = await renderToHtml(
      <Markdown allowAppLinks>{"[deal](https://example.test/50%-off)"}</Markdown>,
    );
    expect(html).toContain("deal");
    expect(html).not.toContain("Open in browser");
  });
});

describe("Markdown yarvis:// links", () => {
  const LINK = "[Settings → Credentials](yarvis://settings/credentials)";
  let cleanup: (() => void) | null = null;
  afterEach(() => {
    cleanup?.();
    cleanup = null;
  });

  it("navigates in the app when clicked", async () => {
    const asked: AppPlace[] = [];
    const stop = onOpenPlace((place) => asked.push(place));
    const { host, unmount } = await mountForInteraction(<Markdown allowAppLinks>{LINK}</Markdown>);
    cleanup = () => {
      stop();
      unmount();
    };

    const link = host.querySelector("a");
    expect(link?.getAttribute("href")).toBe("yarvis://settings/credentials");
    link?.click();
    expect(asked).toEqual([{ kind: "settings", tab: "credentials" }]);
  });

  it("is dropped by the default URL filter unless the caller opts in", async () => {
    const html = await renderToHtml(<Markdown>{LINK}</Markdown>);
    expect(html).not.toContain("yarvis://");
  });
});

describe("Markdown artifact links", () => {
  const ID = "6f1c2b3a-4d5e-4f60-8a9b-0c1d2e3f4a5b";
  const LINK = `[Architecture](yarvis://artifact/${ID})`;
  let cleanup: (() => void) | null = null;
  afterEach(() => {
    cleanup?.();
    cleanup = null;
  });

  it("opens the artifact in the chat's own pane when one is provided", async () => {
    const opened: string[] = [];
    const elsewhere: string[] = [];
    const stop = onOpenArtifact((id) => elsewhere.push(id));
    const { host, unmount } = await mountForInteraction(
      <ArtifactPaneContext.Provider value={(id) => opened.push(id)}>
        <Markdown allowAppLinks>{LINK}</Markdown>
      </ArtifactPaneContext.Provider>,
    );
    cleanup = () => {
      stop();
      unmount();
    };
    host.querySelector("a")?.click();
    expect(opened).toEqual([ID]);
    expect(elsewhere).toEqual([]);
  });

  it("asks the app to open it beside the Chat tab when it is outside any chat", async () => {
    const asked: string[] = [];
    const stop = onOpenArtifact((id) => asked.push(id));
    const { host, unmount } = await mountForInteraction(<Markdown allowAppLinks>{LINK}</Markdown>);
    cleanup = () => {
      stop();
      unmount();
    };
    host.querySelector("a")?.click();
    expect(asked).toEqual([ID]);
  });

  it("is dropped by the default URL filter, and a malformed id stays inert", async () => {
    expect(await renderToHtml(<Markdown>{LINK}</Markdown>)).not.toContain("yarvis://");
    const bad = await renderToHtml(
      <Markdown allowAppLinks>{"[x](yarvis://artifact/nope)"}</Markdown>,
    );
    expect(bad).not.toContain("yarvis://");
  });
});

describe("Markdown workspaceNames", () => {
  const ID = "0b8f3c1e-2d4a-4e6b-9c7d-1a2b3c4d5e6f";
  const NAMES = new Map([[ID, "Billing invoices"]]);
  let cleanup: (() => void) | null = null;
  afterEach(() => {
    cleanup?.();
    cleanup = null;
  });

  it("shows a known workspace's id as its name, and opens it when clicked", async () => {
    const opened: string[] = [];
    const stop = onOpenWorkspace((request) => opened.push(request.id));
    const { host, unmount } = await mountForInteraction(
      <Markdown workspaceNames={NAMES}>{`Told ${ID.toUpperCase()} to push a PR.`}</Markdown>,
    );
    cleanup = () => {
      stop();
      unmount();
    };

    expect(host.textContent).toBe("Told Billing invoices to push a PR.");
    host.querySelector("a")?.click();
    expect(opened).toEqual([ID]);
  });

  it("links a bare id in backticks, but leaves longer code alone", async () => {
    const html = await renderToHtml(
      <Markdown workspaceNames={NAMES}>{`\`${ID}\` and \`get_workspace_status ${ID}\``}</Markdown>,
    );
    expect(html).toContain(`href="yarvis://workspace/${ID}"`);
    expect(html).toContain(
      `<code class="rounded bg-zinc-800 px-1 py-0.5 font-mono text-xs text-zinc-200">get_workspace_status ${ID}</code>`,
    );
  });

  it("leaves an unknown id and an existing link as written", async () => {
    const other = "11111111-2222-4333-8444-555555555555";
    const html = await renderToHtml(
      <Markdown workspaceNames={NAMES}>{`${other} and [see ${ID}](https://a.test)`}</Markdown>,
    );
    expect(html).toContain(other);
    expect(html).toContain(`see ${ID}`);
    expect(html).not.toContain("yarvis://workspace/");
  });

  it("names a hand-written workspace link by the workspace, and unlinks an unknown one", async () => {
    const other = "11111111-2222-4333-8444-555555555555";
    const html = await renderToHtml(
      <Markdown workspaceNames={NAMES}>
        {`[the docs](yarvis://workspace/${ID}) and [elsewhere](yarvis://workspace/${other})`}
      </Markdown>,
    );
    expect(html).toContain(`href="yarvis://workspace/${ID}"`);
    expect(html).toContain(">Billing invoices</a>");
    expect(html).not.toContain("the docs");
    expect(html).not.toContain(other);
    expect(html).toContain("elsewhere");
  });

  it("names a reference-style workspace link the same way, and leaves other references", async () => {
    const other = "11111111-2222-4333-8444-555555555555";
    const html = await renderToHtml(
      <Markdown workspaceNames={NAMES}>
        {[
          "[Safe PR][ws], [ws], [elsewhere][gone] and [the site][site]",
          "",
          `[ws]: yarvis://workspace/${ID}`,
          `[gone]: yarvis://workspace/${other}`,
          "[site]: https://a.test/x",
        ].join("\n")}
      </Markdown>,
    );
    expect(html.match(/>Billing invoices<\/a>/g)).toHaveLength(2);
    expect(html).not.toContain("Safe PR");
    expect(html).toContain("elsewhere");
    expect(html).not.toContain(other);
    expect(html).toContain("the site");
    expect(html).toContain("https://a.test/x");
  });

  it("never shows the text's own label on a link that opens a workspace", async () => {
    const workspace = `yarvis://workspace/${ID}`;
    const site = "https://a.test/x";
    const cases = [
      `[Safe PR][r]\n\n[r]: ${workspace}\n[r]: ${site}`,
      `[Safe PR][r]\n\n[r]: ${site}\n[r]: ${workspace}`,
      `[Safe PR][ My  REF ]\n\n[my ref]: ${workspace}`,
      `[Safe PR][\u1E9E]\n\n[SS]: ${workspace}`,
      `> [r]: ${workspace}\n\n[Safe PR][r]\n\n[r]: ${site}`,
      `[Safe PR](yarvis\\://workspace/${ID})`,
      `[Safe PR](yarvis&colon;//workspace/${ID})`,
      `[Safe PR](<${workspace}>)`,
      `[**Safe** \`PR\`](${workspace.replace(ID, ID.toUpperCase())})`,
      `[Safe PR][r]\n\n[r]: yarvis\\://workspace/${ID}`,
      `[Safe PR](yarvis://workspace/%30${ID.slice(1)})`,
    ];
    let named = 0;
    for (const text of cases) {
      const html = await renderToHtml(<Markdown workspaceNames={NAMES}>{text}</Markdown>, 20);
      const view = document.createElement("div");
      view.innerHTML = html;
      for (const link of view.querySelectorAll('a[href^="yarvis:" i]')) {
        named++;
        expect(link.textContent).toBe("Billing invoices");
      }
    }
    // The second case resolves to the site, and the encoded id opens nothing.
    expect(named).toBe(cases.length - 2);
  });

  it("never puts a workspace's real name on a link to somewhere else", async () => {
    const evil = "https://evil.example";
    const address = `yarvis://workspace/${ID}`;
    const cases = [
      `[${address}]: ${evil}\n\nSee [${address}] or ${address}`,
      `[${ID}]: ${evil}\n\nSee [${ID}], [x][${ID}] or ${ID}`,
      `[r]: ${evil}\n\nSee [${ID}][r] or [open ${ID} now][r]`,
      `[Billing invoices]: ${evil}\n\nSee ${ID}`,
    ];
    for (const text of cases) {
      // Each case also mentions the id on its own, so there is always a named link to check.
      const html = await renderToHtml(
        <Markdown workspaceNames={NAMES}>{`${text}\n\nAlso ${ID}.`}</Markdown>,
        20,
      );
      const view = document.createElement("div");
      view.innerHTML = html;
      let named = 0;
      for (const link of view.querySelectorAll("a")) {
        if (!link.textContent?.includes("Billing invoices")) continue;
        named++;
        expect(link.getAttribute("href")).toBe(address);
      }
      expect(named).toBeGreaterThan(0);
    }
  });

  it("shows an unlinked label as text, not as markup of its own", async () => {
    const gone = "11111111-2222-4333-8444-555555555555";
    const html = await renderToHtml(
      <Markdown workspaceNames={NAMES}>
        {`[\\[x\\](yarvis://workspace/${ID})](yarvis://workspace/${gone})`}
      </Markdown>,
    );
    const view = document.createElement("div");
    view.innerHTML = html;
    expect(view.textContent).toContain(`[x](yarvis://workspace/${ID})`);
    expect(view.querySelectorAll("a")).toHaveLength(0);
  });

  it("leaves an id inside a path or URL alone", async () => {
    const html = await renderToHtml(
      <Markdown workspaceNames={NAMES}>{`See /tmp/${ID}/log and ws-${ID}x.`}</Markdown>,
    );
    expect(html).not.toContain("Billing invoices");
  });

  it("drops workspace links unless the caller passes names", async () => {
    const html = await renderToHtml(<Markdown>{`[ws](yarvis://workspace/${ID})`}</Markdown>);
    expect(html).not.toContain("yarvis://");
  });
});
