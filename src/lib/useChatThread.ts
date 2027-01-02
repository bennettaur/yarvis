import { useCallback, useEffect, useRef, useState } from "react";
import {
  type ChatMessage,
  type ChatSession,
  createSession,
  getMessages,
  listProviders,
  onSessionDeleted,
  type PendingApproval,
  type ProviderId,
  type ProviderInfo,
  respondToToolApproval,
  streamChat,
  type ThreadMessage,
  type ToolActivity,
} from "./chat";
import type { ReasoningEffort } from "./effort";
import { type DisplayError, formatError } from "./errors";
import { setToolsConsent, toolChangedMessage } from "./mcp";
import { explainStreamDrop, isConnectionDrop } from "./streamDrop";

// Shared with ChatPanel so Omni Chat defaults to the same provider/model the
// user last picked in the main Chat tab.
const PROVIDER_KEY = "yarvis.chat.provider";
const MODEL_KEY = "yarvis.chat.model";

function toThreadMessages(msgs: ChatMessage[]): ThreadMessage[] {
  return msgs.map((m) => ({
    id: m.id,
    role: m.role,
    content: m.content,
    metadata: m.metadata,
    activity: m.toolCalls ?? undefined,
  }));
}

/** A message typed while a turn was running, waiting to be sent. */
export interface QueuedMessage {
  text: string;
  /**
   * The screen context when the message was queued. The user may have moved on
   * by the time it is sent, and the message is about what they were looking at.
   */
  context?: string;
}

export interface UseChatThreadOptions {
  /** localStorage key under which this thread's session id is persisted. */
  sessionStorageKey?: string;
  /** Builds the screen-context string attached to each outgoing message. */
  getContext?: () => string | undefined;
  /** Invoked when the agent emits an attention signal during a turn. */
  onAttention?: (reason: string) => void;
  /**
   * Ask the provider for the model's reasoning. Costs tokens and latency where
   * it is supported, so it is the surface's (and the user's) choice.
   */
  reasoning?: boolean;
  /** How hard the model should think. The server drops it for a model not tagged `reasoning`. */
  effort?: ReasoningEffort;
  /**
   * Invoked with each session this thread creates, including the one an empty
   * thread opens on its first send. A caller that renders a session list needs
   * to hear about those, since the hook owns when they happen.
   */
  onSessionCreated?: (session: ChatSession) => void;
  /**
   * Whether the surface is on screen. Coming back on screen re-reads the
   * provider list, since it may have changed in Settings meanwhile.
   */
  visible?: boolean;
}

/**
 * The provider/model/session/streaming machinery behind a chat thread. Both
 * chat surfaces — the Chat tab and the Omni Chat overlay — run on this one
 * implementation, so a turn behaves the same wherever it was typed. Optionally
 * persists its session id to localStorage so the same conversation resumes
 * across summons.
 */
export function useChatThread(options: UseChatThreadOptions = {}) {
  const {
    sessionStorageKey,
    getContext,
    onAttention,
    onSessionCreated,
    reasoning,
    effort,
    visible = true,
  } = options;

  const [providers, setProviders] = useState<ProviderInfo[]>([]);
  const [provider, setProvider] = useState<ProviderId | "">("");
  const [model, setModel] = useState("");
  const [sessionId, setSessionId] = useState<string | null>(null);
  const [messages, setMessages] = useState<ThreadMessage[]>([]);
  const [streaming, setStreaming] = useState("");
  const [thinking, setThinking] = useState("");
  const [activity, setActivity] = useState<ToolActivity[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<DisplayError | null>(null);
  const [approvals, setApprovals] = useState<PendingApproval[]>([]);
  // Messages typed while a turn runs, sent one per turn once it finishes.
  const [queued, setQueued] = useState<QueuedMessage[]>([]);
  // Set when a turn fails or is stopped, or a queued message can't be sent. The
  // queue then waits for the user: what they queued may not make sense after a
  // reply that never came.
  const [held, setHeld] = useState(false);
  // Counts the threads this surface has left, so a host can drop what was meant
  // for the last one. `sessionId` can't tell: a first message sets it too.
  const [conversation, setConversation] = useState(0);
  const latestConversation = useRef(0);
  const leaveConversation = useCallback(() => {
    latestConversation.current++;
    setConversation(latestConversation.current);
  }, []);
  // The thread the user moved to is still being created (`creatingChat`) or read
  // (`loadingId`). Until then, a spoken message would go to the old thread, or be
  // wiped when the new thread's messages load.
  const [switching, setSwitching] = useState(false);
  // The `conversation` whose first message is waiting for its session to be
  // created. Kept by number, so a thread the user has left holds up nothing. The
  // ref is for a second message sent before a render.
  const [opening, setOpening] = useState<number | null>(null);
  const openingRef = useRef<number | null>(null);

  // Lets the surface end a turn early. Aborting the fetch disconnects the SSE
  // stream, which the server reads as the client going away and uses to cancel
  // the upstream call, so a stopped turn stops costing tokens.
  const inFlight = useRef<AbortController | null>(null);
  // The most recent turn, still running or not, so late async work from an
  // earlier one can tell it has been superseded.
  const latestTurn = useRef<AbortController | null>(null);
  // The session on screen now, for async work that must not land in a thread the
  // user has since left.
  const currentSession = useRef<string | null>(null);
  currentSession.current = sessionId;
  const stop = useCallback(() => {
    inFlight.current?.abort();
  }, []);

  // A surface that unmounts mid-turn leaves nobody to read the stream; the
  // server takes the disconnect as a cancel.
  useEffect(() => () => inFlight.current?.abort(), []);

  // What the last answer's failure put on screen, so the next answer can take
  // it down without clearing an error about something else.
  const answerError = useRef<DisplayError | null>(null);

  const respondApproval = useCallback(
    async (id: string, approved: boolean) => {
      const approval = approvals.find((a) => a.id === id);
      const turn = inFlight.current;
      const shown = answerError.current;
      answerError.current = null;
      if (shown) setError((prev) => (prev === shown ? null : prev));
      setApprovals((prev) => prev.filter((a) => a.id !== id));

      // Nothing waits for an answer once the turn that asked has ended.
      const moot = () => !turn || turn.signal.aborted || inFlight.current !== turn;
      const report = (failure: DisplayError) => {
        answerError.current = failure;
        setError(failure);
      };
      try {
        const delivered = await respondToToolApproval(id, approved);
        if (delivered || !approval || moot()) return;
        report({ message: `${approval.name} was already answered or had timed out.` });
      } catch (e) {
        if (!approval || moot()) return;
        // Last, so it doesn't take the place of a prompt the user is answering.
        setApprovals((prev) => [...prev.filter((a) => a.id !== id), approval]);
        report({
          message: `Couldn't send your answer for ${approval.name}. Try again.`,
          detail: formatError(e).message,
        });
      }
    },
    [approvals],
  );

  /**
   * Records standing consent for the tool this call belongs to, then approves
   * the call. Only MCP tools carry a registry id here — a built-in's
   * confirmation follows from how the turn was composed, not from a preference.
   */
  const alwaysAllow = useCallback(
    async (approval: PendingApproval, headsDownToo = false) => {
      if (approval.toolId?.startsWith("mcp:")) {
        try {
          const { updated } = await setToolsConsent(
            [{ id: approval.toolId, contentHash: approval.contentHash ?? "" }],
            { chat: "auto", ...(headsDownToo && { headsDown: true }) },
          );
          if (updated.length === 0) {
            // The user decided about a tool that is no longer the same, so the
            // call keeps waiting for them too.
            setError({ message: toolChangedMessage(approval.name) });
            return;
          }
        } catch (e) {
          // The call still goes ahead — only the standing consent failed to
          // save. Say which half worked, or the user is left assuming they
          // won't be asked again.
          const { message, detail } = formatError(e);
          setError({
            message: `Approved this call, but "always allow" wasn't saved: ${message}`,
            detail,
          });
        }
      }
      await respondApproval(approval.id, true);
    },
    [respondApproval],
  );

  /** Ends the turn in flight and clears what it had on screen. */
  const abandonTurn = useCallback(() => {
    inFlight.current?.abort();
    setStreaming("");
    setThinking("");
    setActivity([]);
    setApprovals([]);
    setError(null);
    // Queued messages were written for the thread being left.
    setQueued([]);
    setHeld(false);
  }, []);

  // Bumped on each load and each new chat, and when the open chat is deleted, so
  // a slow answer for a thread the user has already left can't replace the one
  // they are now in.
  const loadSeq = useRef(0);
  /** The thread whose messages haven't loaded yet, kept while a new chat interrupts that. */
  const loadingId = useRef<string | null>(null);
  const creatingChat = useRef(false);

  const loadSession = useCallback(
    async (id: string) => {
      // A turn started in another thread would otherwise keep streaming and
      // append its reply here, into a conversation it was never part of.
      abandonTurn();
      // Reading the open chat again isn't leaving it, but giving up on a new
      // chat to go back to it is.
      if (id !== currentSession.current || creatingChat.current) leaveConversation();
      creatingChat.current = false;
      loadingId.current = id;
      setSwitching(true);
      // Left on screen, the old thread's messages could be retried or rewound
      // into this one.
      if (id !== currentSession.current) setMessages([]);
      setSessionId(id);
      const seq = ++loadSeq.current;
      try {
        const msgs = await getMessages(id);
        if (seq === loadSeq.current) setMessages(toThreadMessages(msgs));
      } catch (e) {
        if (seq === loadSeq.current) setError(formatError(e));
      } finally {
        if (seq === loadSeq.current) {
          loadingId.current = null;
          setSwitching(false);
        }
      }
    },
    [abandonTurn, leaveConversation],
  );

  // The chat on screen can be deleted from the Chat tab's history while this
  // surface (Omni Chat, a Chat widget) still shows it. It becomes a new chat.
  useEffect(
    () =>
      onSessionDeleted((id) => {
        if (sessionStorageKey && localStorage.getItem(sessionStorageKey) === id) {
          localStorage.removeItem(sessionStorageKey);
        }
        if (currentSession.current !== id) return;
        abandonTurn();
        loadingId.current = null;
        setSessionId(null);
        setMessages([]);
        // The new chat being created still opens, and gets what was said to it.
        if (creatingChat.current) return;
        leaveConversation();
        // Drops a load of its messages still on the way.
        loadSeq.current++;
        setSwitching(false);
      }),
    [abandonTurn, leaveConversation, sessionStorageKey],
  );

  // Read through refs so a provider reload keeps the thread's own pick without
  // re-running whenever the user changes it.
  const providerRef = useRef(provider);
  providerRef.current = provider;
  const modelRef = useRef(model);
  modelRef.current = model;
  const providersLoaded = useRef(false);
  const providersSeq = useRef(0);

  // Loads providers on mount and again each time the surface comes back on
  // screen. Both surfaces stay mounted while hidden, so a provider added or a
  // key saved in Settings would otherwise never reach the picker.
  useEffect(() => {
    if (!visible && providersLoaded.current) return;
    providersLoaded.current = true;
    const seq = ++providersSeq.current;
    void (async () => {
      try {
        const provs = await listProviders();
        if (seq !== providersSeq.current) return;
        setProviders(provs);
        // The thread's current pick wins over the saved one, which the other
        // chat surface may have changed since.
        const wantedProvider =
          providerRef.current || (localStorage.getItem(PROVIDER_KEY) as ProviderId | null);
        const wantedModel = modelRef.current || localStorage.getItem(MODEL_KEY);
        const chosen =
          provs.find((p) => p.id === wantedProvider) ?? provs.find((p) => p.available) ?? provs[0];
        if (chosen) {
          setProvider(chosen.id);
          setModel(
            wantedModel && chosen.models.some((m) => m.id === wantedModel)
              ? wantedModel
              : (chosen.models[0]?.id ?? ""),
          );
        }
      } catch (e) {
        if (seq === providersSeq.current) setError(formatError(e));
      }
    })();
  }, [visible]);

  // Resume the persisted session once on mount.
  const restored = useRef(false);
  useEffect(() => {
    if (restored.current) return;
    restored.current = true;
    const persisted = sessionStorageKey ? localStorage.getItem(sessionStorageKey) : null;
    if (persisted) void loadSession(persisted);
  }, [sessionStorageKey, loadSession]);

  // Keep the persisted session id in sync.
  useEffect(() => {
    if (sessionStorageKey && sessionId) localStorage.setItem(sessionStorageKey, sessionId);
  }, [sessionStorageKey, sessionId]);

  useEffect(() => {
    if (provider) localStorage.setItem(PROVIDER_KEY, provider);
    if (model) localStorage.setItem(MODEL_KEY, model);
  }, [provider, model]);

  const modelsFor = useCallback(
    (id: ProviderId) => providers.find((p) => p.id === id)?.models.map((m) => m.id) ?? [],
    [providers],
  );

  const newChat = useCallback(async () => {
    abandonTurn();
    leaveConversation();
    setSwitching(true);
    creatingChat.current = true;
    const seq = ++loadSeq.current;
    let session: ChatSession;
    try {
      session = await createSession();
    } catch (e) {
      if (seq === loadSeq.current) {
        creatingChat.current = false;
        setSwitching(false);
        // Still in the old chat, so what was meant for the new one is dropped.
        leaveConversation();
        // That chat was still loading, so its messages aren't on screen.
        if (loadingId.current) void loadSession(loadingId.current);
      }
      throw e;
    }
    onSessionCreated?.(session);
    // The user picked another chat, or pressed New chat again, meanwhile.
    if (seq !== loadSeq.current) return session;
    creatingChat.current = false;
    loadingId.current = null;
    setSwitching(false);
    setSessionId(session.id);
    setMessages([]);
    // Anything queued while the session was being created was typed into the
    // chat being left; sent now, it would go there.
    setQueued([]);
    return session;
  }, [onSessionCreated, abandonTurn, leaveConversation, loadSession]);

  /**
   * Messages added during a turn are shown before the server has told us their
   * ids, and only a message with an id can be rewound to. Once the turn settles,
   * copy the ids across by position; the thread is append-only, so they line up.
   */
  const adoptPersistedIds = useCallback(async (id: string) => {
    try {
      const persisted = await getMessages(id);
      if (currentSession.current !== id) return;
      setMessages((prev) =>
        // Only when the two lists plainly line up; a mismatch would hand a
        // message the wrong id, and a rewind would then cut the wrong range.
        persisted.length === prev.length && prev.every((m, i) => m.role === persisted[i]?.role)
          ? prev.map((m, i) => ({ ...m, id: persisted[i]!.id }))
          : prev,
      );
    } catch {
      // Ids only enable rewinding; the thread is fine without them.
    }
  }, []);

  const reloadMessages = useCallback(async (id: string) => {
    try {
      const persisted = await getMessages(id);
      if (currentSession.current === id) setMessages(toThreadMessages(persisted));
    } catch {
      // Keep what is on screen; the error from the turn is already shown.
    }
  }, []);

  const send = useCallback(
    async (
      text: string,
      sendOptions: {
        source?: "voice";
        resend?: boolean;
        rewindTo?: string;
        /**
         * Used instead of reading the screen context now. Present but
         * undefined means "no context", not "read it now".
         */
        context?: string;
      } = {},
    ) => {
      const trimmed = text.trim();
      // Nothing to send, nothing to send it with, or a turn already running.
      if (!trimmed || !provider || !model || busy) return false;
      // Speech is sent from outside a render, so it can arrive after the user
      // has switched threads but while this callback still names the old one.
      if (sendOptions.source === "voice" && conversation !== latestConversation.current) {
        return false;
      }

      let activeId = sessionId;
      if (!activeId) {
        // One at a time, or this message would open a second chat beside the one
        // that New chat or an earlier first message is creating.
        const sentTo = latestConversation.current;
        if (creatingChat.current || openingRef.current === sentTo) return false;
        openingRef.current = sentTo;
        setOpening(sentTo);
        let session: ChatSession;
        try {
          session = await createSession();
        } finally {
          if (openingRef.current === sentTo) openingRef.current = null;
          setOpening((prev) => (prev === sentTo ? null : prev));
        }
        onSessionCreated?.(session);
        // The user has moved to another chat, which this one would replace.
        if (sentTo !== latestConversation.current) return false;
        activeId = session.id;
        setSessionId(activeId);
      }

      // A retry re-sends a message the thread is already showing; the server
      // recognises it as the same turn rather than recording it twice. It
      // collapses on the text alone, so a message the user retypes after a
      // failure is the same turn to it — show one bubble here too, or a reload
      // would drop the one the transcript never gained.
      setMessages((prev) => {
        const turn: ThreadMessage = {
          role: "user",
          content: trimmed,
          metadata: sendOptions.source ? { source: "voice" } : null,
        };
        if (sendOptions.rewindTo) {
          // Drop the chosen message and everything after it, as the server does.
          const at = prev.findIndex((m) => m.id === sendOptions.rewindTo);
          if (at === -1) return [...prev, turn];
          // The server keeps a scheduled task's marker on a resend, so its prompt never reads as typed.
          const original = prev[at].metadata;
          if (original?.source === "scheduled-task") turn.metadata = original;
          return [...prev.slice(0, at), turn];
        }
        const last = prev[prev.length - 1];
        if (sendOptions.resend || (last?.role === "user" && last.content === trimmed)) return prev;
        return [...prev, turn];
      });
      setBusy(true);
      setHeld(false);
      setError(null);
      setThinking("");
      setActivity([]);
      const context = "context" in sendOptions ? sendOptions.context : getContext?.();
      const controller = new AbortController();
      inFlight.current = controller;
      latestTurn.current = controller;
      let acc = "";
      let failed = false;
      let thought = "";
      const ran: ToolActivity[] = [];
      const startedAt = Date.now();
      let lastEvent = { type: "none", at: startedAt };
      try {
        for await (const evt of streamChat(
          {
            sessionId: activeId,
            message: trimmed,
            provider,
            model,
            context,
            reasoning,
            effort,
            // Marks a turn the user spoke rather than typed, which is what puts
            // the agent's irreversible tools behind a confirmation.
            source: sendOptions.source,
            rewindTo: sendOptions.rewindTo,
          },
          { signal: controller.signal },
        )) {
          // A heartbeat says the connection was alive, not what the turn was
          // doing, and the drop explanation needs the latter.
          if (evt.type !== "ping") lastEvent = { type: evt.type, at: Date.now() };
          if (evt.type === "delta" && evt.text) {
            acc += evt.text;
            setStreaming(acc);
          } else if (evt.type === "reasoning" && evt.text) {
            thought += evt.text;
            setThinking(thought);
          } else if (evt.type === "tool_call" && evt.id) {
            ran.push({
              id: evt.id,
              name: evt.name ?? evt.id,
              server: evt.server,
              args: evt.args,
              status: "pending",
            });
            setActivity([...ran]);
          } else if (evt.type === "tool_result" && evt.id) {
            const entry = ran.find((a) => a.id === evt.id);
            if (entry) {
              entry.status = evt.status ?? "ok";
              entry.result = evt.result;
              entry.durationMs = evt.durationMs;
              setActivity([...ran]);
            }
          } else if (evt.type === "tool_approval_request" && evt.id) {
            const id = evt.id;
            setApprovals((prev) => [
              ...prev,
              {
                id,
                toolId: evt.toolId,
                contentHash: evt.contentHash,
                name: evt.name ?? id,
                server: evt.server ?? "",
                args: evt.args,
                reason: evt.reason ?? null,
                decisionReview: evt.decisionReview,
                workspace: evt.workspace,
              },
            ]);
          } else if (evt.type === "attention" && evt.reason) {
            onAttention?.(evt.reason);
          } else if (evt.type === "error") {
            failed = true;
            setError({
              message: evt.message ?? "stream error",
              detail: evt.detail,
              // The server reports a stop through the same event; it is the
              // user's own doing either way, whichever side notices first.
              tone: controller.signal.aborted ? "notice" : "error",
            });
          }
        }
      } catch (e) {
        // Stopping is the user's own doing, not a failure to report. Nothing was
        // persisted for the turn, so the partial reply goes with it rather than
        // sitting in a transcript that a reload would not reproduce.
        failed = true;
        if (controller.signal.aborted) {
          setError({ message: "Turn stopped. Nothing was saved for it.", tone: "notice" });
        } else {
          setError(formatError(e));
          if (isConnectionDrop(e)) {
            // The explanation waits on a health check, so it lands after the
            // turn ends. It replaces the bare error unless a newer turn has
            // started or the user has switched sessions.
            void explainStreamDrop({ error: e, startedAt, lastEvent }).then((explained) => {
              if (latestTurn.current === controller && currentSession.current === activeId) {
                setError(explained);
              }
            });
          }
        }
      } finally {
        inFlight.current = null;
        // A failed or stopped turn persisted nothing, so its partial reply is
        // not added to the transcript either — leaving it there would show a
        // message the next reload cannot reproduce, and a retry would then
        // stack a second reply under it. Its activity stays on screen, since
        // the tools it did run are what explains the failure.
        if (acc && !failed) {
          setMessages((prev) => [
            ...prev,
            {
              role: "assistant",
              content: acc,
              activity: ran.length ? ran : undefined,
              reasoning: thought || undefined,
            },
          ]);
          setThinking("");
          setActivity([]);
        }
        setStreaming("");
        setBusy(false);
        if (failed) setHeld(true);
        // A rewind that failed may have left the screen and the transcript
        // disagreeing about what was dropped; the server's copy is the truth.
        if (sendOptions.rewindTo && failed) void reloadMessages(activeId);
        else void adoptPersistedIds(activeId);
        // Any approvals not acted on are moot once the turn ends.
        setApprovals([]);
      }
      return true;
    },
    [
      provider,
      model,
      busy,
      conversation,
      sessionId,
      getContext,
      onAttention,
      onSessionCreated,
      reasoning,
      effort,
      adoptPersistedIds,
      reloadMessages,
    ],
  );

  /** Holds a message until the turn in flight finishes. */
  const enqueue = useCallback(
    (text: string) => {
      const trimmed = text.trim();
      if (!trimmed) return false;
      // Read now: the updater runs later, when the screen may have changed.
      const context = getContext?.();
      setQueued((prev) => [...prev, { text: trimmed, context }]);
      return true;
    },
    [getContext],
  );

  const removeQueued = useCallback((index: number) => {
    setQueued((prev) => prev.filter((_, i) => i !== index));
  }, []);

  /** Sends the oldest queued message: on its own after a clean turn, or by hand when the queue is held. */
  const sendNextQueued = useCallback(() => {
    const [next, ...rest] = queued;
    if (next === undefined || busy) return;
    setQueued(rest);
    void send(next.text, { context: next.context })
      .catch(() => false)
      .then((sent) => {
        if (sent) return;
        // Held rather than retried: the drain below would otherwise pick it
        // straight back up and loop.
        setQueued((prev) => [next, ...prev]);
        setHeld(true);
      });
  }, [queued, busy, send]);

  const queueHeld = held && !busy && queued.length > 0;
  useEffect(() => {
    if (busy || held || queued.length === 0) return;
    sendNextQueued();
  }, [busy, held, queued, sendNextQueued]);

  /**
   * Runs the last user message again. Used after a failure, where the reply is
   * what went missing — asking the user to retype what they already sent is
   * the app admitting it lost their message.
   *
   * The retry carries the original turn's provenance. A spoken turn is what
   * puts the irreversible tools behind a confirmation, and re-sending it as
   * though it had been typed would quietly drop that gate.
   */
  const retry = useCallback(() => {
    const last = [...messages].reverse().find((m) => m.role === "user");
    if (!last || busy) return;
    const source = last.metadata?.source === "voice" ? "voice" : undefined;
    void send(last.content, { resend: true, source });
  }, [messages, busy, send]);

  /**
   * Restarts the conversation from a user message: it and everything after it
   * are dropped, and `text` — the original or an edit — runs as the new turn.
   * Keeps the original's provenance, for the same reason `retry` does.
   */
  const rewind = useCallback(
    (messageId: string, text: string) => {
      const target = messages.find((m) => m.id === messageId);
      if (!target || target.role !== "user" || busy) return;
      const source = target.metadata?.source === "voice" ? "voice" : undefined;
      void send(text, { rewindTo: messageId, source });
    },
    [messages, busy, send],
  );

  /** There is a message to run again; a chat that failed to load has none. */
  const canRetry = messages.some((m) => m.role === "user");

  return {
    providers,
    provider,
    setProvider,
    model,
    setModel,
    modelsFor,
    sessionId,
    messages,
    streaming,
    thinking,
    activity,
    busy,
    error,
    approvals,
    respondApproval,
    alwaysAllow,
    send,
    queued,
    queueHeld,
    /**
     * A spoken message must wait even with no turn running: typed ones go
     * first, held or not, and a thread being opened isn't ready for it.
     */
    holdSpoken: queued.length > 0 || switching || opening === conversation,
    conversation,
    enqueue,
    removeQueued,
    sendNextQueued,
    retry,
    canRetry,
    rewind,
    stop,
    newChat,
    loadSession,
  };
}
