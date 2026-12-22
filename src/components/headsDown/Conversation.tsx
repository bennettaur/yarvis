import { ChevronRightIcon } from "lucide-react";
import { useState } from "react";
import type { ToolActivity } from "../../lib/chat";
import {
  type ConversationEntry,
  getPass,
  type HeadsDownConversation,
  type HeadsDownMessage,
  type HeadsDownPass,
  type HeadsDownQuestion,
  type PassReply,
} from "../../lib/headsDown";
import { useWorkspaceNames, type WorkspaceNames } from "../../lib/workspaceMentions";
import {
  ConversationContent,
  ConversationScrollButton,
  Conversation as Thread,
} from "../ai-elements/conversation";
import Markdown from "../Markdown";
import TurnActivity from "../TurnActivity";
import MessageBox from "./MessageBox";
import { describeSleep, LivePassCard } from "./PassList";
import type { LivePass } from "./useLivePass";

const time = (iso: string) => new Date(iso).toLocaleString();

function UserMessage({ message }: { message: HeadsDownMessage }) {
  return (
    <div className="ml-auto max-w-[80%] rounded-lg bg-indigo-600/20 px-3 py-2">
      <p className="text-xs text-zinc-500">
        You · {time(message.createdAt)} · {message.seenAt ? "read" : "not read yet"}
      </p>
      <p className="whitespace-pre-wrap break-words text-sm text-zinc-100">{message.body}</p>
    </div>
  );
}

function describeReplyCalls({ callCount, failedCallCount }: PassReply): string {
  const count = `Used ${callCount} tool call${callCount === 1 ? "" : "s"}`;
  return failedCallCount > 0 ? `${count} · ${failedCallCount} failed` : count;
}

/** A reply's tool calls, folded to a count and read from its pass when opened. */
function ReplyCalls({ reply }: { reply: PassReply }) {
  const [isOpen, setIsOpen] = useState(false);
  const [calls, setCalls] = useState<ToolActivity[] | null>(null);
  const [error, setError] = useState<string | null>(null);

  const toggle = async () => {
    const next = !isOpen;
    setIsOpen(next);
    if (!next || calls !== null) return;
    setError(null);
    try {
      const { messages } = await getPass(reply.passId);
      setCalls(messages.find((m) => m.id === reply.id)?.toolCalls ?? []);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  return (
    <div>
      <button
        type="button"
        onClick={() => void toggle()}
        aria-expanded={isOpen}
        className="flex items-center gap-2 py-0.5 text-xs text-zinc-500 hover:text-zinc-300"
      >
        <ChevronRightIcon
          aria-hidden="true"
          className={`size-3.5 transition-transform ${isOpen ? "rotate-90" : ""}`}
        />
        {describeReplyCalls(reply)}
      </button>
      {isOpen && error && <p className="text-xs text-red-400">{error}</p>}
      {isOpen && !error && calls === null && <p className="text-xs text-zinc-500">Loading…</p>}
      {isOpen && calls && <TurnActivity activity={calls} />}
    </div>
  );
}

function Reply({ reply, workspaceNames }: { reply: PassReply; workspaceNames: WorkspaceNames }) {
  return (
    <div className="max-w-[90%] space-y-1">
      <p className="text-xs text-zinc-500">Yarvis · {time(reply.createdAt)}</p>
      {reply.callCount > 0 && <ReplyCalls reply={reply} />}
      {reply.content && (
        <Markdown className="text-sm text-zinc-200" workspaceNames={workspaceNames}>
          {reply.content}
        </Markdown>
      )}
    </div>
  );
}

function describeAnswer(question: HeadsDownQuestion): string {
  if (question.status === "open") return "Waiting for your answer under Needs you";
  if (question.status === "dismissed") return "Dismissed";
  const { choice, answer } = question;
  if (choice && answer && answer !== choice) return `You answered: ${choice} (${answer})`;
  return `You answered: ${choice ?? answer ?? ""}`;
}

/** A question or approval a pass asked. Read-only: it is answered under Needs you. */
function Question({
  question,
  workspaceNames,
}: {
  question: HeadsDownQuestion;
  workspaceNames: WorkspaceNames;
}) {
  return (
    <div className="max-w-[90%] rounded-lg border border-zinc-800 px-3 py-2">
      <p className="text-xs text-zinc-500">
        {question.kind === "approval" ? "Yarvis asked for approval" : "Yarvis asked"} ·{" "}
        {time(question.createdAt)}
      </p>
      <Markdown className="text-sm text-zinc-200" workspaceNames={workspaceNames}>
        {question.question}
      </Markdown>
      <p
        className={`mt-1 break-words text-xs ${question.status === "open" ? "text-amber-300" : "text-zinc-400"}`}
      >
        {describeAnswer(question)}
      </p>
    </div>
  );
}

function PassEnd({
  pass,
  workspaceNames,
}: {
  pass: HeadsDownPass;
  workspaceNames: WorkspaceNames;
}) {
  const sleep = describeSleep(pass);
  return (
    <div className="space-y-1 border-b border-zinc-800 pb-2 text-xs text-zinc-500">
      {pass.notes && (
        <details>
          <summary className="cursor-pointer hover:text-zinc-300">Notes for the next pass</summary>
          <Markdown className="text-xs text-zinc-400" workspaceNames={workspaceNames}>
            {pass.notes}
          </Markdown>
        </details>
      )}
      {pass.error && <p className="text-red-300/80">Pass failed: {pass.error}</p>}
      <p>
        Pass ended {time(pass.finishedAt ?? pass.startedAt)}
        {sleep && ` · ${sleep}`}
      </p>
    </div>
  );
}

function entryKey(entry: ConversationEntry): string {
  switch (entry.type) {
    case "user-message":
      return entry.message.id;
    case "reply":
      return entry.reply.id;
    case "question":
      return entry.question.id;
    case "pass-end":
      return entry.pass.id;
  }
}

function Entry({
  entry,
  workspaceNames,
}: {
  entry: ConversationEntry;
  workspaceNames: WorkspaceNames;
}) {
  switch (entry.type) {
    case "user-message":
      return <UserMessage message={entry.message} />;
    case "reply":
      return <Reply reply={entry.reply} workspaceNames={workspaceNames} />;
    case "question":
      return <Question question={entry.question} workspaceNames={workspaceNames} />;
    case "pass-end":
      return <PassEnd pass={entry.pass} workspaceNames={workspaceNames} />;
  }
}

/** What the user and Yarvis said across the run's passes, with a box to reply. */
export default function Conversation({
  data,
  loadError,
  live,
  onSent,
}: {
  /** Null until the first load. */
  data: HeadsDownConversation | null;
  loadError: string | null;
  live: LivePass | null;
  onSent: () => void;
}) {
  const workspaceNames = useWorkspaceNames();
  // A pass that is retrying has already saved its first try, which the live card shows too.
  const entries =
    data?.entries.filter((e) => e.type !== "reply" || e.reply.passId !== live?.passId) ?? [];

  return (
    <div className="space-y-3">
      {loadError && <p className="text-xs text-red-400">{loadError}</p>}
      <Thread className="flex h-[60vh] flex-col rounded-lg border border-zinc-800 bg-zinc-900/40">
        <ConversationContent className="gap-4">
          {data?.truncated && (
            <p className="text-xs text-zinc-500">
              Only the run's latest passes are shown. Its start is left out.
            </p>
          )}
          {entries.map((entry) => (
            <Entry key={entryKey(entry)} entry={entry} workspaceNames={workspaceNames} />
          ))}
          {live && <LivePassCard live={live} workspaceNames={workspaceNames} />}
          {entries.length === 0 && !live && !loadError && (
            <p className="text-sm text-zinc-500">
              {data ? "Nothing said yet. Yarvis answers here as it works." : "Loading…"}
            </p>
          )}
        </ConversationContent>
        <ConversationScrollButton />
      </Thread>
      <MessageBox placeholder="Reply, or ask it to find something out" onSent={onSent} />
      <p className="text-xs text-zinc-500">
        {data && data.run?.status !== "active"
          ? "Heads-down mode is off, so this waits for the next run."
          : "The next pass reads this."}{" "}
        A reply never approves anything: answer questions and approvals under Needs you.
      </p>
    </div>
  );
}
