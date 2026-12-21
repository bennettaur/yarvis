import { parsePrLink } from "../prLink";
import { parseRepoRemote, type Repo } from "../repos";
import type { PrRef } from "./types";

/**
 * Turns whatever the user has on their clipboard into a {@link PrRef}. PRs get
 * shared in chat as a link or as "repo #123", so the jump-to-PR box accepts both
 * rather than making the user hunt through a list for something they can already
 * name.
 *
 * Recognized forms:
 * - `https://github.com/owner/repo/pull/123` (any trailing path, query or hash)
 * - an Azure DevOps PR link, on `dev.azure.com` or `{org}.visualstudio.com`
 * - `owner/repo#123`, `owner/repo 123`, `owner/repo/123`
 * - `repo#123` / `repo 123`, resolved against the registered repos
 *
 * A bare number is deliberately not accepted: there is no repo to attach it to.
 * A shorthand names an Azure DevOps PR only through a registered Azure repo
 * (`project/repo#123` or `repo#123`), since no shorthand carries the Azure org.
 */

/**
 * A registered repo's identity, enough to resolve a shorthand. On Azure DevOps
 * `owner` is the project and `azureOrg` is set; on GitHub it is unset.
 */
export interface KnownRepo {
  owner: string;
  repo: string;
  azureOrg?: string;
}

/**
 * A registered repo as the locator matches it. Its clone URL decides the
 * provider, as for the workspace PR badge: the stored owner of an Azure repo
 * is read off the URL's path as if it were GitHub's (`_git` for an HTTPS
 * remote), so it can't address an Azure PR.
 */
export function knownRepo(repo: Pick<Repo, "owner" | "repo" | "cloneUrl">): KnownRepo {
  const remote = parseRepoRemote(repo.cloneUrl);
  if (remote?.provider === "azure") {
    return { owner: remote.project, repo: remote.repo, azureOrg: remote.org };
  }
  return { owner: repo.owner, repo: repo.repo };
}

// Same character classes the server's route validation enforces, so a locator
// can't produce a ref the API would reject.
const OWNER = "[A-Za-z0-9][A-Za-z0-9-]{0,38}";
const REPO = "[A-Za-z0-9._-]{1,100}";

const GITHUB_URL = new RegExp(
  `^(?:https?://)?(?:www\\.)?github\\.com/(${OWNER})/(${REPO})/pull/(\\d+)`,
  "i",
);
const OWNER_REPO_NUMBER = new RegExp(`^(${OWNER})/(${REPO})(?:/|#|\\s+)#?(\\d+)$`);
const REPO_NUMBER = new RegExp(`^(${REPO})(?:#|\\s+)#?(\\d+)$`);

function githubRef(owner: string, repo: string, number: string | number): PrRef {
  return { provider: "github", owner, repo, number: Number(number) };
}

function knownRepoRef(known: KnownRepo, number: string): PrRef {
  return known.azureOrg
    ? {
        provider: "azure",
        org: known.azureOrg,
        project: known.owner,
        repo: known.repo,
        prId: Number(number),
      }
    : githubRef(known.owner, known.repo, number);
}

const sameName = (a: string, b: string) => a.toLowerCase() === b.toLowerCase();

/**
 * Resolves one locator input to the PRs it could mean. Empty means nothing was
 * recognized; more than one means a bare repo name matched several registered
 * owners, and the caller should make the user choose.
 *
 * `knownRepos` matters for the shorthands: a bare repo name needs its owner,
 * and `owner/repo` names an Azure DevOps PR when it matches a registered Azure
 * repo's project and name. Links carry everything they need.
 */
export function resolvePrLocator(input: string, knownRepos: KnownRepo[] = []): PrRef[] {
  const trimmed = input.trim();
  if (!trimmed) return [];

  const url = trimmed.match(GITHUB_URL);
  if (url) return [githubRef(url[1]!, url[2]!, url[3]!)];

  // Links copied from an address bar carry a scheme, but one typed by hand may
  // not. GitHub links already matched above, so this only picks up Azure ones.
  const link = parsePrLink(/^https?:\/\//i.test(trimmed) ? trimmed : `https://${trimmed}`);
  if (link?.ref.provider === "azure") return [link.ref];

  const qualified = trimmed.match(OWNER_REPO_NUMBER);
  if (qualified) {
    const [owner, repo, number] = [qualified[1]!, qualified[2]!, qualified[3]!];
    // owner/repo means GitHub, registered or not, unless it matches a
    // registered Azure repo's project/repo. If a GitHub repo is registered
    // under the same name too, both are offered and the user picks.
    const registered = knownRepos.filter((r) => sameName(r.owner, owner) && sameName(r.repo, repo));
    if (registered.some((r) => r.azureOrg)) return registered.map((r) => knownRepoRef(r, number));
    return [githubRef(owner, repo, number)];
  }

  const bare = trimmed.match(REPO_NUMBER);
  if (bare) {
    const [name, number] = [bare[1]!, bare[2]!];
    return knownRepos.filter((r) => sameName(r.repo, name)).map((r) => knownRepoRef(r, number));
  }

  return [];
}
