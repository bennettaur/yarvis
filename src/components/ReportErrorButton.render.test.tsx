import { afterAll, afterEach, describe, expect, it } from "bun:test";
import { createElement } from "react";
import { mountForInteraction, waitFor } from "../test/render";
import { resetSidecarApi, stubSidecarApi } from "../test/sidecarApi";

const githubToken = `ghp_${"b2".repeat(18)}`;
const sent: { path: string; method: string; body: Record<string, unknown> | null }[] = [];
let logsFail = false;

stubSidecarApi({
  sidecarFetch: async (path: string, init: RequestInit = {}) => {
    sent.push({
      path,
      method: init.method ?? "GET",
      body: init.body ? JSON.parse(String(init.body)) : null,
    });
    if (path.startsWith("/api/logs")) {
      if (logsFail)
        return new Response(JSON.stringify({ error: "log tail unavailable" }), { status: 500 });
      return new Response(
        JSON.stringify({
          entries: [
            {
              seq: 1,
              at: "2026-12-18T10:00:00Z",
              level: "error",
              scope: "chat",
              message: `provider failed using ${githubToken}`,
            },
          ],
          scopes: ["chat"],
        }),
      );
    }
    return new Response(
      JSON.stringify({ externalId: "901", displayId: "#901", title: "Error report" }),
      { status: 201 },
    );
  },
});

const { default: ReportErrorButton } = await import("./ReportErrorButton");

let unmount = () => {};
afterEach(() => {
  unmount();
  sent.length = 0;
  logsFail = false;
});
afterAll(resetSidecarApi);

const button = (host: HTMLElement, label: string) =>
  Array.from(host.querySelectorAll("button")).find((b) => b.textContent === label);

async function openReport() {
  const mounted = await mountForInteraction(
    createElement(ReportErrorButton, {
      error: { message: "Provider returned 500", detail: "stack here" },
      view: "Chat",
    }),
  );
  unmount = mounted.unmount;
  button(mounted.host, "Report this error")?.click();
  await waitFor(() => mounted.host.querySelector("textarea") !== null, "the report dialog");
  return mounted.host;
}

describe("ReportErrorButton", () => {
  it("opens the dialog prefilled with the error and the redacted server log", async () => {
    const host = await openReport();
    const title = host.querySelector("input")?.value ?? "";
    const body = host.querySelector("textarea")?.value ?? "";
    expect(title).toBe("Error report: Provider returned 500");
    expect(body).toContain("**View:** Chat");
    expect(body).toContain("stack here");
    expect(body).toContain("ERROR [chat] provider failed using [redacted]");
    expect(body).not.toContain(githubToken);
    expect(host.querySelector("option")?.textContent).toBe("bennettaur/yarvis");
  });

  it("files nothing until the user presses Create", async () => {
    const host = await openReport();
    expect(sent.some((s) => s.method === "POST")).toBe(false);
    button(host, "Create")?.click();
    await waitFor(() => host.textContent?.includes("Reported as #901") ?? false, "the filed note");
    // Filed once; the button goes so a second press can't file a duplicate.
    expect(button(host, "Report this error")).toBeUndefined();
    const post = sent.find((s) => s.method === "POST");
    expect(post?.path).toBe("/api/issues/github/create/bennettaur/yarvis");
    expect(String(post?.body?.body)).toContain("Provider returned 500");
  });

  it("still opens the report when the server log can't be read", async () => {
    logsFail = true;
    const host = await openReport();
    const body = host.querySelector("textarea")?.value ?? "";
    expect(body).toContain("Couldn't read the server log");
    expect(body).toContain("Provider returned 500");
  });

  it("files nothing when the dialog is cancelled", async () => {
    const host = await openReport();
    button(host, "Cancel")?.click();
    await waitFor(() => host.querySelector("textarea") === null, "the dialog to close");
    expect(sent.some((s) => s.method === "POST")).toBe(false);
  });
});
