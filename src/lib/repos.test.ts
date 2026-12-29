import { describe, expect, it } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { stubServerRoutes } from "../test/serverRoutes";
import { setCodePrompter } from "./auth";
import {
  listBuiltInDecisionChecks,
  PLAYBOOK_FIELDS,
  parseRepoRemote,
  type Repo,
  repoPrRef,
  updateRepo,
} from "./repos";

describe("listBuiltInDecisionChecks", () => {
  const route = "GET /api/sidecar/api/repos/builtin-decision-checks";

  it("reads the list, or says why it couldn't", async () => {
    const list = [{ id: "a", name: "A", description: "", definition: null, paths: [] }];
    let reply = () => Response.json(list);
    const server = stubServerRoutes({ [route]: () => reply() });
    try {
      expect(await listBuiltInDecisionChecks()).toEqual(list);
      reply = () => Response.json({ error: "no" }, { status: 500 });
      await expect(listBuiltInDecisionChecks()).rejects.toMatchObject({
        message: "list built-in decision checks failed: no",
        status: 500,
      });
    } finally {
      server.restore();
    }
  });
});

describe("updateRepo", () => {
  it("asks for a code when the server wants one, then sends the whole save again", async () => {
    let fresh = false;
    const server = stubServerRoutes({
      "PATCH /api/sidecar/api/repos/r1": () =>
        fresh
          ? Response.json({ id: "r1" })
          : Response.json({ error: "reauth_required" }, { status: 403 }),
      "POST /api/auth/reverify": () => {
        fresh = true;
        return Response.json({ verifiedAt: 1 });
      },
    });
    const removePrompter = setCodePrompter(async () => "123456");
    try {
      const patch = { name: "renamed", requireSignedApproval: false };
      expect(await updateRepo("r1", patch)).toMatchObject({ id: "r1" });
      expect(server.calls).toEqual([
        { route: "PATCH /api/sidecar/api/repos/r1", body: patch },
        { route: "POST /api/auth/reverify", body: { code: "123456" } },
        { route: "PATCH /api/sidecar/api/repos/r1", body: patch },
      ]);
    } finally {
      removePrompter();
      server.restore();
    }
  });

  it("sends nothing more when the user cancels the code", async () => {
    const server = stubServerRoutes({
      "PATCH /api/sidecar/api/repos/r1": () =>
        Response.json({ error: "reauth_required" }, { status: 403 }),
    });
    const removePrompter = setCodePrompter(async () => null);
    try {
      const patch = { name: "renamed", requireSignedApproval: false };
      await expect(updateRepo("r1", patch)).rejects.toMatchObject({ status: 403 });
      expect(server.calls).toEqual([{ route: "PATCH /api/sidecar/api/repos/r1", body: patch }]);
    } finally {
      removePrompter();
      server.restore();
    }
  });

  it.each([
    ["the server fails", 500, 200, true],
    ["the server refuses the save", 400, 200, false],
    ["the code check fails", 403, 500, false],
  ])("says whether the save may be stored when %s", async (_, save, check, expected) => {
    const error = save === 403 ? "reauth_required" : "no";
    const server = stubServerRoutes({
      "PATCH /api/sidecar/api/repos/r1": () => Response.json({ error }, { status: save }),
      "POST /api/auth/reverify": () => Response.json({ error: "no" }, { status: check }),
    });
    const removePrompter = setCodePrompter(async () => "123456");
    let maybeStored = false;
    const saving = updateRepo("r1", { name: "renamed" }, () => {
      maybeStored = true;
    });
    try {
      await expect(saving).rejects.toThrow();
      expect(maybeStored).toBe(expected);
    } finally {
      removePrompter();
      server.restore();
    }
  });
});

describe("parseRepoRemote", () => {
  it("classifies a GitHub ssh remote", () => {
    expect(parseRepoRemote("git@github.com:acme/web.git")).toEqual({
      provider: "github",
      owner: "acme",
      repo: "web",
    });
  });

  it("classifies a modern Azure DevOps https remote", () => {
    expect(parseRepoRemote("https://dev.azure.com/myorg/MyProject/_git/web")).toEqual({
      provider: "azure",
      org: "myorg",
      project: "MyProject",
      repo: "web",
    });
  });

  it("classifies an Azure DevOps ssh remote", () => {
    expect(parseRepoRemote("git@ssh.dev.azure.com:v3/myorg/MyProject/web")).toEqual({
      provider: "azure",
      org: "myorg",
      project: "MyProject",
      repo: "web",
    });
  });

  it("decodes a percent-encoded Azure DevOps project name", () => {
    expect(parseRepoRemote("https://dev.azure.com/myorg/My%20Project/_git/web")).toEqual({
      provider: "azure",
      org: "myorg",
      project: "My Project",
      repo: "web",
    });
  });

  it("decodes a percent-encoded project in an Azure DevOps ssh remote", () => {
    expect(parseRepoRemote("git@ssh.dev.azure.com:v3/myorg/My%20Project/web")).toEqual({
      provider: "azure",
      org: "myorg",
      project: "My Project",
      repo: "web",
    });
  });

  it("keeps a segment with invalid percent-encoding as written", () => {
    expect(parseRepoRemote("https://dev.azure.com/myorg/Bad%E0%A4%A/_git/web")).toEqual({
      provider: "azure",
      org: "myorg",
      project: "Bad%E0%A4%A",
      repo: "web",
    });
  });

  it("returns null when a decoded segment would escape its path position", () => {
    expect(parseRepoRemote("https://dev.azure.com/myorg/%2e%2e/_git/web")).toBeNull();
    expect(parseRepoRemote("https://dev.azure.com/myorg/MyProject/_git/%2E%2E")).toBeNull();
    expect(parseRepoRemote("https://dev.azure.com/myorg/My%2FProject/_git/web")).toBeNull();
  });

  it("classifies a legacy visualstudio.com remote", () => {
    expect(parseRepoRemote("https://myorg.visualstudio.com/MyProject/_git/web")).toEqual({
      provider: "azure",
      org: "myorg",
      project: "MyProject",
      repo: "web",
    });
  });

  it("classifies a legacy visualstudio.com remote with a DefaultCollection segment", () => {
    expect(
      parseRepoRemote("https://myorg.visualstudio.com/DefaultCollection/MyProject/_git/web"),
    ).toEqual({ provider: "azure", org: "myorg", project: "MyProject", repo: "web" });
  });

  it("returns null for an Azure host with no _git or v3 marker", () => {
    expect(parseRepoRemote("https://dev.azure.com/myorg/MyProject")).toBeNull();
  });

  it("returns null for an unparseable url", () => {
    expect(parseRepoRemote("not-a-url")).toBeNull();
  });
});

describe("repoPrRef", () => {
  const base: Repo = {
    id: "r1",
    name: "web",
    owner: "acme",
    repo: "web",
    cloneUrl: "git@github.com:acme/web.git",
    defaultBranch: "main",
    primaryClonePath: "/tmp/acme-web",
    setupScript: null,
    runScript: null,
    pullIssues: false,
    tracker: null,
    playbooks: {},
    verificationChecks: null,
    decisionChecks: [],
    githubIdentity: "user",
    minBuilderIsolation: null,
    containerBuilds: false,
    protectedPaths: [],
    envTemplate: null,
    envPath: null,
    envTtlMinutes: null,
    requireSignedApproval: false,
    createdAt: "",
    updatedAt: "",
  };

  it("builds a GitHub ref keyed by the stored owner/repo", () => {
    expect(repoPrRef(base, 7)).toEqual({
      provider: "github",
      owner: "acme",
      repo: "web",
      number: 7,
    });
  });

  it("builds an Azure ref from the clone URL, with prId", () => {
    const azure: Repo = {
      ...base,
      cloneUrl: "https://dev.azure.com/myorg/MyProject/_git/web",
    };
    expect(repoPrRef(azure, 42)).toEqual({
      provider: "azure",
      org: "myorg",
      project: "MyProject",
      repo: "web",
      prId: 42,
    });
  });
});

describe("PLAYBOOK_FIELDS", () => {
  // The server drops a key it doesn't know, so a field missing on either side
  // loses what the user typed there without an error.
  it("shows every playbook step the server stores, in the same order", () => {
    const source = readFileSync(
      join(
        import.meta.dir,
        "../../server/crates/yarvis-server/src/features/workspaces/playbooks.rs",
      ),
      "utf8",
    );
    const list = source.match(/pub const PLAYBOOK_KEYS: \[&str; \d+\] = \[([^\]]*)\]/)?.[1] ?? "";
    const keys = [...list.matchAll(/"(\w+)"/g)].map((m) => m[1]);
    expect(keys.length).toBeGreaterThan(0);
    expect(PLAYBOOK_FIELDS.map((f): string => f.key)).toEqual(keys);
  });
});
