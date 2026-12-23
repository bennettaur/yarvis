import { afterAll, afterEach, beforeEach, describe, expect, it } from "bun:test";
import type { IssueSummary } from "../../lib/issues/types";
import type {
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
let fileAnswers: (() => Promise<{ issue: IssueSummary; linkError: string | null }>)[];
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
      return answer ? answer() : { issue, linkError: null };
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
    fileAnswers = [async () => ({ issue, linkError: "couldn't link" })];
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
