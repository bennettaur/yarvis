import { useEffect, useReducer, useState } from "react";
import { acknowledgeAlarm, snoozeAlarm, useRingingAlarms } from "../../lib/alarmStore";
import type { Alarm } from "../../lib/alarms";
import {
  ATTENTION_CATEGORIES,
  type AttentionCategory,
  type AttentionItem,
} from "../../lib/attention";
import { type AttentionGroup, arrangeAttention, countByCategory } from "../../lib/attentionGroups";
import { markAttention, markAttentionScope, useAttentionGroups } from "../../lib/attentionStore";
import { formatRelativeTime } from "../../lib/time";
import { useGroupByCategory } from "../../lib/useGroupByCategory";
import type { WipItem, WipSource } from "../../lib/wip";
import LoadingIndicator from "../LoadingIndicator";
import { sessionTabTitle } from "../shell/terminalTabs/sessionIds";
import { KIND_DOT, KIND_HINT } from "./attentionKinds";
import RiskBadge, { RISK_ACCENT } from "./RiskBadge";

/**
 * The attention bar, a collapsible sidebar with three streams: "Ringing" (alarms that have fired
 * and nobody dismissed), "Needs you now" (pending attention items: Claude
 * sessions blocked on the user, questions, things Yarvis flagged for the user
 * to do and notes it left them, grouped by category) and "In progress" (the
 * ambient WIP roll-up). It sits beside the page, so it can stay open while the
 * user works; in a window too narrow for both it covers the page. It stays
 * mounted while collapsed, which keeps the category filter.
 *
 * Alarms have their own table rather than living in the attention table, so
 * they get their own section fed by the alarm store — the same shape the WIP
 * roll-up already uses.
 */

const CATEGORY_LABEL: Record<AttentionCategory, string> = {
  review: "Review",
  build: "Build",
  slack: "Slack",
  general: "General",
};

const WIP_HINT: Record<WipSource, string> = {
  pr: "One of your open pull requests",
  "starred-pr": "A pull request you starred",
  review: "A guided review you haven't read to the end",
  issue: "An issue you are working on, labelled for you, or starred",
  task: "One of today's open tasks",
  workspace: "A workspace currently in use",
};

const WIP_LABEL: Record<WipSource, string> = {
  pr: "PR",
  "starred-pr": "★ PR",
  review: "Review",
  issue: "Issue",
  task: "Task",
  workspace: "Workspace",
};

/**
 * Names the tabs a group's items came from, so a workspace row says *which*
 * session is blocked. Falls back to nothing when no session resolves to a tab
 * (the label is a bonus on top of the lead item's own body).
 */
function tabSummary(sessionKeys: string[]): string | null {
  const titles = sessionKeys
    .map(sessionTabTitle)
    .filter((title): title is string => Boolean(title));
  const unique = [...new Set(titles)];
  return unique.length > 0 ? unique.join(", ") : null;
}

/**
 * One row per origin rather than per item: repeat asks from the same workspace
 * or tab collapse into a single entry with a count, and dismissing it clears the
 * whole group in one request.
 */
function AttentionGroupRow({
  group,
  onOpen,
}: {
  group: AttentionGroup;
  onOpen: (item: AttentionItem) => void;
}) {
  const { lead, items } = group;
  const tabs = tabSummary(group.sessionKeys);
  // A note is shown whole and needs no answer, so reading it is what clears it.
  // A note grouped with other items from the same origin is dismissed with them.
  const isMessage = lead.kind === "message" && items.length === 1;
  const clear = () => {
    if (isMessage) {
      void markAttention(lead.id, "read");
      return;
    }
    // A sourceless nudge has no scope to clear, so it goes item by item.
    if (group.scope.workspaceId || group.scope.sessionKey) {
      void markAttentionScope(group.scope, "dismissed");
    } else {
      void markAttention(lead.id, "dismissed");
    }
  };

  return (
    <li
      className={`group flex items-start gap-3 px-4 py-3 hover:bg-zinc-800/60 ${lead.risk ? RISK_ACCENT[lead.risk] : ""}`}
    >
      <span
        title={KIND_HINT[lead.kind]}
        className={`mt-1.5 h-2 w-2 shrink-0 rounded-full ${KIND_DOT[lead.kind]}`}
      />
      <button type="button" onClick={() => onOpen(lead)} className="min-w-0 flex-1 text-left">
        <div className="flex items-center gap-2">
          <span className="truncate text-sm text-zinc-100">{lead.title}</span>
          {lead.risk && <RiskBadge risk={lead.risk} />}
          {items.length > 1 && (
            <span
              title={`${items.length} pending items from this ${group.scope.workspaceId ? "workspace" : "tab"}`}
              className="shrink-0 rounded bg-zinc-800 px-1.5 py-0.5 text-[10px] text-zinc-400"
            >
              {items.length}
            </span>
          )}
        </div>
        {tabs && <div className="truncate text-xs text-zinc-500">{tabs}</div>}
        {lead.body && (
          <div
            className={
              isMessage
                ? "whitespace-pre-wrap break-words text-xs text-zinc-300"
                : "truncate text-xs text-zinc-400"
            }
          >
            {lead.body}
          </div>
        )}
        <div className="mt-0.5 text-[11px] text-zinc-500">{formatRelativeTime(lead.createdAt)}</div>
      </button>
      {isMessage ? (
        <button
          type="button"
          onClick={clear}
          className="shrink-0 rounded px-1 text-xs text-zinc-400 hover:text-zinc-100"
        >
          Mark read
        </button>
      ) : (
        <button
          type="button"
          aria-label={items.length > 1 ? `Dismiss ${items.length} items` : "Dismiss"}
          onClick={clear}
          className="shrink-0 rounded px-1 text-zinc-600 opacity-0 transition-opacity hover:text-zinc-300 group-hover:opacity-100"
        >
          ✕
        </button>
      )}
    </li>
  );
}

function RingingAlarmRow({ alarm, onOpen }: { alarm: Alarm; onOpen: () => void }) {
  // Matches `markAttention`'s convention: an IPC failure is logged, not thrown,
  // so a rejected dismiss doesn't surface as an unhandled rejection.
  const act = (action: Promise<void>) =>
    void action.catch((e) => console.error("[alarms] action failed:", e));

  return (
    <li className="flex items-start gap-3 px-4 py-3 hover:bg-zinc-800/60">
      <span className="mt-1.5 h-2 w-2 shrink-0 animate-pulse rounded-full bg-red-500" />
      <button type="button" onClick={onOpen} className="min-w-0 flex-1 text-left">
        <div className="truncate text-sm text-zinc-100">{alarm.label}</div>
        <div className="mt-0.5 text-[11px] text-zinc-500">
          {formatRelativeTime(new Date(alarm.fireAtMs).toISOString())}
        </div>
      </button>
      <button
        type="button"
        onClick={() => act(snoozeAlarm(alarm.id, 5))}
        className="shrink-0 rounded px-1 text-xs text-zinc-500 hover:text-zinc-200"
      >
        Snooze
      </button>
      <button
        type="button"
        onClick={() => act(acknowledgeAlarm(alarm.id))}
        className="shrink-0 rounded px-1 text-xs text-zinc-400 hover:text-zinc-100"
      >
        Dismiss
      </button>
    </li>
  );
}

function WipRow({ item, onOpen }: { item: WipItem; onOpen: (item: WipItem) => void }) {
  return (
    <li className="hover:bg-zinc-800/60">
      <button
        type="button"
        onClick={() => onOpen(item)}
        className="flex w-full items-start gap-3 px-4 py-3 text-left"
      >
        <span
          title={WIP_HINT[item.source]}
          className="mt-0.5 shrink-0 rounded bg-zinc-800 px-1.5 py-0.5 text-[10px] font-medium uppercase tracking-wide text-zinc-400"
        >
          {WIP_LABEL[item.source]}
        </span>
        <span className="min-w-0 flex-1">
          <span className="block truncate text-sm text-zinc-100">{item.title}</span>
          {item.subtitle && (
            <span className="block truncate text-xs text-zinc-500">{item.subtitle}</span>
          )}
        </span>
      </button>
    </li>
  );
}

/**
 * Narrows the stream to one category and switches category grouping on or
 * off. A category with nothing pending is still offered, so the bar doesn't
 * jump as items come and go.
 */
function AttentionFilterBar({
  groups,
  categoryFilter,
  onCategoryFilterChange,
  groupByCategory,
  onGroupByCategoryChange,
}: {
  groups: AttentionGroup[];
  categoryFilter: AttentionCategory | null;
  onCategoryFilterChange: (category: AttentionCategory | null) => void;
  groupByCategory: boolean;
  onGroupByCategoryChange: (value: boolean) => void;
}) {
  const counts = countByCategory(groups);
  const chip = (active: boolean) =>
    `rounded px-1.5 py-0.5 text-[11px] ${
      active ? "bg-zinc-700 text-zinc-100" : "text-zinc-500 hover:text-zinc-200"
    }`;
  return (
    <div className="flex flex-wrap items-center gap-1 border-b border-zinc-800 px-4 py-1.5">
      <button
        type="button"
        aria-pressed={categoryFilter === null}
        onClick={() => onCategoryFilterChange(null)}
        className={chip(categoryFilter === null)}
      >
        All
      </button>
      {ATTENTION_CATEGORIES.map((category) => (
        <button
          key={category}
          type="button"
          aria-pressed={categoryFilter === category}
          onClick={() => onCategoryFilterChange(categoryFilter === category ? null : category)}
          className={chip(categoryFilter === category)}
        >
          {CATEGORY_LABEL[category]} {counts[category]}
        </button>
      ))}
      <label className="ml-auto flex cursor-pointer items-center gap-1 text-[11px] text-zinc-500">
        <input
          type="checkbox"
          checked={groupByCategory}
          onChange={(e) => onGroupByCategoryChange(e.target.checked)}
          className="h-3 w-3 accent-indigo-500"
        />
        Group
      </label>
    </div>
  );
}

function SectionHeader({ label, count }: { label: string; count: number }) {
  return (
    <div className="flex items-center justify-between border-b border-zinc-800 px-4 py-2">
      <span className="text-xs font-medium uppercase tracking-wide text-zinc-500">{label}</span>
      <span className="text-xs text-zinc-600">{count}</span>
    </div>
  );
}

export default function AttentionPanel({
  open,
  onCollapse,
  onOpenAttention,
  wip,
  wipLoading,
  onOpenWip,
  onOpenAlarms,
}: {
  open: boolean;
  onCollapse: () => void;
  onOpenAttention: (item: AttentionItem) => void;
  wip: WipItem[];
  wipLoading: boolean;
  onOpenWip: (item: WipItem) => void;
  onOpenAlarms: () => void;
}) {
  const groups = useAttentionGroups();
  const ringing = useRingingAlarms();
  const [groupByCategory, setGroupByCategory] = useGroupByCategory();
  const [categoryFilter, setCategoryFilter] = useState<AttentionCategory | null>(null);
  const sections = arrangeAttention(groups, { groupByCategory, categoryFilter });

  // Redraws the rows' relative times, which would otherwise go stale in a bar left open.
  const [, tick] = useReducer((n: number) => n + 1, 0);
  useEffect(() => {
    if (!open) return;
    const timer = setInterval(tick, 60_000);
    return () => clearInterval(timer);
  }, [open]);

  return (
    <aside
      aria-label="Attention"
      className={`w-[360px] max-w-full shrink-0 flex-col border-l border-zinc-800 bg-zinc-900 max-md:absolute max-md:inset-y-0 max-md:right-0 max-md:z-30 ${open ? "flex" : "hidden"}`}
    >
      <header className="flex h-12 shrink-0 items-center justify-between border-b border-zinc-800 px-4">
        <span className="text-sm font-medium text-zinc-200">Attention</span>
        <button
          type="button"
          onClick={onCollapse}
          aria-label="Collapse attention bar"
          title="Collapse"
          className="text-zinc-500 hover:text-zinc-200"
        >
          »
        </button>
      </header>

      <div className="min-h-0 flex-1 overflow-y-auto">
        {/* Only shown when something is actually ringing — an empty alarm
              section would push the two permanent streams down for nothing. */}
        {ringing.length > 0 && (
          <>
            <SectionHeader label="Ringing" count={ringing.length} />
            <ul className="divide-y divide-zinc-800">
              {ringing.map((alarm) => (
                <RingingAlarmRow key={alarm.id} alarm={alarm} onOpen={onOpenAlarms} />
              ))}
            </ul>
          </>
        )}

        <SectionHeader label="Needs you now" count={groups.length} />
        <AttentionFilterBar
          groups={groups}
          categoryFilter={categoryFilter}
          onCategoryFilterChange={setCategoryFilter}
          groupByCategory={groupByCategory}
          onGroupByCategoryChange={setGroupByCategory}
        />
        {sections.length === 0 ? (
          <p className="px-4 py-4 text-xs text-zinc-500">
            {categoryFilter
              ? `Nothing in ${CATEGORY_LABEL[categoryFilter]} needs you right now.`
              : "Nothing needs you right now."}
          </p>
        ) : (
          sections.map((section) => (
            <section key={section.category ?? "all"}>
              {section.category && (
                <div className="flex items-center justify-between bg-zinc-900/80 px-4 pt-2 pb-1">
                  <span className="text-[11px] font-medium text-zinc-400">
                    {CATEGORY_LABEL[section.category]}
                  </span>
                  <span className="text-[11px] text-zinc-600">{section.groups.length}</span>
                </div>
              )}
              <ul className="divide-y divide-zinc-800">
                {section.groups.map((group) => (
                  <AttentionGroupRow key={group.key} group={group} onOpen={onOpenAttention} />
                ))}
              </ul>
            </section>
          ))
        )}

        <SectionHeader label="In progress" count={wip.length} />
        {wipLoading && wip.length === 0 ? (
          <LoadingIndicator className="px-4 py-4 text-xs text-zinc-500" />
        ) : wip.length === 0 ? (
          <p className="px-4 py-4 text-xs text-zinc-500">No work in progress.</p>
        ) : (
          <ul className="divide-y divide-zinc-800">
            {wip.map((item) => (
              <WipRow key={item.id} item={item} onOpen={onOpenWip} />
            ))}
          </ul>
        )}
      </div>
    </aside>
  );
}
