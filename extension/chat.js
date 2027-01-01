// The side panel's chat with the Yarvis agent.
//
// Requests go to the worker over a port, which hands them to the native host,
// which calls the server (see the server's features/browser/host/chat.rs). Every message can carry
// the tab beside the panel, so "what is this page about?" means this page.

import {
  joinHeldTurns,
  MAX_MESSAGE_CHARS,
  sessionLabel,
  tabContext,
  titleFor,
} from "./conversation.js";
import { listenToTab } from "./listen.js";
import { listMicrophones, microphoneChoices } from "./microphones.js";
import { loadProfile } from "./profile.js";

const instanceSelect = document.getElementById("instance");
const sessionSelect = document.getElementById("session");
const statusLine = document.getElementById("chat-status");
const thread = document.getElementById("thread");
const composer = document.getElementById("composer");
const input = document.getElementById("message");
const sendButton = document.getElementById("send");
const shareTab = document.getElementById("share-tab");
const tabTitle = document.getElementById("tab-title");
const approvalBar = document.getElementById("approval");
const approvalText = document.getElementById("approval-text");
const approvalWorkspace = document.getElementById("approval-workspace");
const approvalArgs = document.getElementById("approval-args");
const approvalReview = document.getElementById("approval-review");
const listenButton = document.getElementById("listen");
const listenMicrophone = document.getElementById("listen-microphone");
const listenContinuous = document.getElementById("listen-continuous");
const listenStatus = document.getElementById("listen-status");
const listenNote = document.getElementById("listen-note");
const microphoneSelect = document.getElementById("listen-microphone-pick");
const levelBars = document.getElementById("listen-levels");
const tabMeter = document.getElementById("level-tab");
const microphoneMeter = document.getElementById("level-microphone");
const microphoneMeterRow = document.getElementById("level-microphone-row");

const NEW_CHAT = "";
const STOPPED = Symbol("stopped");
const sessionKey = (instance) => `chatSession:${instance}`;
const LISTEN_OPTIONS_KEY = "listenOptions";

let port = null;
const pending = new Map();

/** The turn being streamed, so Stop can cancel it. */
let turnId = null;

/** From Send until the turn settles, including the setup before it streams. */
let busy = false;
let stopRequested = false;

/** Whether that turn is meeting speech, which starts without the user doing anything. */
let meetingTurn = false;

/** Chats being loaded. A turn sent meanwhile could land in the wrong one. */
let loading = 0;

/** A switch of Yarvis app during a turn waits for it, or it would clear the reply being written. */
let refreshAfterTurn = false;

/** Tool calls waiting on the user, answered front first. */
const approvals = [];

/** The app the running turn went to; an answer to its approvals must go there too. */
let turnInstance = "";

/** The capture in progress. `listenState` is null when nothing is captured. */
let listener = null;
let listenState = null;
let listenTitle = "";

/** The picked microphone; "" is Chrome's default. Kept while it is unplugged. */
let microphoneId = "";

/** What was said while a reply was running, sent when it ends. */
let heldTurns = [];

/** What the user sent while a meeting turn was running. */
let queuedMessages = [];

function worker() {
  if (port) return port;
  port = chrome.runtime.connect({ name: "chat" });
  port.onMessage.addListener((message) => {
    const request = pending.get(message.id);
    if (!request) return;
    if (message.type === "chat_event") {
      request.onEvent?.(message.event);
      return;
    }
    pending.delete(message.id);
    if (message.ok) request.resolve(message.data);
    else request.reject(new Error(message.error ?? "Yarvis didn't answer."));
  });
  // The worker can be restarted under the panel; the next request reconnects.
  port.onDisconnect.addListener(() => {
    port = null;
    for (const [id, request] of pending) {
      pending.delete(id);
      request.reject(new Error("Lost the connection to the extension. Try again."));
    }
  });
  return port;
}

function ask(op, fields = {}, onEvent) {
  const id = crypto.randomUUID();
  const promise = new Promise((resolve, reject) => {
    pending.set(id, { resolve, reject, onEvent });
  });
  worker().postMessage({ id, op, instance: instanceSelect.value, ...fields });
  return { id, promise };
}

function cancelRequest(id, answer) {
  worker().postMessage({ id, cancel: true });
  const request = pending.get(id);
  pending.delete(id);
  request?.resolve(answer);
}

function showStatus(text) {
  statusLine.textContent = text ?? "";
  statusLine.hidden = !text;
}

/** The prompt of a scheduled task, which the assistant wrote for itself: folded, never a user bubble. */
function addScheduledTask(text) {
  const item = document.createElement("li");
  item.className = "scheduled-task";
  const details = document.createElement("details");
  const label = document.createElement("summary");
  label.textContent = "Yarvis · scheduled task";
  const body = document.createElement("div");
  body.className = "body";
  body.textContent = text;
  details.append(label, body);
  item.append(details);
  thread.append(item);
  item.scrollIntoView({ block: "end" });
}

function addBubble(role, text) {
  const item = document.createElement("li");
  item.className = `bubble ${role}`;
  const body = document.createElement("div");
  body.className = "body";
  body.textContent = text;
  item.append(body);
  thread.append(item);
  item.scrollIntoView({ block: "end" });
  return item;
}

function addToolLine(bubble, name) {
  const line = document.createElement("div");
  line.className = "tool-line";
  line.dataset.tool = name;
  line.textContent = `Using ${name}…`;
  bubble.insertBefore(line, bubble.querySelector(".body"));
  return line;
}

async function loadSessions(selected) {
  const sessions = await ask("sessions").promise;
  sessionSelect.replaceChildren(new Option("New chat", NEW_CHAT));
  for (const session of sessions)
    sessionSelect.append(new Option(sessionLabel(session), session.id));
  const keep = sessions.some((s) => s.id === selected) ? selected : NEW_CHAT;
  sessionSelect.value = keep;
  return keep;
}

async function openSession(id) {
  thread.replaceChildren();
  await chrome.storage.local.set({ [sessionKey(instanceSelect.value)]: id });
  if (id === NEW_CHAT) return;
  const messages = await ask("messages", { sessionId: id }).promise;
  for (const message of messages) {
    if (message.scheduledTask) addScheduledTask(message.content);
    else addBubble(message.role, message.content);
  }
}

/** Runs `load` with what is waiting to be sent held until it is done. */
async function whileLoading(load) {
  showStatus("");
  loading += 1;
  try {
    await load();
  } catch (error) {
    showStatus(error.message);
  } finally {
    loading -= 1;
    sendWaiting();
  }
}

function refresh() {
  return whileLoading(async () => {
    const key = sessionKey(instanceSelect.value);
    const remembered = (await chrome.storage.local.get(key))[key];
    await openSession(await loadSessions(remembered));
  });
}

/** Whether the status line is showing a connection problem, which a reconnect clears. */
let connectionNote = false;

function renderInstances(state) {
  const connected = (state?.instances ?? []).filter((instance) => instance.connected);
  const current = instanceSelect.value;
  instanceSelect.replaceChildren(...connected.map((i) => new Option(i.name, i.name)));
  instanceSelect.hidden = connected.length < 2;
  if (connected.some((i) => i.name === current)) instanceSelect.value = current;
  const note = !state?.hostConnected
    ? "The Yarvis helper isn't running. Open the extension's popup for how to set it up."
    : connected.length === 0
      ? "No Yarvis app is running."
      : null;
  if (note || connectionNote) showStatus(note);
  connectionNote = Boolean(note);
  return instanceSelect.value !== current;
}

async function activeTab() {
  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  return tab;
}

async function selectionIn(tab) {
  try {
    const [result] = await chrome.scripting.executeScript({
      target: { tabId: tab.id },
      func: () => String(globalThis.getSelection?.() ?? ""),
    });
    return result?.result ?? "";
  } catch {
    // Chrome's own pages and the Web Store can't be scripted; the title and URL still go.
    return "";
  }
}

async function showActiveTab() {
  const tab = await activeTab();
  tabTitle.textContent = tab?.title || tab?.url || "none";
}

async function currentTabContext() {
  if (!shareTab.checked) return undefined;
  const tab = await activeTab();
  if (!tab) return undefined;
  const profile = await loadProfile();
  return tabContext(tab, await selectionIn(tab), profile.name) ?? undefined;
}

const VERDICTS = { approve: "would approve this", ask: "would leave this to you" };

/** The decision model's verdict on a call, when it was asked. */
function reviewText(review) {
  if (!review) return "";
  const verdict = VERDICTS[review.decision] ?? "gave no answer";
  return `The decision model ${verdict}${review.reason ? `: ${review.reason}` : ""}`;
}

function renderApproval({ focus = true } = {}) {
  const next = approvals[0];
  const appearing = approvalBar.hidden && next;
  approvalBar.hidden = !next;
  if (!next) return;
  const more = approvals.length > 1 ? ` (+${approvals.length - 1} more)` : "";
  const where = next.server ? ` from ${next.server}` : "";
  approvalText.textContent = `Yarvis wants to run ${next.name}${where}${more}.`;
  // Apart from the sentence above, so a title can't pass for the app's words.
  approvalWorkspace.querySelector("bdi").textContent = next.workspace ?? "";
  approvalWorkspace.hidden = !next.workspace;
  approvalArgs.textContent = next.args ?? "";
  approvalReview.textContent = reviewText(next.decisionReview);
  approvalReview.hidden = !next.decisionReview;
  // The composer is disabled during a typed turn, so focus goes where the
  // answer is. During a meeting turn the user may be typing, and their next
  // key must not answer for them.
  if (focus && appearing && !meetingTurn) document.getElementById("approve").focus();
}

/** What the last answer's failure put in the status line, if anything. */
let answerStatus = null;

async function answerApproval(approved) {
  const next = approvals.shift();
  renderApproval();
  if (!next) return;
  if (answerStatus && statusLine.textContent === answerStatus) showStatus("");
  answerStatus = null;
  const turn = turnId;
  let status;
  try {
    const fields = { toolCallId: next.id, approved, instance: turnInstance };
    const { delivered } = await ask("approve", fields).promise;
    if (delivered) return;
    status = `${next.name} was already answered or had timed out.`;
  } catch (error) {
    status = `Couldn't send your answer for ${next.name}. Try again. (${error.message})`;
    // Last, so it doesn't take the place of a prompt the user is answering.
    if (turnId === turn) approvals.push(next);
  }
  // Nothing waits for an answer once the turn that asked has ended.
  if (turnId !== turn) return;
  // Focus stays off Approve: the user may still be pressing the key they answered with.
  renderApproval({ focus: false });
  answerStatus = status;
  showStatus(status);
}

function setBusy(next) {
  busy = next;
  // Turns can follow each other for a whole meeting, so typing stays possible.
  input.disabled = next && !meetingTurn;
  sessionSelect.disabled = next;
  renderSendButton();
  renderListening();
}

/** Whether sending now queues the message rather than stopping the turn. */
function canQueue() {
  return busy && meetingTurn && input.value.trim() !== "";
}

function renderSendButton() {
  sendButton.textContent = busy && !canQueue() ? "Stop" : "Send";
}

async function send(text, { meeting = false } = {}) {
  meetingTurn = meeting;
  showStatus("");
  addBubble("user", text);
  const reply = addBubble("assistant", "");
  reply.classList.add("streaming");
  const body = reply.querySelector(".body");
  const tools = new Map();
  stopRequested = false;
  turnInstance = instanceSelect.value;
  setBusy(true);
  try {
    let sessionId = sessionSelect.value;
    if (sessionId === NEW_CHAT) {
      const session = await ask("create_session", {
        title: titleFor(text),
        instance: turnInstance,
      }).promise;
      sessionSelect.add(new Option(sessionLabel(session), session.id), 1);
      sessionSelect.value = session.id;
      sessionId = session.id;
      await chrome.storage.local.set({ [sessionKey(turnInstance)]: sessionId });
    }
    // Nobody chose to share the tab with a meeting's turn, and the one in front
    // may not be the meeting.
    const tab = meeting ? undefined : await currentTabContext();
    if (stopRequested) {
      reply.remove();
      return;
    }
    const fields = { sessionId, message: text, tab, meeting, instance: turnInstance };
    const turn = ask("send", fields, (event) => {
      if (event?.type === "delta") {
        body.textContent += event.text;
        reply.scrollIntoView({ block: "end" });
      } else if (event?.type === "tool_call") {
        tools.set(event.id, addToolLine(reply, event.name));
      } else if (event?.type === "tool_result") {
        const line = tools.get(event.id);
        if (line) {
          const name = line.dataset.tool;
          line.textContent = event.status === "ok" ? `Used ${name}` : `${name} (${event.status})`;
        }
      } else if (event?.type === "tool_approval_request") {
        approvals.push(event);
        renderApproval();
      } else if (event?.type === "attention") {
        showStatus(`Yarvis wants your attention${event.reason ? `: ${event.reason}` : "."}`);
      } else if (event?.type === "error") {
        showStatus(event.message);
      }
    });
    turnId = turn.id;
    // A stopped turn usually saves nothing in Yarvis, so its partial reply goes too.
    if ((await turn.promise) === STOPPED) reply.remove();
    else if (!body.textContent && statusLine.hidden) body.textContent = "(no response)";
  } catch (error) {
    showStatus(error.message);
  } finally {
    turnId = null;
    // A turn that ended stopped waiting on its approvals.
    approvals.length = 0;
    renderApproval();
    reply.classList.remove("streaming");
    if (!body.textContent) reply.remove();
    setBusy(false);
    if (!meeting) input.focus();
    if (refreshAfterTurn) {
      refreshAfterTurn = false;
      // Both were meant for the app that is gone. What the user typed is
      // theirs to send again.
      heldTurns = [];
      for (const message of queuedMessages) addToDraft(message);
      queuedMessages = [];
      refresh();
    }
    sendWaiting();
  }
}

/** Sends what came in during a turn, the user's own messages first. */
function sendWaiting() {
  if (!busy && loading === 0) {
    if (queuedMessages.length > 0) {
      send(queuedMessages.shift());
    } else if (heldTurns.length > 0) {
      const { message, rest } = joinHeldTurns(heldTurns);
      heldTurns = rest;
      send(message, { meeting: true });
    }
  }
  renderListening();
}

function addToDraft(text) {
  input.value = input.value.trim() ? `${input.value.trimEnd()}\n${text}` : text;
  input.scrollTop = input.scrollHeight;
  renderSendButton();
}

function heard(text) {
  if (!listenContinuous.checked) {
    addToDraft(text);
    return;
  }
  heldTurns.push(text);
  sendWaiting();
}

const LISTEN_LABELS = {
  starting: "Starting turn detection… The first time can take a few minutes.",
  listening: "Listening",
  hearing: "Hearing speech",
  finishing: "Transcribing the last words…",
};

function renderListening() {
  listenButton.textContent = listenState ? "Stop listening" : "Listen to this tab";
  listenButton.disabled = listenState === "finishing" || (listenState !== null && !listener);
  listenMicrophone.disabled = listenState !== null;
  microphoneSelect.disabled = listenState !== null;
  microphoneSelect.hidden = !listenMicrophone.checked || microphoneSelect.length === 0;
  levelBars.hidden = listenState !== "listening" && listenState !== "hearing";
  microphoneMeterRow.hidden = !listenMicrophone.checked;
  // A capture belongs to the app it started on.
  instanceSelect.disabled = busy || listenState !== null;
  const queued = heldTurns.length + queuedMessages.length;
  let text = LISTEN_LABELS[listenState] ?? "";
  if (listenState === "listening" || listenState === "hearing") text += ` · ${listenTitle}`;
  if (queued > 0) text += ` · ${queued} queued`;
  listenStatus.textContent = text;
  listenStatus.hidden = !text;
}

function setListenState(next) {
  listenState = next;
  renderListening();
}

/** Normal speech rarely passes ~0.3, so it is scaled up or the bars barely move. */
const LEVEL_GAIN = 3;

function showLevels({ tab, microphone }) {
  tabMeter.value = Math.min(1, tab * LEVEL_GAIN);
  microphoneMeter.value = Math.min(1, (microphone ?? 0) * LEVEL_GAIN);
}

async function renderMicrophones() {
  const choices = microphoneChoices(await listMicrophones(), microphoneId);
  microphoneSelect.replaceChildren(...choices.map(({ id, label }) => new Option(label, id)));
  microphoneSelect.value = microphoneId;
  renderListening();
}

/** Kept apart from the chat's status line, which every turn clears. */
function showListenNote(text) {
  listenNote.textContent = text ?? "";
  listenNote.hidden = !text;
}

async function startListening() {
  showListenNote(null);
  const instance = instanceSelect.value;
  setListenState("starting");
  try {
    const tab = await activeTab();
    if (!tab) throw new Error("There is no tab to listen to.");
    listenTitle = tab.title || tab.url || "this tab";
    const started = await listenToTab({
      tabId: tab.id,
      includeMicrophone: listenMicrophone.checked,
      microphoneId,
      ask: (op, fields, onEvent) => ask(op, { ...fields, instance }, onEvent),
      cancel: cancelRequest,
      onState: setListenState,
      onTurn: heard,
      onLevels: showLevels,
      onWarning: showListenNote,
      onEnd: (message) => {
        listener = null;
        setListenState(null);
        if (message) showListenNote(message);
      },
    });
    // It can end before this resumes, and then there is nothing to stop.
    if (listenState !== null) listener = started;
    renderListening();
  } catch (error) {
    setListenState(null);
    showListenNote(error.message);
  }
}

function stop() {
  showStatus("Stopped.");
  // Or the reply the user just stopped would be followed at once by another.
  heldTurns = [];
  if (!turnId) {
    // Still creating the chat or reading the tab; send() checks this before streaming.
    stopRequested = true;
    return;
  }
  cancelRequest(turnId, STOPPED);
}

composer.addEventListener("submit", (event) => {
  event.preventDefault();
  if (busy && !canQueue()) {
    stop();
    return;
  }
  const text = input.value.trim();
  if (!text) return;
  // A long meeting's draft can pass it, and clearing the box would lose it.
  if (text.length > MAX_MESSAGE_CHARS) {
    showStatus(
      `That's over the ${MAX_MESSAGE_CHARS.toLocaleString()} characters a message can hold.`,
    );
    return;
  }
  input.value = "";
  queuedMessages.push(text);
  renderSendButton();
  sendWaiting();
});

input.addEventListener("input", renderSendButton);

input.addEventListener("keydown", (event) => {
  if (event.key === "Enter" && !event.shiftKey && !event.isComposing) {
    event.preventDefault();
    composer.requestSubmit();
  }
});

listenButton.addEventListener("click", () => {
  if (listener) listener.finish();
  else if (listenState === null) startListening();
});

function saveListenOptions() {
  chrome.storage.local.set({
    [LISTEN_OPTIONS_KEY]: {
      microphone: listenMicrophone.checked,
      microphoneId,
      continuous: listenContinuous.checked,
    },
  });
}
listenMicrophone.addEventListener("change", () => {
  saveListenOptions();
  renderListening();
});
microphoneSelect.addEventListener("change", () => {
  microphoneId = microphoneSelect.value;
  saveListenOptions();
});
navigator.mediaDevices.addEventListener("devicechange", renderMicrophones);
// Chrome names the microphones only once the extension may use one.
navigator.permissions.query({ name: "microphone" }).then((permission) => {
  permission.addEventListener("change", renderMicrophones);
});
listenContinuous.addEventListener("change", () => {
  saveListenOptions();
  if (listenContinuous.checked) return;
  // Turned off with turns still queued: they become a draft like the rest.
  for (const text of heldTurns) addToDraft(text);
  heldTurns = [];
  renderListening();
});

sessionSelect.addEventListener("change", () => {
  whileLoading(() => openSession(sessionSelect.value));
});
instanceSelect.addEventListener("change", refresh);

chrome.tabs.onActivated.addListener(showActiveTab);
chrome.tabs.onUpdated.addListener((_id, info, tab) => {
  if (tab.active && (info.title || info.url)) showActiveTab();
});

document.getElementById("approve").addEventListener("click", () => answerApproval(true));
document.getElementById("deny").addEventListener("click", () => answerApproval(false));

chrome.storage.onChanged.addListener((changes, area) => {
  if (area !== "session" || !changes.status) return;
  const instanceChanged = renderInstances(changes.status.newValue);
  // With no app left there is nothing to load, and the note above says why.
  if (!instanceChanged || !instanceSelect.value) return;
  if (busy) refreshAfterTurn = true;
  else refresh();
});

async function init() {
  showActiveTab();
  const { [LISTEN_OPTIONS_KEY]: options } = await chrome.storage.local.get(LISTEN_OPTIONS_KEY);
  listenMicrophone.checked = options?.microphone ?? true;
  listenContinuous.checked = options?.continuous ?? false;
  microphoneId = options?.microphoneId ?? "";
  renderMicrophones();
  const { status: state } = await chrome.storage.session.get("status");
  renderInstances(state);
  if (instanceSelect.value) await refresh();
}

init();
