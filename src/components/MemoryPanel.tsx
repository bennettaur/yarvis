import { useState } from "react";
import ArtifactsTab from "./memory/ArtifactsTab";
import EventsTab from "./memory/EventsTab";
import MemoryLibrary from "./memory/MemoryLibrary";
import ProjectsTab from "./memory/ProjectsTab";

/**
 * The memory screen: views of what the assistant knows and has written.
 *
 * They sit together because they are one loop rather than separate features —
 * raw events are consolidated into memories, projects say what the work is for,
 * and its artifacts are what it has written. Seeing them side by side is what makes it
 * possible to tell "it never recorded that" from "it recorded it and hasn't
 * summarized it yet".
 */

const TABS = [
  { key: "memories", label: "Memories" },
  { key: "events", label: "Activity" },
  { key: "artifacts", label: "Artifacts" },
  { key: "projects", label: "Projects" },
] as const;

type TabKey = (typeof TABS)[number]["key"];

export default function MemoryPanel() {
  const [tab, setTab] = useState<TabKey>("memories");

  return (
    <div className="space-y-4">
      <div className="flex gap-1 border-b border-zinc-800">
        {TABS.map(({ key, label }) => (
          <button
            type="button"
            key={key}
            onClick={() => setTab(key)}
            className={`-mb-px border-b-2 px-3 py-1.5 text-sm ${
              tab === key
                ? "border-indigo-500 text-zinc-100"
                : "border-transparent text-zinc-500 hover:text-zinc-300"
            }`}
          >
            {label}
          </button>
        ))}
      </div>

      {tab === "memories" && <MemoryLibrary />}
      {tab === "events" && <EventsTab />}
      {tab === "artifacts" && <ArtifactsTab />}
      {tab === "projects" && <ProjectsTab />}
    </div>
  );
}
