import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { SidecarError } from "../lib/api";
import { clipboardSafeUrl, writeClipboard } from "../lib/clipboard";
import { useOmniChatContext } from "../lib/omniChatContext";
import { addStar, removeStar } from "../lib/pr/api";
import {
  AzureViewerError,
  type AzureViewerReason,
  azCreateFilter,
  azDeleteFilter,
  azFilters,
  azSearch,
  azStars,
  azViewer,
} from "../lib/pr/azure";
import { PRS_PROBE_PREFIX, prsListPrefix } from "../lib/pr/cacheKeys";
import {
  ghCreateFilter,
  ghDeleteFilter,
  ghFilters,
  ghPrConfig,
  ghReviewing,
  ghSearch,
  ghStars,
  ghViewer,
} from "../lib/pr/github";
import { filterPrs, stepSelection } from "../lib/pr/pageNav";
import { defaultPrsPlace, type PrsTabKey, readPrsPlace, writePrsPlace } from "../lib/pr/panelState";
import { refDisplayRepo, refKey, refNumber } from "../lib/pr/ref";
import type { AzFilter, GhFilter, Provider, PrSummary, ReviewingList } from "../lib/pr/types";
import {
  combineResources,
  PROBE_FRESHNESS,
  PROVIDER_FRESHNESS,
  useCachedResource,
} from "../lib/resourceCache";
import { openInReviewWorkspace } from "../lib/reviewWorkspaces/open";
import { openExternal } from "../lib/url";
import DeleteFilterButton from "./DeleteFilterButton";
import PrDetailView from "./PrDetailView";
import MergeQueueSection from "./pr/MergeQueueSection";
import PrGroupedList, { useCollapsedRepos, visiblePrOrder } from "./pr/PrGroupedList";
import PrLocator from "./pr/PrLocator";
import PrRecentlyViewed from "./pr/PrRecentlyViewed";
import PrReviewingList, { filteredInvolvements, type ReviewingOpen } from "./pr/PrReviewingList";
import PrRowMenu from "./pr/PrRowMenu";
import { usePageKeys } from "./pr/usePageKeys";
import RefreshingIndicator from "./RefreshingIndicator";

const GH_MY = "is:open is:pr author:@me";

/** `true` when the GitHub token works, `false` when none is saved, otherwise why GitHub refused it. */
type GithubProbeResult = true | false | string;

/**
 * Whether GitHub's credentials work. A refusal is a definite answer, worth
 * caching for as long as the credentials themselves last. Anything else — a
 * server still starting up, a network blip, a rate limit — is rethrown so it
 * is not cached at all: a transient failure must not take GitHub off the toggle
 * until the probe's long TTL expires.
 */
async function probeGithub(): Promise<GithubProbeResult> {
  try {
    await ghViewer();
    return true;
  } catch (e) {
    const refusal = githubRefusal(e);
    if (!refusal || refusal.reason === "rate_limited" || refusal.reason === "upstream_error") {
      throw e;
    }
    return refusal.reason === "missing_token" ? false : refusal.error;
  }
}

/**
 * The server's `{ error, reason }` for a GitHub route that failed. Any error
 * status counts: GitHub rejecting the token comes back as a 502, so it isn't
 * mistaken for this device being signed out.
 */
function githubRefusal(e: unknown): { error: string; reason: string } | null {
  const { status, detail } = (e ?? {}) as Partial<SidecarError>;
  if (typeof status !== "number" || status < 400) return null;
  try {
    const body = JSON.parse(detail ?? "") as { error?: unknown; reason?: unknown };
    if (typeof body.error === "string" && typeof body.reason === "string") {
      return { error: body.error, reason: body.reason };
    }
  } catch {
    // Not the server's JSON; treat it as unexplained.
  }
  return null;
}

/** `true` when Azure's credentials work, otherwise the server's reason they don't. */
type AzureProbeResult = true | AzureViewerReason;

/**
 * Like {@link probe}, but a rejection keeps Azure's reason, so the panel can
 * say why Azure is missing instead of just leaving it off the toggle.
 */
async function probeAzure(): Promise<AzureProbeResult> {
  try {
    await azViewer();
    return true;
  } catch (e) {
    if (!(e instanceof AzureViewerError)) throw e;
    // A rejected token is a 502 (see `githubRefusal`), but still a definite answer.
    if ((e.status >= 400 && e.status < 500) || e.reason === "unauthorized") return e.reason;
    throw e;
  }
}

/**
 * What to tell the user when Azure DevOps is set up but its probe failed. A
 * missing token gets no notice: that is how a GitHub-only setup looks.
 */
function azureSetupMessage(probeResult: AzureProbeResult | null): string | null {
  switch (probeResult) {
    case "missing_org_url":
      return "An Azure DevOps token is saved, but no organization URL is set. Add it in Settings → Credentials.";
    case "invalid_org_url":
      return "The Azure DevOps organization URL must be an https dev.azure.com or visualstudio.com address. Fix it in Settings → Credentials.";
    case "unauthorized":
      return "Azure DevOps rejected the saved token. It may have expired, or it was made for a different organization. Update it in Settings → Credentials.";
    default:
      return null;
  }
}

/** The lists this panel shows for one provider, loaded together. */
interface ProviderLists {
  mine: PrSummary[];
  review: PrSummary[];
  ghFilters: GhFilter[];
  azFilters: AzFilter[];
}

const NO_LISTS: ProviderLists = { mine: [], review: [], ghFilters: [], azFilters: [] };

async function loadProviderLists(provider: Provider): Promise<ProviderLists> {
  if (provider === "github") {
    // The needs-review query is user-configurable (Settings → PR review), since
    // what counts as needing your attention varies by team.
    const config = await ghPrConfig();
    const [mine, review, filters] = await Promise.all([
      ghSearch(GH_MY),
      ghSearch(config.reviewQuery),
      ghFilters(),
    ]);
    return { ...NO_LISTS, mine, review, ghFilters: filters };
  }
  return {
    ...NO_LISTS,
    mine: await azSearch("mine"),
    review: await azSearch("review"),
    azFilters: await azFilters(),
  };
}

/** What Enter already does something on, so it isn't taken to open the picked row. */
const PRESSABLE = "a, button, summary, input";

const filterChipClass = (active: boolean) =>
  active ? "font-medium text-sky-400" : "hover:text-zinc-100";

/**
 * The "Reviewing" tab is GitHub-only: it needs both the user's GitHub
 * comment/review history and a per-PR view of their own reviews, neither of
 * which the Azure DevOps integration exposes.
 */
function tabsFor(provider: Provider): { key: PrsTabKey; label: string }[] {
  return [
    { key: "mine", label: "My PRs" },
    { key: "review", label: "Needs review" },
    ...(provider === "github" ? [{ key: "reviewing" as PrsTabKey, label: "Reviewing" }] : []),
    { key: "filters", label: "Filters" },
  ];
}

const PROVIDERS: { key: Provider; label: string }[] = [
  { key: "github", label: "GitHub" },
  { key: "azure", label: "Azure DevOps" },
];

export default function PrsPanel({
  requestedPr = null,
  onRequestConsumed,
  persistPlace = false,
}: {
  /** A PR another tab has asked us to open — auto-selected on mount/change. */
  requestedPr?: PrSummary | null;
  /** Called once we've consumed `requestedPr` so the parent can clear it. */
  onRequestConsumed?: () => void;
  /**
   * Restore and remember which provider/list/PR the user was on. Opt-in, and
   * only the PRs tab opts in: the place lives under one storage key, so a
   * second mount (the Omni "Pull Requests" widget) would fight the tab over it.
   */
  persistPlace?: boolean;
} = {}) {
  // Read once on mount; every later change flows back out through the effect
  // that writes the place below.
  const [restoredPlace] = useState(() => (persistPlace ? readPrsPlace() : defaultPrsPlace()));
  const [provider, setProvider] = useState<Provider>(restoredPlace.provider);
  const [activeTab, setActiveTab] = useState<PrsTabKey>(restoredPlace.tab);
  const [filterResults, setFilterResults] = useState<PrSummary[] | null>(null);
  // The saved filter whose PRs are on show, so its chip can say so and a
  // finished search can't land under a filter the user has since moved off.
  const [activeFilterId, setActiveFilterId] = useState<string | null>(null);
  const [filterLoading, setFilterLoading] = useState(false);
  const [filterError, setFilterError] = useState<string | null>(null);
  const filterRun = useRef(0);
  // The same id as `activeFilterId`, readable from callbacks that outlive a render.
  const activeFilterIdRef = useRef<string | null>(null);
  const [newGhFilter, setNewGhFilter] = useState({ name: "", query: "" });
  const [newAzFilter, setNewAzFilter] = useState<{
    name: string;
    scope: "mine" | "review";
    project: string;
  }>({ name: "", scope: "mine", project: "" });
  const [selected, setSelected] = useState<PrSummary | null>(restoredPlace.selected);
  const [listFilter, setListFilter] = useState("");
  // The row the arrow keys move and Enter opens, by `refKey`. Set to the PR
  // last opened, so Back lands on it.
  const [selectedKey, setSelectedKey] = useState<string | null>(
    restoredPlace.selected && refKey(restoredPlace.selected.ref),
  );
  const [reviewingOpen, setReviewingOpen] = useState<ReviewingOpen>({
    inProgress: true,
    complete: false,
  });
  const collapsedRepos = useCollapsedRepos();
  const [rowMenu, setRowMenu] = useState<{ pr: PrSummary; x: number; y: number } | null>(null);
  // A row's star, copy or review workspace action that failed.
  const [actionError, setActionError] = useState<string | null>(null);
  const listRoot = useRef<HTMLDivElement>(null);

  const closeRowMenu = useCallback(() => setRowMenu(null), []);

  const openPr = useCallback((pr: PrSummary) => {
    setSelectedKey(refKey(pr.ref));
    setSelected(pr);
  }, []);

  /**
   * Which providers have working credentials. Each probe is its own resource, so
   * a provider appears in the toggle the moment its own viewer call lands rather
   * than the toggle flashing both and hiding the bad one once the slowest probe
   * loses. `probeComplete` distinguishes "still checking, none confirmed yet"
   * from "checked, found nothing", so the empty state can't flash on first
   * paint.
   *
   * A probe that finds no working credentials resolves to `false` or the
   * rejection reason rather than rejecting: "this provider isn't configured" is
   * an answer worth caching, and errors are not cached. A user with only GitHub set up would otherwise
   * re-probe Azure on every remount and hold `probeComplete` — and with it the
   * lists — behind that round trip.
   */
  const ghProbe = useCachedResource(`${PRS_PROBE_PREFIX}github`, probeGithub, PROBE_FRESHNESS);
  const azProbe = useCachedResource(`${PRS_PROBE_PREFIX}azure`, probeAzure, PROBE_FRESHNESS);
  const availableProviders = useMemo(() => {
    const set = new Set<Provider>();
    if (ghProbe.data === true) set.add("github");
    if (azProbe.data === true) set.add("azure");
    return set;
  }, [ghProbe.data, azProbe.data]);
  const probeComplete = !ghProbe.loading && !azProbe.loading;
  const azureProblem = azureSetupMessage(azProbe.data);
  const githubProblem = typeof ghProbe.data === "string" ? `GitHub: ${ghProbe.data}` : null;

  // The probe already confirmed the viewer works, so the lists skip a second
  // round trip and search straight away. Credentials invalidated mid-session
  // surface as this resource's error instead.
  const listsReady = probeComplete && availableProviders.has(provider);
  const listsRes = useCachedResource(
    listsReady ? `${prsListPrefix(provider)}lists` : null,
    () => loadProviderLists(provider),
    PROVIDER_FRESHNESS,
  );
  const {
    mine,
    review,
    ghFilters: ghFilterList,
    azFilters: azFilterList,
  } = listsRes.data ?? NO_LISTS;

  const starsRes = useCachedResource(listsReady ? `${prsListPrefix(provider)}stars` : null, () =>
    provider === "github" ? ghStars() : azStars(),
  );
  const starredKeys = useMemo(
    () => new Set((starsRes.data ?? []).map((s) => refKey(s.ref))),
    [starsRes.data],
  );

  // The Reviewing list costs several GitHub round-trips (two searches plus a
  // batched lookup for PRs only the local event log knows about), so it stays
  // unkeyed until the tab is opened rather than loading beside the cheap ones.
  const reviewingRes = useCachedResource<ReviewingList>(
    activeTab === "reviewing" && provider === "github" && listsReady
      ? `${prsListPrefix("github")}reviewing`
      : null,
    ghReviewing,
    PROVIDER_FRESHNESS,
  );
  const reviewing = reviewingRes.data;

  // A probe error is left out of `error` on purpose: it says one provider is
  // unreachable, which the toggle already shows by leaving it out, and the user
  // asked to see the provider they are on rather than a report on the other.
  const { refreshing } = combineResources([ghProbe, azProbe, listsRes, starsRes, reviewingRes]);
  const { error } = combineResources([listsRes, starsRes, reviewingRes]);

  const tabs = useMemo(() => tabsFor(provider), [provider]);

  // Tell Omni Chat which PR the user is looking at (or which list), so it can
  // act on "this PR" without the user spelling out the details.
  useOmniChatContext("prs", () => {
    if (selected) {
      return {
        source: "prs",
        summary: `Reviewing PR #${refNumber(selected.ref)} "${selected.title}" in ${refDisplayRepo(selected.ref)}`,
        details: { url: selected.url, author: selected.author, draft: selected.draft },
      };
    }
    const count =
      activeTab === "mine"
        ? mine.length
        : activeTab === "review"
          ? review.length
          : activeTab === "reviewing"
            ? (reviewing?.inProgress.length ?? 0)
            : 0;
    return {
      source: "prs",
      summary: `On the PRs tab (${provider}, ${activeTab} list, ${count} shown)`,
    };
  }, [selected, activeTab, provider, mine.length, review.length, reviewing]);

  // Honor a cross-tab open request: switch the toggle to the PR's provider and
  // jump straight to the detail view. Cleared via the consumed callback so a
  // second navigation back to PRs doesn't re-select an old request.
  useEffect(() => {
    if (!requestedPr) return;
    setProvider(requestedPr.ref.provider);
    openPr(requestedPr);
    onRequestConsumed?.();
  }, [requestedPr, onRequestConsumed, openPr]);

  const clearFilter = useCallback(() => {
    filterRun.current++;
    activeFilterIdRef.current = null;
    setActiveFilterId(null);
    setFilterResults(null);
    setFilterLoading(false);
    setFilterError(null);
  }, []);

  /**
   * User-initiated provider switch. Resets the selection and filter results
   * because they belong to the old provider. Provider state changes from other
   * sources (probe auto-correct, cross-tab open) deliberately do NOT reset
   * `selected`, so e.g. `requestedPr` lands on the detail view even when the
   * background list-fetch effect re-runs after the availability probe resolves.
   */
  const selectProvider = useCallback(
    (p: Provider) => {
      setProvider(p);
      setSelected(null);
      clearFilter();
    },
    [clearFilter],
  );

  // A PR opened from the locator or the recently viewed list can belong to
  // either provider, so the toggle follows it. Only to a provider whose probe
  // passed, though: switching to one that hasn't would have the effect below
  // switch back and drop the PR.
  const openLocatedPr = useCallback(
    (pr: PrSummary) => {
      if (availableProviders.has(pr.ref.provider) && pr.ref.provider !== provider) {
        setProvider(pr.ref.provider);
        setFilterResults(null);
      }
      openPr(pr);
    },
    [availableProviders, provider, openPr],
  );

  // Once probing is done, if the user is sitting on a provider that turned out
  // not to be configured, jump them to one that is. Done in a separate effect
  // (not the probe handlers) so it sees the fully-settled set rather than
  // racing the second probe.
  useEffect(() => {
    if (!probeComplete) return;
    if (availableProviders.has(provider)) return;
    const configured = availableProviders.has("github")
      ? "github"
      : availableProviders.has("azure")
        ? "azure"
        : null;
    if (!configured) return;
    setProvider(configured);
    // Unlike the provider change itself, a selection the new provider's client
    // can't fetch has to go: a restored PR whose credentials were revoked would
    // otherwise sit on a detail view that only ever errors. A cross-tab open
    // request is unaffected — it sets the provider to the PR's own.
    setSelected((prev) => (prev && prev.ref.provider !== configured ? null : prev));
  }, [probeComplete, availableProviders, provider]);

  // A provider switch can retire the active tab (Azure has no Reviewing list).
  useEffect(() => {
    if (!tabs.some((t) => t.key === activeTab)) setActiveTab("mine");
  }, [tabs, activeTab]);

  // Remember where the user is, so leaving the PRs tab and coming back — which
  // unmounts and remounts this panel — puts them back on the same list, or the
  // same PR, instead of resetting to GitHub / "My PRs".
  useEffect(() => {
    if (!persistPlace) return;
    writePrsPlace({ provider, tab: activeTab, selected });
  }, [persistPlace, provider, activeTab, selected]);

  const onToggleStar = useCallback(
    async (pr: PrSummary, starred: boolean) => {
      if (starred) await removeStar(pr.ref);
      else await addStar(pr.ref, pr.title, pr.url);
      await starsRes.refresh();
    },
    [starsRes.refresh],
  );

  const runRowAction = useCallback(async (action: () => Promise<void>) => {
    try {
      await action();
      setActionError(null);
    } catch (e) {
      setActionError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  const toggleStarFromList = useCallback(
    (pr: PrSummary, starred: boolean) => void runRowAction(() => onToggleStar(pr, starred)),
    [runRowAction, onToggleStar],
  );

  const isStarred = useCallback((pr: PrSummary) => starredKeys.has(refKey(pr.ref)), [starredKeys]);

  const runFilter = useCallback(async (id: string, search: () => Promise<PrSummary[]>) => {
    const run = ++filterRun.current;
    activeFilterIdRef.current = id;
    setActiveFilterId(id);
    setFilterLoading(true);
    setFilterError(null);
    try {
      const found = await search();
      if (run === filterRun.current) setFilterResults(found);
    } catch (e) {
      if (run !== filterRun.current) return;
      setFilterResults(null);
      setFilterError(e instanceof Error ? e.message : "The filter's search failed.");
    } finally {
      if (run === filterRun.current) setFilterLoading(false);
    }
  }, []);

  const runGhFilter = useCallback(
    (f: GhFilter) => runFilter(f.id, () => ghSearch(f.query)),
    [runFilter],
  );

  const runAzFilter = useCallback(
    (f: AzFilter) => runFilter(f.id, () => azSearch(f.scope, f.project ?? undefined)),
    [runFilter],
  );

  const addGhFilter = useCallback(async () => {
    if (!newGhFilter.name.trim() || !newGhFilter.query.trim()) return;
    const run = filterRun.current;
    try {
      const created = await ghCreateFilter(newGhFilter.name.trim(), newGhFilter.query.trim());
      setNewGhFilter({ name: "", query: "" });
      // Show what the new filter finds, so adding one does something visible —
      // unless the user moved to another filter or provider while it saved.
      if (run === filterRun.current) void runGhFilter(created);
      await listsRes.refresh();
    } catch (e) {
      setFilterError(e instanceof Error ? e.message : "Couldn't add the filter.");
    }
  }, [newGhFilter, listsRes.refresh, runGhFilter]);

  const addAzFilter = useCallback(async () => {
    if (!newAzFilter.name.trim()) return;
    const run = filterRun.current;
    try {
      const created = await azCreateFilter(
        newAzFilter.name.trim(),
        newAzFilter.scope,
        newAzFilter.project.trim() || null,
      );
      setNewAzFilter({ name: "", scope: "mine", project: "" });
      if (run === filterRun.current) void runAzFilter(created);
      await listsRes.refresh();
    } catch (e) {
      setFilterError(e instanceof Error ? e.message : "Couldn't add the filter.");
    }
  }, [newAzFilter, listsRes.refresh, runAzFilter]);

  const shownMine = useMemo(() => filterPrs(mine, listFilter), [mine, listFilter]);
  const shownReview = useMemo(() => filterPrs(review, listFilter), [review, listFilter]);
  const shownResults = useMemo(
    () => filterResults && filterPrs(filterResults, listFilter),
    [filterResults, listFilter],
  );
  const { collapsed } = collapsedRepos;

  /** The rows on the showing tab, top to bottom, as the arrow keys walk them. */
  const visibleRows = useMemo(() => {
    const lists: PrSummary[][] = [];
    if (activeTab === "mine") lists.push(shownMine);
    else if (activeTab === "review") lists.push(shownReview);
    else if (activeTab === "filters") {
      if (shownResults && !filterLoading && !filterError) lists.push(shownResults);
    } else if (reviewing) {
      const { inProgress, complete } = reviewing;
      if (reviewingOpen.inProgress) lists.push(filteredInvolvements(inProgress, listFilter));
      if (reviewingOpen.complete) lists.push(filteredInvolvements(complete, listFilter));
    }
    return lists.flatMap((prs) => visiblePrOrder(prs, collapsed));
  }, [
    activeTab,
    shownMine,
    shownReview,
    shownResults,
    filterLoading,
    filterError,
    reviewing,
    reviewingOpen,
    listFilter,
    collapsed,
  ]);

  const moveSelection = (delta: number) =>
    setSelectedKey(
      stepSelection(
        visibleRows.map((pr) => refKey(pr.ref)),
        selectedKey,
        delta,
      ),
    );

  usePageKeys(listRoot, persistPlace, (e) => {
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      if (visibleRows.length === 0) return false;
      moveSelection(e.key === "ArrowDown" ? 1 : -1);
      // Takes focus off a button, which would keep Enter for itself.
      listRoot.current?.focus({ preventScroll: true });
      return true;
    }
    if (e.key !== "Enter" || (e.target as Element | null)?.closest?.(PRESSABLE)) return false;
    const pr = visibleRows.find((row) => refKey(row.ref) === selectedKey);
    if (!pr) return false;
    openPr(pr);
    return true;
  });

  const listShowing = selected === null;
  const listWasShowing = useRef(listShowing);
  useEffect(() => {
    const cameBack = listShowing && !listWasShowing.current;
    listWasShowing.current = listShowing;
    const list = listRoot.current;
    if (!listShowing || !list) return;
    if (cameBack && document.activeElement === document.body) list.focus({ preventScroll: true });
    [...list.querySelectorAll("[data-pr-key]")]
      .find((row) => row.getAttribute("data-pr-key") === selectedKey)
      ?.scrollIntoView({ block: cameBack ? "center" : "nearest" });
  }, [listShowing, selectedKey]);

  const visibleProviders = useMemo(
    () => PROVIDERS.filter((p) => availableProviders.has(p.key)),
    [availableProviders],
  );

  // With only one configured provider the toggle is just noise — hide it.
  const providerToggle =
    visibleProviders.length > 1 ? (
      <div className="inline-flex rounded-lg border border-zinc-700 p-0.5">
        {visibleProviders.map((p) => (
          <button
            key={p.key}
            onClick={() => selectProvider(p.key)}
            className={`rounded-md px-3 py-1 text-sm ${
              provider === p.key ? "bg-zinc-700 text-zinc-100" : "text-zinc-400 hover:text-zinc-200"
            }`}
          >
            {p.label}
          </button>
        ))}
      </div>
    ) : null;

  if (probeComplete && availableProviders.size === 0) {
    // A probe that rejected rather than answering `false` means the provider
    // could not be reached at all, which is a different thing to fix — so say so
    // instead of sending the user to add a token they may already have.
    const unreachable = ghProbe.error ?? azProbe.error;
    return (
      <div className="h-full overflow-y-auto p-6">
        {githubProblem && <p className="mb-2 text-sm text-amber-400">{githubProblem}</p>}
        {azureProblem && <p className="mb-2 text-sm text-amber-400">{azureProblem}</p>}
        <p className="text-sm text-zinc-400">
          No PR provider configured. Add a GitHub token or Azure DevOps PAT in Settings →
          Credentials to see your PRs here.
        </p>
        {unreachable && <p className="mt-2 text-sm text-red-400">{unreachable}</p>}
      </div>
    );
  }

  if (selected) {
    // Object identity is the test for "we restored this": every other route to
    // a selection hands us a summary from a freshly fetched list or request.
    return (
      <PrDetailView
        pr={selected}
        onBack={() => setSelected(null)}
        recordView={selected !== restoredPlace.selected}
        wholePage={persistPlace}
        starred={isStarred(selected)}
        onToggleStar={onToggleStar}
      />
    );
  }

  const listProps = {
    isStarred,
    onToggleStar: toggleStarFromList,
    onReview: openPr,
    onMenu: (pr: PrSummary, x: number, y: number) => setRowMenu({ pr, x, y }),
    selectedKey,
    collapsedRepos,
  };

  const rowMenuItems = (pr: PrSummary) => {
    const link = clipboardSafeUrl(pr.url);
    const starred = isStarred(pr);
    return [
      { label: "Open", onSelect: () => openPr(pr) },
      { label: "Open externally", onSelect: () => void openExternal(pr.url) },
      ...(link
        ? [{ label: "Copy link", onSelect: () => void runRowAction(() => writeClipboard(link)) }]
        : []),
      { label: starred ? "Unstar" : "Star", onSelect: () => toggleStarFromList(pr, starred) },
      {
        label: "Open in review workspace",
        onSelect: () => void runRowAction(() => openInReviewWorkspace(pr.ref, pr.title)),
      },
    ];
  };

  const filterPanel = filterError ? (
    <p className="text-sm text-red-400">{filterError}</p>
  ) : filterLoading ? (
    <p className="text-sm text-zinc-600">Searching…</p>
  ) : filterResults === null || shownResults === null ? (
    <p className="text-sm text-zinc-600">Pick a filter to list its PRs.</p>
  ) : filterResults.length === 0 ? (
    <p className="text-sm text-zinc-600">No PRs match this filter.</p>
  ) : (
    <PrGroupedList prs={shownResults} {...listProps} />
  );

  return (
    <div ref={listRoot} tabIndex={-1} className="h-full overflow-y-auto p-6 outline-none">
      <div className="space-y-5">
        <div className="flex items-center justify-between gap-3">
          {providerToggle}
          <RefreshingIndicator active={refreshing} />
        </div>

        {githubProblem && <p className="text-sm text-amber-400">{githubProblem}</p>}
        {azureProblem && <p className="text-sm text-amber-400">{azureProblem}</p>}

        <PrLocator onOpen={openLocatedPr} />

        <PrRecentlyViewed providers={availableProviders} onOpen={openLocatedPr} />

        <nav className="flex gap-1 border-b border-zinc-800">
          {tabs.map((tab) => {
            const count =
              tab.key === "mine" ? mine.length : tab.key === "review" ? review.length : null;
            return (
              <button
                key={tab.key}
                onClick={() => setActiveTab(tab.key)}
                className={`-mb-px border-b-2 px-3 py-2 text-sm ${
                  activeTab === tab.key
                    ? "border-sky-500 text-zinc-100"
                    : "border-transparent text-zinc-500 hover:text-zinc-300"
                }`}
              >
                {tab.label}
                {count !== null && <span className="ml-1.5 text-xs text-zinc-600">{count}</span>}
              </button>
            );
          })}
        </nav>

        {(activeTab !== "filters" || filterResults !== null) && (
          <input
            value={listFilter}
            placeholder="Filter by title, repo, author or #number"
            aria-label="Filter by title, repo, author or #number"
            title="Narrow the list. ↑ and ↓ pick a PR, Enter opens it."
            onChange={(e) => setListFilter(e.target.value)}
            onKeyDown={(e) => {
              if (e.key !== "Enter" || e.nativeEvent.isComposing) return;
              // Hands the keys to the list, on the first match when none is picked.
              e.preventDefault();
              if (!visibleRows.some((pr) => refKey(pr.ref) === selectedKey)) moveSelection(1);
              listRoot.current?.focus({ preventScroll: true });
            }}
            className="w-full max-w-sm rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm"
          />
        )}

        {activeTab === "mine" && provider === "github" && listsReady && (
          <MergeQueueSection onReview={openPr} onMerged={() => void listsRes.refresh()} />
        )}
        {activeTab === "mine" && <PrGroupedList prs={shownMine} {...listProps} />}
        {activeTab === "review" && <PrGroupedList prs={shownReview} {...listProps} />}

        {activeTab === "reviewing" &&
          (reviewing ? (
            <PrReviewingList
              list={reviewing}
              filter={listFilter}
              open={reviewingOpen}
              onOpenChange={(change) => setReviewingOpen((open) => ({ ...open, ...change }))}
              listProps={listProps}
            />
          ) : (
            <p className="text-sm text-zinc-600">
              {reviewingRes.loading ? "Loading…" : "Nothing to show."}
            </p>
          ))}

        {activeTab === "filters" && provider === "github" && (
          <div className="space-y-5">
            <section>
              <div className="mb-3 flex flex-wrap gap-2">
                {ghFilterList.map((f) => (
                  <span
                    key={f.id}
                    className="flex items-center gap-1 rounded-md border border-zinc-700 px-2 py-1 text-xs"
                  >
                    <button
                      onClick={() => void runGhFilter(f)}
                      aria-pressed={activeFilterId === f.id}
                      className={filterChipClass(activeFilterId === f.id)}
                    >
                      {f.name}
                    </button>
                    <DeleteFilterButton
                      onDelete={async () => {
                        await ghDeleteFilter(f.id);
                        if (activeFilterIdRef.current === f.id) clearFilter();
                        await listsRes.refresh();
                      }}
                    />
                  </span>
                ))}
              </div>
              <div className="flex gap-2">
                <input
                  value={newGhFilter.name}
                  placeholder="Filter name"
                  aria-label="Name for the new saved filter"
                  onChange={(e) => setNewGhFilter((p) => ({ ...p, name: e.target.value }))}
                  className="w-32 rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm"
                />
                <input
                  value={newGhFilter.query}
                  placeholder="is:open is:pr ..."
                  aria-label="GitHub search query for the new saved filter"
                  onChange={(e) => setNewGhFilter((p) => ({ ...p, query: e.target.value }))}
                  className="flex-1 rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm"
                />
                <button
                  onClick={() => void addGhFilter()}
                  className="rounded-md border border-zinc-700 px-3 py-1.5 text-sm hover:bg-zinc-800"
                >
                  Add
                </button>
              </div>
            </section>
            {filterPanel}
          </div>
        )}

        {activeTab === "filters" && provider === "azure" && (
          <div className="space-y-5">
            <section>
              <div className="mb-3 flex flex-wrap gap-2">
                {azFilterList.map((f) => (
                  <span
                    key={f.id}
                    className="flex items-center gap-1 rounded-md border border-zinc-700 px-2 py-1 text-xs"
                  >
                    <button
                      onClick={() => void runAzFilter(f)}
                      aria-pressed={activeFilterId === f.id}
                      className={filterChipClass(activeFilterId === f.id)}
                    >
                      {f.name}
                    </button>
                    <DeleteFilterButton
                      onDelete={async () => {
                        await azDeleteFilter(f.id);
                        if (activeFilterIdRef.current === f.id) clearFilter();
                        await listsRes.refresh();
                      }}
                    />
                  </span>
                ))}
              </div>
              <div className="flex gap-2">
                <input
                  value={newAzFilter.name}
                  placeholder="Filter name"
                  aria-label="Name for the new saved filter"
                  onChange={(e) => setNewAzFilter((p) => ({ ...p, name: e.target.value }))}
                  className="w-32 rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm"
                />
                <select
                  value={newAzFilter.scope}
                  aria-label="Which pull requests the new saved filter lists"
                  onChange={(e) =>
                    setNewAzFilter((p) => ({ ...p, scope: e.target.value as "mine" | "review" }))
                  }
                  className="rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm"
                >
                  <option value="mine">Created by me</option>
                  <option value="review">Needs my review</option>
                </select>
                <input
                  value={newAzFilter.project}
                  placeholder="Project (optional)"
                  aria-label="Azure DevOps project to limit the new saved filter to (optional)"
                  onChange={(e) => setNewAzFilter((p) => ({ ...p, project: e.target.value }))}
                  className="flex-1 rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm"
                />
                <button
                  onClick={() => void addAzFilter()}
                  className="rounded-md border border-zinc-700 px-3 py-1.5 text-sm hover:bg-zinc-800"
                >
                  Add
                </button>
              </div>
            </section>
            {filterPanel}
          </div>
        )}

        {error && <p className="text-sm text-red-400">{error}</p>}
        {actionError && <p className="text-sm text-red-400">{actionError}</p>}
      </div>
      {rowMenu && (
        <PrRowMenu
          x={rowMenu.x}
          y={rowMenu.y}
          items={rowMenuItems(rowMenu.pr)}
          onClose={closeRowMenu}
        />
      )}
    </div>
  );
}
