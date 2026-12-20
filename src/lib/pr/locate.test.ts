import { describe, expect, it } from "bun:test";
import { knownRepo, resolvePrLocator } from "./locate";
import type { PrRef } from "./types";

const REPOS = [
  { owner: "acme", repo: "widgets" },
  { owner: "personal", repo: "widgets" },
  { owner: "acme", repo: "gadgets" },
];

describe("resolvePrLocator", () => {
  it("reads a PR link, ignoring trailing path, query and hash", () => {
    for (const input of [
      "https://github.com/acme/widgets/pull/42",
      "https://github.com/acme/widgets/pull/42/files",
      "https://github.com/acme/widgets/pull/42#discussion_r1",
      "https://github.com/acme/widgets/pull/42?w=1",
      "github.com/acme/widgets/pull/42",
    ]) {
      expect(resolvePrLocator(input)).toEqual([
        { provider: "github", owner: "acme", repo: "widgets", number: 42 },
      ]);
    }
  });

  it("reads the owner-qualified shorthands", () => {
    const expected: PrRef[] = [{ provider: "github", owner: "acme", repo: "widgets", number: 42 }];
    expect(resolvePrLocator("acme/widgets#42")).toEqual(expected);
    expect(resolvePrLocator("acme/widgets 42")).toEqual(expected);
    expect(resolvePrLocator("acme/widgets #42")).toEqual(expected);
    expect(resolvePrLocator("acme/widgets/42")).toEqual(expected);
    expect(resolvePrLocator("  acme/widgets#42  ")).toEqual(expected);
  });

  it("resolves a bare repo name against the registered repos", () => {
    expect(resolvePrLocator("gadgets#7", REPOS)).toEqual([
      { provider: "github", owner: "acme", repo: "gadgets", number: 7 },
    ]);
  });

  it("returns every owner when a bare repo name is ambiguous", () => {
    expect(resolvePrLocator("widgets#7", REPOS)).toEqual([
      { provider: "github", owner: "acme", repo: "widgets", number: 7 },
      { provider: "github", owner: "personal", repo: "widgets", number: 7 },
    ]);
  });

  it("matches a bare repo name case-insensitively", () => {
    expect(resolvePrLocator("GADGETS#7", REPOS)).toEqual([
      { provider: "github", owner: "acme", repo: "gadgets", number: 7 },
    ]);
  });

  it("rejects input with no repo to attach a number to", () => {
    expect(resolvePrLocator("")).toEqual([]);
    expect(resolvePrLocator("42")).toEqual([]);
    expect(resolvePrLocator("#42")).toEqual([]);
    // An unregistered repo name has no owner to resolve to.
    expect(resolvePrLocator("unknown#42", REPOS)).toEqual([]);
  });

  it("reads an Azure DevOps PR link on either host", () => {
    const expected: PrRef[] = [
      { provider: "azure", org: "acme", project: "Shop App", repo: "web", prId: 42 },
    ];
    for (const input of [
      "https://dev.azure.com/acme/Shop%20App/_git/web/pullrequest/42",
      "https://dev.azure.com/acme/Shop%20App/_git/web/pullrequest/42?_a=files",
      "dev.azure.com/acme/Shop%20App/_git/web/pullrequest/42",
      "https://acme.visualstudio.com/Shop%20App/_git/web/pullrequest/42",
    ]) {
      expect(resolvePrLocator(input)).toEqual(expected);
    }
  });

  describe("with a registered Azure DevOps repo", () => {
    const shop = knownRepo({
      owner: "_git",
      repo: "web",
      cloneUrl: "https://dev.azure.com/acme/Shop/_git/web",
    });
    const azure: PrRef = { provider: "azure", org: "acme", project: "Shop", repo: "web", prId: 7 };

    it("reads the repo's provider from its clone URL, not its stored owner", () => {
      expect(shop).toEqual({ owner: "Shop", repo: "web", azureOrg: "acme" });
      expect(
        knownRepo({ owner: "acme", repo: "widgets", cloneUrl: "git@github.com:acme/widgets.git" }),
      ).toEqual({ owner: "acme", repo: "widgets" });
    });

    it("resolves a bare repo name to an Azure PR", () => {
      expect(resolvePrLocator("web#7", [...REPOS, shop])).toEqual([azure]);
      expect(resolvePrLocator("web#7", [{ owner: "acme", repo: "web" }, shop])).toEqual([
        { provider: "github", owner: "acme", repo: "web", number: 7 },
        azure,
      ]);
    });

    it("resolves project/repo to an Azure PR, case-insensitively", () => {
      expect(resolvePrLocator("shop/WEB#7", [shop])).toEqual([azure]);
    });

    it("offers both when a GitHub repo is registered under the same name", () => {
      const github = { owner: "Shop", repo: "web" };
      expect(resolvePrLocator("Shop/web#7", [github, shop])).toEqual([
        { provider: "github", owner: "Shop", repo: "web", number: 7 },
        azure,
      ]);
    });

    it("leaves an unregistered owner/repo on GitHub", () => {
      expect(resolvePrLocator("acme/widgets#7", [shop])).toEqual([
        { provider: "github", owner: "acme", repo: "widgets", number: 7 },
      ]);
    });
  });

  it("rejects links that aren't PRs", () => {
    expect(resolvePrLocator("https://github.com/acme/widgets/issues/42")).toEqual([]);
    expect(resolvePrLocator("https://example.com/acme/widgets/pull/42")).toEqual([]);
    expect(resolvePrLocator("https://dev.azure.com/acme/Shop/_git/web/commit/abc")).toEqual([]);
    expect(resolvePrLocator("http://dev.azure.com/acme/Shop/_git/web/pullrequest/42")).toEqual([]);
  });
});
