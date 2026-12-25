import { useCallback, useEffect, useLayoutEffect, useState } from "react";
import {
  type AllowedTool,
  clearHeadsDown,
  createRoutine,
  deleteRoutine,
  describeUsage,
  getHeadsDownConfig,
  getHeadsDownConversation,
  getHeadsDownState,
  HEADS_DOWN_CACHE_KEYS,
  type HeadsDownConfig,
  type HeadsDownConversation,
  type HeadsDownMessage,
  type HeadsDownPass,
  type HeadsDownQuestion,
  type HeadsDownRun,
  type HeadsDownState,
  type ListedWorkStream,
  listAllowedTools,
  listAutoApprovals,
  listHeadsDownMessages,
  listOpenQuestions,
  listPasses,
  listRoutines,
  listWorkStreams,
  nextOccurrence,
  pauseHeadsDown,
  type RoutinesResponse,
  reloadRoutines,
  resumeHeadsDown,
  setHeadsDownStopAt,
  setRoutineEnabled,
  startHeadsDown,
  stopHeadsDown,
  usageDetail,
  wakeHeadsDown,
} from "../../lib/headsDown";
import { CARD_ARMING_MS, questionCardsKey, streamCardsKey } from "../../lib/headsDownArming";
import {
  combineResources,
  invalidate,
  primeCache,
  useCachedResource,
} from "../../lib/resourceCache";
import {
  getReviewStream,
  REVIEW_STREAM_CACHE_KEY,
  type ReviewStream as ReviewStreamData,
} from "../../lib/reviewPrep";
import { useArmed } from "../../lib/useArmed";
import { useWorkspaceNames } from "../../lib/workspaceMentions";
import KeepAwakeSettings from "../KeepAwakeSettings";
import RefreshingIndicator from "../RefreshingIndicator";
import AgentMark, { type AgentState } from "./AgentMark";
import AutoApprovals from "./AutoApprovals";
import Conversation from "./Conversation";
import HeadsDownSettings from "./HeadsDownSettings";
import MessageBox from "./MessageBox";
import PassList from "./PassList";
import QuestionCard, { type AllowError } from "./QuestionCard";
import ReviewStream from "./ReviewStream";
import RoutineList from "./RoutineList";
import StreamList from "./StreamList";
import { useLivePass } from "./useLivePass";
import WeeklyScorecard from "./WeeklyScorecard";

const NO_QUESTIONS: HeadsDownQuestion[] = [];
const NO_STREAMS: ListedWorkStream[] = [];
const NO_PASSES: HeadsDownPass[] = [];
const NO_MESSAGES: HeadsDownMessage[] = [];
const NO_TOOLS: AllowedTool[] = [];

function Section({ title, children }: { title: string; children: React.ReactNode }) {
  return (
    <section className="space-y-2">
      <h2 className="text-xs font-semibold uppercase tracking-wide text-zinc-500">{title}</h2>
      {children}
    </section>
  );
}

/**
 * Starts heads-down mode over by dropping its work streams and messages. Asks
 * once more before doing it, since dropped streams leave the page.
 */
function ClearButton({ disabled, onClear }: { disabled: boolean; onClear: () => void }) {
  const [confirming, setConfirming] = useState(false);
  if (!confirming) {
    return (
      <button
        type="button"
        disabled={disabled}
        onClick={() => setConfirming(true)}
        title="Drop every open work stream, delete your messages and dismiss open questions, so the next run starts fresh"
        className="rounded-md border border-zinc-700 px-3 py-1.5 text-sm text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
      >
        Clear old work
      </button>
    );
  }
  return (
    <div className="flex items-center gap-2 text-xs text-zinc-400">
      <span>Drop all open work streams, messages and questions?</span>
      <button
        type="button"
        disabled={disabled}
        onClick={() => {
          setConfirming(false);
          onClear();
        }}
        className="rounded-md bg-red-600/80 px-2 py-1 text-xs font-medium text-white hover:bg-red-500 disabled:opacity-50"
      >
        Yes, clear
      </button>
      <button
        type="button"
        onClick={() => setConfirming(false)}
        className="text-zinc-400 hover:text-zinc-200"
      >
        Cancel
      </button>
    </div>
  );
}

/** When the run stops on its own, and a way to set, change or clear it. */
function StopTime({
  stopAt,
  disabled,
  onSet,
}: {
  stopAt: string | null;
  disabled: boolean;
  onSet: (stopAt: string | null) => void;
}) {
  const [time, setTime] = useState("");
  return (
    <div className="mt-1 flex flex-wrap items-center gap-2 text-xs text-zinc-500">
      <span>
        {stopAt ? `Stops at ${new Date(stopAt).toLocaleString()}` : "Runs until you stop it"}
      </span>
      <input
        type="time"
        value={time}
        onChange={(e) => setTime(e.target.value)}
        aria-label="Stop at"
        className="rounded-md border border-zinc-700 bg-zinc-800 px-1.5 py-0.5 text-xs text-zinc-300"
      />
      <button
        type="button"
        disabled={disabled || !time}
        onClick={() => {
          onSet(nextOccurrence(time));
          setTime("");
        }}
        className="text-zinc-400 hover:text-zinc-200 disabled:opacity-50"
      >
        {stopAt ? "Change" : "Set stop time"}
      </button>
      {stopAt && (
        <button
          type="button"
          disabled={disabled}
          onClick={() => onSet(null)}
          className="text-zinc-400 hover:text-zinc-200 disabled:opacity-50"
        >
          Clear
        </button>
      )}
    </div>
  );
}

function dailyLimitReached(state: HeadsDownState): boolean {
  return state.maxPassesPerDay !== null && state.passesToday >= state.maxPassesPerDay;
}

function describePassesToday(state: HeadsDownState): string {
  const limit = state.maxPassesPerDay === null ? "" : ` of ${state.maxPassesPerDay}`;
  const usage = state.usageToday ? ` · ${describeUsage(state.usageToday)}` : "";
  return `Passes today: ${state.passesToday}${limit}${usage}`;
}

/** The header's line about what happens next: paused, working, or when it looks again. */
function describeNextPass(state: HeadsDownState, run: HeadsDownRun, working: boolean): string {
  if (run.pausedAt !== null)
    return "No passes until you resume it. Its streams and questions are kept.";
  if (working) return "Working now";
  if (dailyLimitReached(state))
    return "Reached today's pass limit. It starts again after midnight.";
  if (state.nextPassAt) return `Sleeping until ${new Date(state.nextPassAt).toLocaleTimeString()}`;
  // The server leaves out a next pass that would come after the stop time.
  if (state.lastPass && run.stopAt) return "No more passes before it stops";
  return "Starting its first pass";
}

/** Which model passes run on, and whether that is the saved choice or the default chat model. */
function ModelLine({ model }: { model: HeadsDownState["model"] }) {
  return (
    <p className="mt-1 text-xs text-zinc-500">
      {model ? (
        <>
          Model: <span className="font-mono text-zinc-300">{model.model}</span> ({model.provider},{" "}
          {model.source === "saved" ? "set in Settings" : "the default chat model"})
        </>
      ) : (
        "Model: none available. Add a provider key in Settings."
      )}
    </p>
  );
}

/** Start, pause and stop heads-down mode, and see when it runs next and when it stops. */
function RunHeader({
  state,
  working,
  onChanged,
  onError,
}: {
  /** Null while the first load is in flight. */
  state: HeadsDownState | null;
  /** A pass is running now. */
  working: boolean;
  onChanged: () => void;
  /** Told the error the header shows, or null for none, since showing one moves the cards below. */
  onError: (id: string, error: string | null) => void;
}) {
  const [focus, setFocus] = useState("");
  const [stopTime, setStopTime] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const run = state?.run ?? null;

  useLayoutEffect(() => onError("run", error), [onError, error]);

  const runAction = async (action: () => Promise<unknown>) => {
    setBusy(true);
    setError(null);
    try {
      await action();
      onChanged();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  if (!state) {
    return (
      <div className="rounded-lg border border-zinc-800 bg-zinc-900/60 p-4 text-sm text-zinc-500">
        Loading…
      </div>
    );
  }

  // With no next pass scheduled yet, the first one is starting; a paused run sleeps.
  const agentState: AgentState =
    !run?.pausedAt && (working || !state.nextPassAt) ? "working" : "sleeping";

  return (
    <div className="rounded-lg border border-zinc-800 bg-zinc-900/60 p-4">
      {run ? (
        <div className="flex items-start justify-between gap-4">
          <div className="flex min-w-0 items-start gap-3">
            <AgentMark state={agentState} />
            <div className="min-w-0">
              {run.pausedAt !== null ? (
                <div className="flex items-center gap-2 text-sm font-medium text-sky-300">
                  <span className="inline-block h-2 w-2 rounded-full bg-sky-400" />
                  Paused since {new Date(run.pausedAt).toLocaleString()}
                </div>
              ) : (
                <div className="flex items-center gap-2 text-sm font-medium text-emerald-300">
                  <span className="inline-block h-2 w-2 rounded-full bg-emerald-400" />
                  Heads down since {new Date(run.startedAt).toLocaleString()}
                </div>
              )}
              {run.focus && <p className="mt-1 text-sm text-zinc-300">{run.focus}</p>}
              <p
                className={`mt-1 text-xs ${agentState === "working" ? "text-cyan-300" : "text-zinc-500"}`}
              >
                {describeNextPass(state, run, working)}
              </p>
              <p
                className="mt-1 text-xs text-zinc-500"
                title={state.usageToday ? usageDetail(state.usageToday) : undefined}
              >
                {describePassesToday(state)}
              </p>
              <ModelLine model={state.model} />
              <StopTime
                stopAt={run.stopAt}
                disabled={busy}
                onSet={(stopAt) => void runAction(() => setHeadsDownStopAt(stopAt))}
              />
            </div>
          </div>
          <div className="flex shrink-0 items-start gap-2">
            {run.pausedAt === null && (
              <button
                type="button"
                disabled={busy || working || dailyLimitReached(state)}
                onClick={() => void runAction(wakeHeadsDown)}
                title="Run a pass now instead of sleeping on"
                className="rounded-md border border-zinc-700 px-3 py-1.5 text-sm text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
              >
                Wake up now
              </button>
            )}
            {run.pausedAt !== null && (
              <ClearButton disabled={busy} onClear={() => void runAction(clearHeadsDown)} />
            )}
            <button
              type="button"
              disabled={busy}
              onClick={() =>
                void runAction(run.pausedAt !== null ? resumeHeadsDown : pauseHeadsDown)
              }
              className="rounded-md border border-zinc-700 px-3 py-1.5 text-sm text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
            >
              {run.pausedAt !== null ? "Resume" : "Pause"}
            </button>
            <button
              type="button"
              disabled={busy}
              onClick={() => void runAction(stopHeadsDown)}
              className="rounded-md border border-zinc-700 px-3 py-1.5 text-sm text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
            >
              Stop
            </button>
          </div>
        </div>
      ) : (
        <form
          className="space-y-2"
          onSubmit={(e) => {
            e.preventDefault();
            void runAction(async () => {
              await startHeadsDown(focus.trim(), stopTime ? nextOccurrence(stopTime) : undefined);
              setFocus("");
              setStopTime("");
            });
          }}
        >
          <div className="flex items-start gap-3">
            <AgentMark state="off" />
            <p className="text-sm text-zinc-300">
              Heads-down mode keeps your work streams moving while you focus elsewhere. It starts
              work on tickets, chases CI and reviews, and asks you only what it has to.
            </p>
          </div>
          <div className="flex gap-2">
            <input
              value={focus}
              onChange={(e) => setFocus(e.target.value)}
              placeholder="What should it push on? (optional)"
              aria-label="Focus"
              className="min-w-0 flex-1 rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm"
            />
            <input
              type="time"
              value={stopTime}
              onChange={(e) => setStopTime(e.target.value)}
              aria-label="Stop at (optional)"
              title="Stop at (optional)"
              className="rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm text-zinc-300"
            />
            <button
              type="submit"
              disabled={busy}
              className="rounded-md bg-indigo-600 px-4 py-1.5 text-sm font-medium hover:bg-indigo-500 disabled:opacity-50"
            >
              Go heads down
            </button>
            <ClearButton disabled={busy} onClear={() => void runAction(clearHeadsDown)} />
          </div>
          <ModelLine model={state.model} />
        </form>
      )}
      {error && <p className="mt-2 text-xs text-red-400">{error}</p>}
    </div>
  );
}

const TABS = [
  { id: "overview", label: "Overview" },
  { id: "conversation", label: "Conversation" },
  { id: "routines", label: "Routines" },
  { id: "history", label: "History" },
  { id: "settings", label: "Settings" },
] as const;

type TabId = (typeof TABS)[number]["id"];

function TabBar({
  active,
  onSelect,
  counts,
}: {
  active: TabId;
  onSelect: (tab: TabId) => void;
  /** A number shown beside a tab's label, such as how many routines are on. */
  counts: Partial<Record<TabId, number>>;
}) {
  return (
    <div role="tablist" aria-label="Heads down" className="flex gap-1 border-b border-zinc-800">
      {TABS.map((tab) => (
        <button
          key={tab.id}
          type="button"
          role="tab"
          id={`heads-down-tab-${tab.id}`}
          aria-controls={`heads-down-panel-${tab.id}`}
          aria-selected={active === tab.id}
          onClick={() => onSelect(tab.id)}
          className={`-mb-px border-b-2 px-3 py-2 text-sm ${
            active === tab.id
              ? "border-indigo-400 text-zinc-100"
              : "border-transparent text-zinc-400 hover:text-zinc-200"
          }`}
        >
          {tab.label}
          {counts[tab.id] !== undefined && (
            <span className="ml-1.5 text-xs text-zinc-500">{counts[tab.id]}</span>
          )}
        </button>
      ))}
    </div>
  );
}

/** How many passes the Overview shows before pointing at History. */
const RECENT_PASSES = 3;

/**
 * The Heads down page: what heads-down mode is working on, what it needs from
 * the user, what it has done, and a place to tell it things. The user can keep
 * chatting with the assistant elsewhere while this runs.
 */
export default function HeadsDownPanel({
  armingMs = CARD_ARMING_MS,
}: {
  /** How long the cards' buttons ignore clicks after what they show changes. */
  armingMs?: number;
}) {
  const state = useCachedResource<HeadsDownState>(HEADS_DOWN_CACHE_KEYS.state, getHeadsDownState);
  const questions = useCachedResource<HeadsDownQuestion[]>(
    HEADS_DOWN_CACHE_KEYS.questions,
    listOpenQuestions,
  );
  const streams = useCachedResource<ListedWorkStream[]>(
    HEADS_DOWN_CACHE_KEYS.streams,
    listWorkStreams,
  );
  const passes = useCachedResource<HeadsDownPass[]>(HEADS_DOWN_CACHE_KEYS.passes, listPasses);
  const messages = useCachedResource<HeadsDownMessage[]>(
    HEADS_DOWN_CACHE_KEYS.messages,
    listHeadsDownMessages,
  );
  const config = useCachedResource<HeadsDownConfig>(
    HEADS_DOWN_CACHE_KEYS.config,
    getHeadsDownConfig,
  );
  const allowedTools = useCachedResource<AllowedTool[]>(
    HEADS_DOWN_CACHE_KEYS.allowedTools,
    listAllowedTools,
  );
  const autoApprovals = useCachedResource<HeadsDownQuestion[]>(
    HEADS_DOWN_CACHE_KEYS.autoApprovals,
    listAutoApprovals,
  );
  const routines = useCachedResource<RoutinesResponse>(
    HEADS_DOWN_CACHE_KEYS.routines,
    listRoutines,
  );
  const reviewStream = useCachedResource<ReviewStreamData>(
    REVIEW_STREAM_CACHE_KEY,
    getReviewStream,
  );
  const [tab, setTab] = useState<TabId>("overview");
  // Read only while its tab is open: it holds the text of every pass in the run.
  const conversation = useCachedResource<HeadsDownConversation>(
    tab === "conversation" ? HEADS_DOWN_CACHE_KEYS.conversation : null,
    getHeadsDownConversation,
  );

  const refreshState = state.refresh;
  const refreshQuestions = questions.refresh;
  const refreshStreams = streams.refresh;
  const refreshPasses = passes.refresh;
  const refreshMessages = messages.refresh;
  const refreshAutoApprovals = autoApprovals.refresh;
  const refreshRoutines = routines.refresh;
  const refreshConfig = config.refresh;
  const refreshReviewStream = reviewStream.refresh;
  const refreshAllowedTools = allowedTools.refresh;
  const refreshAll = useCallback(() => {
    void refreshState();
    void refreshQuestions();
    void refreshStreams();
    void refreshPasses();
    void refreshMessages();
    void refreshAutoApprovals();
    void refreshRoutines();
    void refreshReviewStream();
    void refreshAllowedTools();
    // Dropped rather than refreshed, so opening its tab later doesn't show an old copy.
    invalidate(HEADS_DOWN_CACHE_KEYS.conversation);
  }, [
    refreshState,
    refreshQuestions,
    refreshStreams,
    refreshPasses,
    refreshMessages,
    refreshAutoApprovals,
    refreshRoutines,
    refreshReviewStream,
    refreshAllowedTools,
  ]);
  const live = useLivePass(refreshAll);
  const combined = combineResources([state, questions, streams, passes, messages]);

  const openQuestions = questions.data ?? NO_QUESTIONS;

  const [allowError, setAllowError] = useState<AllowError | null>(null);
  // Allowed since, from a later approval or another client, so it no longer asks.
  const allowedSince = allowedTools.data?.some((tool) => tool.id === allowError?.tool) ?? false;
  useEffect(() => {
    if (allowedSince) setAllowError(null);
  }, [allowedSince]);
  const [cardDetails, setCardDetails] = useState<Record<string, string | null>>({});
  const noteCardDetail = useCallback((id: string, detail: string | null) => {
    setCardDetails((prev) => ((prev[id] ?? null) === detail ? prev : { ...prev, [id]: detail }));
  }, []);
  const questionCards = questionCardsKey({
    questions: openQuestions,
    state: state.data,
    loadError: combined.error,
    allowError: allowError?.message ?? null,
    cardDetails,
    workspaceNames: useWorkspaceNames(),
  });
  const armed = useArmed(questionCards, armingMs);
  const streamsArmed = useArmed(
    streamCardsKey(questionCards, autoApprovals.data ?? NO_QUESTIONS, streams.data ?? NO_STREAMS),
    armingMs,
  );

  const primeRoutines = (data: RoutinesResponse) =>
    primeCache(HEADS_DOWN_CACHE_KEYS.routines, data);
  const routinesOn = routines.data?.routines.filter((r) => r.enabled).length;
  const finishedPasses = passes.data?.filter((p) => p.finishedAt !== null).length;

  return (
    <div className="mx-auto w-[90%] space-y-4">
      <div className="relative">
        <RunHeader
          state={state.data}
          working={live !== null}
          onChanged={refreshAll}
          onError={noteCardDetail}
        />
        {/* Out of the flow, so a refresh doesn't move the cards under the pointer. */}
        <div className="pointer-events-none absolute bottom-1 right-4">
          <RefreshingIndicator active={combined.refreshing} />
        </div>
      </div>
      {combined.error && <p className="text-xs text-red-400">{combined.error}</p>}
      {allowError && (
        <p role="alert" className="text-xs text-red-400">
          {allowError.message}
        </p>
      )}

      {openQuestions.length > 0 && (
        <Section title={`Needs you (${openQuestions.length})`}>
          {openQuestions.map((q) => (
            <QuestionCard
              key={q.id}
              question={q}
              armed={armed}
              onAnswered={(allowError) => {
                setAllowError(allowError);
                refreshAll();
              }}
              onDetail={noteCardDetail}
            />
          ))}
        </Section>
      )}

      <TabBar
        active={tab}
        onSelect={setTab}
        counts={{ routines: routinesOn, history: finishedPasses }}
      />

      {tab === "overview" && (
        <div
          role="tabpanel"
          id="heads-down-panel-overview"
          aria-labelledby="heads-down-tab-overview"
        >
          <div className="grid gap-6 xl:grid-cols-[minmax(0,1fr)_24rem]">
            <div className="min-w-0 space-y-6">
              {(autoApprovals.data ?? NO_QUESTIONS).length > 0 && (
                <Section title="Approved on its own">
                  <AutoApprovals approvals={autoApprovals.data ?? NO_QUESTIONS} />
                </Section>
              )}

              <Section title="Work streams">
                <StreamList
                  streams={streams.data ?? NO_STREAMS}
                  loading={streams.loading}
                  armed={streamsArmed}
                  onChanged={refreshAll}
                  onDetail={noteCardDetail}
                />
              </Section>

              <Section title="What it has been doing">
                <PassList
                  passes={passes.data ?? NO_PASSES}
                  live={live}
                  loading={passes.loading}
                  limit={RECENT_PASSES}
                  onShowAll={() => setTab("history")}
                />
              </Section>
            </div>

            <aside className="space-y-6">
              <Section title="Tell it something">
                <MessageBox messages={messages.data ?? NO_MESSAGES} onSent={refreshAll} />
              </Section>

              {reviewStream.data &&
                reviewStream.data.slots.length + reviewStream.data.backlog.length > 0 && (
                  <Section title="Review stream">
                    <ReviewStream data={reviewStream.data} />
                  </Section>
                )}
            </aside>
          </div>
        </div>
      )}

      {tab === "conversation" && (
        <div
          role="tabpanel"
          id="heads-down-panel-conversation"
          aria-labelledby="heads-down-tab-conversation"
        >
          <Section title="Conversation">
            <Conversation
              data={conversation.data}
              loadError={conversation.error}
              live={live}
              onSent={refreshAll}
            />
          </Section>
        </div>
      )}

      {tab === "routines" && (
        <div
          role="tabpanel"
          id="heads-down-panel-routines"
          aria-labelledby="heads-down-tab-routines"
        >
          <Section title="Routines">
            <RoutineList
              data={routines.data}
              loadError={routines.error}
              // Until the state loads, assume a run rather than flash the "it's off" warning.
              running={state.data ? state.data.run !== null : true}
              onReload={async () => primeRoutines(await reloadRoutines())}
              onCreate={async (routine) => primeRoutines(await createRoutine(routine))}
              onToggle={async (name, enabled) =>
                primeRoutines(await setRoutineEnabled(name, enabled))
              }
              onDelete={async (name) => primeRoutines(await deleteRoutine(name))}
            />
          </Section>
        </div>
      )}

      {tab === "history" && (
        <div role="tabpanel" id="heads-down-panel-history" aria-labelledby="heads-down-tab-history">
          <Section title="What it has been doing">
            <WeeklyScorecard />
            <PassList passes={passes.data ?? NO_PASSES} live={live} loading={passes.loading} />
          </Section>
        </div>
      )}

      {tab === "settings" && (
        <div
          role="tabpanel"
          id="heads-down-panel-settings"
          aria-labelledby="heads-down-tab-settings"
        >
          <Section title="Pace, working hours and model">
            <div className="max-w-3xl">
              {config.data ? (
                <HeadsDownSettings
                  config={config.data}
                  allowedTools={allowedTools.data ?? NO_TOOLS}
                  onSaved={() => {
                    void refreshConfig();
                    void allowedTools.refresh();
                    // The header names the model, and the routine list depends on the per-pass limit.
                    void refreshState();
                    void refreshRoutines();
                  }}
                />
              ) : (
                <p className="text-xs text-zinc-500">
                  {config.error ? `Couldn't load the settings: ${config.error}` : "Loading…"}
                </p>
              )}
            </div>
          </Section>
          <div className="mt-4 max-w-3xl rounded-xl border border-zinc-800 bg-zinc-900/50 p-5">
            <KeepAwakeSettings />
          </div>
        </div>
      )}
    </div>
  );
}
