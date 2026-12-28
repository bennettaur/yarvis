import { useCallback, useEffect, useRef, useState } from "react";
import {
  type CcPlan,
  type CcProject,
  type CcSession,
  type CcTranscriptEntry,
  getPlan,
  getTranscript,
  listPlans,
  listProjects,
  listSessions,
} from "../lib/cc";
import { ccSessionRows, ccSessionTitle } from "../lib/ccSessions";
import LoadingIndicator from "./LoadingIndicator";
import LiveSessionsList from "./workspaces/LiveSessionsList";

const errorText = (e: unknown) => (e instanceof Error ? e.message : String(e));

type View = "live" | "sessions" | "plans";

export default function SessionsPanel() {
  const [view, setView] = useState<View>("sessions");
  const [projects, setProjects] = useState<CcProject[]>([]);
  const [projectDir, setProjectDir] = useState<string>("");
  const [sessions, setSessions] = useState<CcSession[]>([]);
  const [sessionQuery, setSessionQuery] = useState("");
  const [transcript, setTranscript] = useState<CcTranscriptEntry[] | null>(null);
  const [plans, setPlans] = useState<CcPlan[]>([]);
  const [planContent, setPlanContent] = useState<string | null>(null);
  // One per list, so a failed read hides only its own empty state. Each also
  // holds a failure to open something from that list.
  const [projectsError, setProjectsError] = useState<string | null>(null);
  const [sessionsError, setSessionsError] = useState<string | null>(null);
  const [plansError, setPlansError] = useState<string | null>(null);
  const [initialLoading, setInitialLoading] = useState(true);
  const [plansLoading, setPlansLoading] = useState(true);
  const [sessionsLoading, setSessionsLoading] = useState(false);
  const [transcriptLoading, setTranscriptLoading] = useState(false);
  const [planLoading, setPlanLoading] = useState(false);
  // Counts project selections so a slow answer for a project the user has
  // already left can't overwrite the current one or clear its spinner.
  const latestProject = useRef(0);

  useEffect(() => {
    void (async () => {
      try {
        const p = await listProjects();
        setProjects(p);
        if (p[0]) {
          setProjectDir(p[0].dir);
          const seq = latestProject.current;
          try {
            const next = await listSessions(p[0].dir);
            if (seq === latestProject.current) setSessions(next);
          } catch (e) {
            if (seq === latestProject.current) setSessionsError(errorText(e));
          }
        }
      } catch (e) {
        setProjectsError(errorText(e));
      } finally {
        setInitialLoading(false);
      }
    })();
    void listPlans()
      .then(setPlans)
      .catch((e) => setPlansError(errorText(e)))
      .finally(() => setPlansLoading(false));
  }, []);

  const selectProject = useCallback(async (dir: string) => {
    const seq = ++latestProject.current;
    setProjectDir(dir);
    setSessions([]);
    setTranscript(null);
    setSessionsError(null);
    setTranscriptLoading(false);
    setSessionsLoading(true);
    try {
      const next = await listSessions(dir);
      if (seq === latestProject.current) setSessions(next);
    } catch (e) {
      if (seq === latestProject.current) setSessionsError(errorText(e));
    } finally {
      if (seq === latestProject.current) setSessionsLoading(false);
    }
  }, []);

  const openTranscript = useCallback(
    async (id: string) => {
      const seq = latestProject.current;
      setSessionsError(null);
      setTranscriptLoading(true);
      try {
        const next = await getTranscript(projectDir, id);
        if (seq === latestProject.current) setTranscript(next);
      } catch (e) {
        if (seq === latestProject.current) setSessionsError(errorText(e));
      } finally {
        if (seq === latestProject.current) setTranscriptLoading(false);
      }
    },
    [projectDir],
  );

  const openPlan = useCallback(async (name: string) => {
    setPlansError(null);
    setPlanLoading(true);
    try {
      setPlanContent((await getPlan(name)).content);
    } catch (e) {
      setPlansError(errorText(e));
    } finally {
      setPlanLoading(false);
    }
  }, []);

  const tab = (v: View, label: string) => (
    <button
      onClick={() => setView(v)}
      className={`rounded-md px-3 py-1 text-sm ${
        view === v ? "bg-zinc-800 text-zinc-100" : "text-zinc-400 hover:text-zinc-200"
      }`}
    >
      {label}
    </button>
  );

  const empty = (text: string) => <p className="text-sm text-zinc-500">{text}</p>;
  const rows = ccSessionRows(sessions, sessionQuery);

  return (
    <div className="space-y-4">
      <div className="flex gap-1">
        {tab("live", "Live")}
        {tab("sessions", "Sessions")}
        {tab("plans", "Plans")}
      </div>

      {view === "live" && <LiveSessionsList />}

      {view === "sessions" && (
        <div className="space-y-3">
          {projects.length > 0 && (
            <select
              value={projectDir}
              onChange={(e) => void selectProject(e.target.value)}
              className="w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm"
            >
              {projects.map((p) => (
                <option key={p.dir} value={p.dir}>
                  {p.path ?? p.dir} ({p.sessionCount})
                </option>
              ))}
            </select>
          )}

          {initialLoading || sessionsLoading || transcriptLoading ? (
            <LoadingIndicator
              label={transcriptLoading ? "Loading transcript…" : "Loading sessions…"}
            />
          ) : transcript ? (
            <div className="space-y-3">
              <button
                onClick={() => setTranscript(null)}
                className="text-sm text-zinc-400 hover:text-zinc-200"
              >
                ← back to sessions
              </button>
              <div className="max-h-[55vh] space-y-3 overflow-y-auto rounded-xl border border-zinc-800 bg-zinc-900/50 p-4">
                {transcript.map((e, i) => (
                  <div key={i} className="text-sm">
                    <div className="mb-1 text-xs uppercase tracking-wide text-zinc-500">
                      {e.role}
                    </div>
                    <div className="whitespace-pre-wrap text-zinc-200">{e.text}</div>
                  </div>
                ))}
              </div>
            </div>
          ) : projects.length === 0 ? (
            // After a failed read the error shows instead, since there may be some.
            !projectsError && empty("No Claude Code projects found.")
          ) : (
            <>
              <input
                type="search"
                value={sessionQuery}
                onChange={(e) => setSessionQuery(e.target.value)}
                placeholder="Search sessions"
                aria-label="Search sessions"
                className="w-full rounded-md border border-zinc-700 bg-zinc-800 px-2 py-1.5 text-sm"
              />
              {sessions.length === 0 ? (
                !sessionsError && empty("No sessions in this project.")
              ) : rows.length === 0 ? (
                empty("No sessions match your search.")
              ) : (
                <ul className="divide-y divide-zinc-800 rounded-xl border border-zinc-800 bg-zinc-900/50">
                  {rows.map(({ key, session: s }) => (
                    <li key={key}>
                      <button
                        onClick={() => s.id && void openTranscript(s.id)}
                        disabled={!s.id}
                        className="w-full px-4 py-3 text-left enabled:hover:bg-zinc-800/50"
                      >
                        <div className="text-sm text-zinc-100">{ccSessionTitle(s)}</div>
                        <div className="mt-0.5 text-xs text-zinc-500">
                          {s.gitBranch ? `${s.gitBranch} · ` : ""}
                          {s.messageCount} msgs
                          {s.updatedAt ? ` · ${s.updatedAt.slice(0, 10)}` : ""}
                        </div>
                      </button>
                    </li>
                  ))}
                </ul>
              )}
            </>
          )}
          {projectsError && <p className="text-sm text-red-400">{projectsError}</p>}
          {sessionsError && <p className="text-sm text-red-400">{sessionsError}</p>}
        </div>
      )}

      {view === "plans" && (
        <div className="space-y-3">
          {plansLoading || planLoading ? (
            <LoadingIndicator label={planLoading ? "Loading plan…" : "Loading plans…"} />
          ) : planContent ? (
            <div className="space-y-3">
              <button
                onClick={() => setPlanContent(null)}
                className="text-sm text-zinc-400 hover:text-zinc-200"
              >
                ← back to plans
              </button>
              <pre className="max-h-[60vh] overflow-auto whitespace-pre-wrap rounded-xl border border-zinc-800 bg-zinc-900/50 p-4 text-xs text-zinc-200">
                {planContent}
              </pre>
            </div>
          ) : plans.length === 0 ? (
            !plansError && empty("No saved plans.")
          ) : (
            <ul className="divide-y divide-zinc-800 rounded-xl border border-zinc-800 bg-zinc-900/50">
              {plans.map((p) => (
                <li key={p.name}>
                  <button
                    onClick={() => void openPlan(p.name)}
                    className="w-full px-4 py-3 text-left hover:bg-zinc-800/50"
                  >
                    <div className="text-sm text-zinc-100">{p.title ?? p.name}</div>
                    <div className="mt-0.5 text-xs text-zinc-500">{p.updatedAt.slice(0, 10)}</div>
                  </button>
                </li>
              ))}
            </ul>
          )}
          {plansError && <p className="text-sm text-red-400">{plansError}</p>}
        </div>
      )}
    </div>
  );
}
