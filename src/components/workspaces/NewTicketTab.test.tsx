import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import type { IssueSummary } from "../../lib/issues/types";
import type {
  FiledTicket,
  FileTicketInput,
  LinkIssueInput,
  TicketTarget,
  WorkspaceDetail,
} from "../../lib/workspaces";
import { mountForInteraction, typeInto, waitFor } from "../../test/render";
import { resetWorkspacesApi, stubWorkspacesApi } from "../../test/workspacesApi";
import LinkWorkModal from "./LinkWorkModal";
import { visibilityWarning } from "./NewTicketTab";

const github: TicketTarget = {
  workspaceRepoId: "wr-1",
  repoName: "api",
  provider: "github",
  destination: "acme/api",
  private: false,
  types: [],
  defaultType: null,
  problem: null,
  branchOnly: false,
};
const jira: TicketTarget = {
  ...github,
  workspaceRepoId: "wr-2",
  repoName: "web",
  provider: "jira",
  destination: "PROJ",
  private: null,
  types: ["Bug", "Task"],
  defaultType: "Task",
};
const issue = {
  provider: "github",
  sourceKey: "acme/api",
  externalId: "12",
  displayId: "#12",
  title: "Fix login",
  url: "https://github.com/acme/api/issues/12",
} as IssueSummary;
const detail = {
  id: "ws-1",
  name: "Workspace",
  repos: [],
  tasks: [],
  issues: [],
} as unknown as WorkspaceDetail;

let targets: TicketTarget[];
let filings: FileTicketInput[];
let links: LinkIssueInput[];
let fileAnswers: (() => Promise<FiledTicket>)[];
let closed: boolean;
let unmount = () => {};

beforeEach(() => {
  targets = [github];
  filings = [];
  links = [];
  fileAnswers = [];
  closed = false;
  stubWorkspacesApi({
    workspaceTicketTargets: async () => targets,
    draftWorkspaceTicket: async () => ({ title: "Fix login", body: "It times out." }),
    fileWorkspaceTicket: async (_id, input) => {
      filings.push(input);
      const answer = fileAnswers.shift();
      return answer ? answer() : { issue, linkError: null, changesNotFiled: false };
    },
    linkWorkspaceIssue: async (_id, input) => {
      links.push(input);
      return {} as never;
    },
  });
});
afterEach(() => unmount());
afterAll(resetWorkspacesApi);

async function openTab() {
  const mounted = await mountForInteraction(
    <LinkWorkModal
      detail={detail}
      onClose={() => {
        closed = true;
      }}
      onLinked={async () => {}}
    />,
    0,
  );
  unmount = mounted.unmount;
  const { host } = mounted;
  const button = (text: string) =>
    [...host.querySelectorAll("button")].find((b) => b.textContent === text);
  const press = async (text: string) => {
    await waitFor(() => button(text)?.disabled === false, `an enabled ${text} button`);
    button(text)?.click();
  };
  const titleField = () => host.querySelector<HTMLInputElement>('input[placeholder="Short title"]');
  await press("New ticket");
  await waitFor(() => titleField() !== null, "the form");
  return { host, button, press, titleField };
}

async function drafted() {
  const tab = await openTab();
  await tab.press("Draft ticket");
  await waitFor(() => tab.titleField()?.value === "Fix login", "the draft");
  return tab;
}

describe("NewTicketTab", () => {
  it("files the edited draft only when the button is pressed", async () => {
    const { host, press, titleField } = await drafted();
    expect(filings).toEqual([]);
    expect(host.textContent).toContain("acme/api is public");
    typeInto(titleField() as HTMLInputElement, "Fix login timeout");
    await press("File ticket");
    await waitFor(() => closed, "the dialog to close");
    expect(filings).toHaveLength(1);
    expect(filings[0]).toMatchObject({
      workspaceRepoId: "wr-1",
      provider: "github",
      destination: "acme/api",
      issueType: null,
      title: "Fix login timeout",
      body: "It times out.",
    });
  });

  it("links the filed ticket on retry instead of filing again", async () => {
    fileAnswers = [async () => ({ issue, linkError: "couldn't link", changesNotFiled: false })];
    const { host, press } = await drafted();
    await press("File ticket");
    await waitFor(() => (host.textContent ?? "").includes("Filed #12"), "the filed ticket");
    // Looking at another tab must not bring the form back.
    await press("JIRA");
    await press("New ticket");
    await press("Try linking again");
    await waitFor(() => closed, "the dialog to close");
    expect(filings).toHaveLength(1);
    expect(links).toEqual([
      {
        provider: "github",
        sourceKey: "acme/api",
        externalId: "12",
        title: "Fix login",
        url: issue.url,
      },
    ]);
  });

  it("sends the same request id when filing is tried again", async () => {
    fileAnswers = [
      async () => {
        throw new Error("connection lost");
      },
    ];
    const { host, press } = await drafted();
    await press("File ticket");
    await waitFor(() => (host.textContent ?? "").includes("connection lost"), "the error");
    await press("File ticket");
    await waitFor(() => closed, "the dialog to close");
    expect(filings).toHaveLength(2);
    expect(filings[1].requestId).toBe(filings[0].requestId);
  });

  it("can't be left while the ticket is being filed", async () => {
    let answer = (_: FiledTicket) => {};
    fileAnswers = [
      () =>
        new Promise((resolve) => {
          answer = resolve;
        }),
    ];
    const { host, button, press } = await drafted();
    await press("File ticket");
    await waitFor(() => filings.length === 1, "the request");
    const close = host.querySelector<HTMLButtonElement>('button[aria-label="Close"]');
    await waitFor(() => close?.disabled === true, "the close button to be off");
    expect(button("Tasks")?.disabled).toBe(true);
    answer({ issue, linkError: null, changesNotFiled: false });
    await waitFor(() => closed, "the dialog to close");
  });

  it("says so when an earlier try filed the ticket without the latest edits", async () => {
    fileAnswers = [async () => ({ issue, linkError: null, changesNotFiled: true })];
    const { host, press } = await drafted();
    await press("File ticket");
    await waitFor(
      () => (host.textContent ?? "").includes("your latest changes aren’t in it"),
      "the notice",
    );
    expect(closed).toBe(false);
    await press("Done");
    await waitFor(() => closed, "the dialog to close");
    expect(links).toEqual([]);
  });

  it("shows the new destination and keeps the draft when the repo's setting changed", async () => {
    fileAnswers = [
      async () => {
        targets = [{ ...jira, workspaceRepoId: "wr-1" }];
        throw new Error("tickets now go to PROJ");
      },
    ];
    const { host, press, titleField } = await drafted();
    await press("File ticket");
    await waitFor(() => (host.textContent ?? "").includes("web → PROJ"), "the new destination");
    expect(host.textContent).toContain("tickets now go to PROJ");
    expect(titleField()?.value).toBe("Fix login");
    await press("File ticket");
    await waitFor(() => closed, "the dialog to close");
    expect(filings[1]).toMatchObject({ provider: "jira", destination: "PROJ", issueType: "Task" });
  });

  it("says what the draft is written from, which is less with several repos", async () => {
    const one = await openTab();
    expect(one.host.textContent).toContain("brief, commits, changed files and session");
    targets = [github, jira].map((t) => ({ ...t, branchOnly: true }));
    const several = await openTab();
    expect(several.host.textContent).toContain(
      "uses only the chosen repo’s commits and changed files",
    );
    expect(several.host.textContent).not.toContain("brief");
  });

  it("files in the tracker of the repo picked", async () => {
    targets = [github, jira];
    const { host, press } = await drafted();
    const repo = host.querySelector("select") as HTMLSelectElement;
    repo.value = "wr-2";
    repo.dispatchEvent(new Event("change", { bubbles: true }));
    await waitFor(() => host.querySelectorAll("select").length === 2, "the type picker");
    await press("File ticket");
    await waitFor(() => closed, "the dialog to close");
    expect(filings[0]).toMatchObject({
      workspaceRepoId: "wr-2",
      provider: "jira",
      destination: "PROJ",
      issueType: "Task",
    });
  });

  it("offers the tracker's types and won't file where nothing is set up", async () => {
    targets = [{ ...jira, problem: "Set up JIRA under Settings → Credentials." }];
    const { host, button, titleField } = await openTab();
    typeInto(titleField() as HTMLInputElement, "Fix login");
    await waitFor(() => titleField()?.value === "Fix login", "the title");
    const typeOptions = [...host.querySelectorAll("select")][1];
    expect(typeOptions.value).toBe("Task");
    expect(host.textContent).toContain("Set up JIRA");
    expect(button("File ticket")?.disabled).toBe(true);
  });
});

describe("visibilityWarning", () => {
  it("warns for a public repo and one it couldn't check, not a private one or another tracker", () => {
    expect(visibilityWarning(github)).toContain("is public");
    expect(visibilityWarning({ ...github, private: null })).toContain("Couldn’t check");
    expect(visibilityWarning({ ...github, private: true })).toBeNull();
    expect(visibilityWarning(jira)).toBeNull();
  });
});
