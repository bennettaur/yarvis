import { randomUUID } from "node:crypto";
import { chmod, mkdir, readFile, rename, unlink, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { basename, dirname, join } from "node:path";

/**
 * Direct sidecar access to `~/.yarvis/settings.json` — the same file
 * yarvis-server keeps its own scalar settings in (see
 * `server/crates/yarvis-server/src/settings.rs`).
 *
 * Each section (customProviders, providerModels, mcpServers, voiceConfig,
 * embeddingsConfig, wipConfig, githubPrConfig, jobConfig, ...) is a top-level
 * key in the shared document, touched only by the module that owns it. A
 * module ported to the server reads and writes its section through
 * `SettingsStore::read_section`/`with_section` there, the Rust twins of
 * `readSection`/`withSection` here; the server also runs the one-time copy of
 * the old Postgres config tables into these sections. Both sides do a
 * whole-document read-modify-write, so a save on either side carries the
 * other's keys (and another section's) across even though they live in one
 * file.
 *
 * A few yarvis-server keys are *read* through here and never written:
 * `agentCommand`, so a scheduled Claude Code job launches the same build as
 * yarvis-server's PTY sessions (`jobs/runners.ts`) and the channel relay can
 * recognise its session's command line (`channel/relay.ts`), and
 * `channelMessaging`, the switch for messaging sessions over a channel
 * (`channel/send.ts`). A read cannot clobber anything, and `withSection`
 * refuses every key yarvis-server owns (`SERVER_FIELDS`), which keeps the
 * rule above intact.
 *
 * The read-modify-write discipline is the one yarvis-server's `SettingsStore`
 * uses for this file: read the whole document, mutate only the one section a
 * caller owns, write the whole document back atomically (temp file + rename).
 */

/**
 * The top-level keys yarvis-server's `Settings` owns. They go through its
 * validating setters, so no section write may touch them. Kept in step with
 * `SERVER_FIELDS` in `server/crates/yarvis-server/src/settings.rs`.
 */
export const SERVER_FIELDS: readonly string[] = [
  "maxPtySessions",
  "agentName",
  "agentCommand",
  "agentHarnesses",
  "defaultAgentHarness",
  "azureDevopsOrgUrl",
  "jiraBaseUrl",
  "jiraEmail",
  "googleClientId",
  "telegramOtpWindowMinutes",
  "secretBackend",
  "onePasswordVault",
  "onePasswordItem",
  "colorTheme",
  "terminalFontSize",
  "attentionAnimation",
  "allowedSlashCommands",
  "channelMessaging",
  "keychainSettingsMigrated",
];

/** `~/.yarvis/settings.json`, overridable so tests point elsewhere. */
export function settingsPath(): string {
  return process.env.YARVIS_SETTINGS_PATH ?? join(homedir(), ".yarvis", "settings.json");
}

type Document = Record<string, unknown>;

/** A missing or malformed file reads as an empty document, never a thrown error. */
async function readDocument(path: string): Promise<Document> {
  let raw: string;
  try {
    raw = await readFile(path, "utf8");
  } catch {
    return {};
  }
  try {
    const parsed = JSON.parse(raw);
    return parsed && typeof parsed === "object" && !Array.isArray(parsed) ? parsed : {};
  } catch {
    return {};
  }
}

async function writeDocument(path: string, doc: Document): Promise<void> {
  const dir = dirname(path);
  // `mode` on mkdir only applies at creation time — it does nothing for a
  // directory that already existed with wider permissions (an older build, a
  // backup tool that doesn't preserve POSIX bits). Chmod unconditionally, the
  // way yarvis-server does for the same shared file.
  await mkdir(dir, { recursive: true, mode: 0o700 });
  await chmod(dir, 0o700);
  // A name unique to this write, created fresh (`wx` fails on anything already
  // there, a symlink included), so two processes saving at once never write
  // into the same temp file and nothing left at that name is reused.
  const tmp = join(dir, `.${basename(path)}.${process.pid}.${randomUUID()}.tmp`);
  try {
    await writeFile(tmp, JSON.stringify(doc, null, 2), { mode: 0o600, flag: "wx" });
    await rename(tmp, path);
  } catch (e) {
    await unlink(tmp).catch(() => undefined);
    throw e;
  }
}

/**
 * Serializes every write behind one in-process queue. The sidecar is
 * single-threaded, but a read-modify-write straddles an `await`, so two
 * concurrent requests writing different sections could otherwise interleave
 * and one write would clobber the other. This only protects against races
 * within this process — a `dev:instance` sidecar sharing the same file is the
 * same accepted, shrunk-not-eliminated race yarvis-server already lives with
 * for its own settings.
 */
let writeQueue: Promise<void> = Promise.resolve();

/**
 * Reads section `key`, hands it to `mutate`, and writes back whatever `mutate`
 * returns as `next` — leaving every other key in the document untouched.
 * Returns `mutate`'s `result`, so a caller can return the value it wants back
 * (e.g. the newly saved row) without a second read. Rejects a key in
 * `SERVER_FIELDS` without writing.
 */
export function withSection<T, R>(
  key: string,
  mutate: (current: T | undefined) => { next: T; result: R },
): Promise<R> {
  if (SERVER_FIELDS.includes(key)) {
    return Promise.reject(new Error(`${key} is a yarvis-server setting, not a section`));
  }
  const task = writeQueue.then(async () => {
    const path = settingsPath();
    const doc = await readDocument(path);
    const { next, result } = mutate(doc[key] as T | undefined);
    doc[key] = next;
    await writeDocument(path, doc);
    return result;
  });
  // Chain the next write off this one regardless of outcome, so a failed write
  // doesn't wedge every write queued after it. The caller's own promise still
  // rejects with the real error.
  writeQueue = task.then(
    () => undefined,
    () => undefined,
  );
  return task;
}

/**
 * Whether the settings file can be read as a document. A missing file counts,
 * since that is just nothing saved yet; one that exists but can't be read or
 * parsed doesn't, so a caller can tell it apart from settings that are empty.
 */
export async function settingsAreReadable(): Promise<boolean> {
  let raw: string;
  try {
    raw = await readFile(settingsPath(), "utf8");
  } catch (e) {
    return (e as NodeJS.ErrnoException).code === "ENOENT";
  }
  try {
    const parsed = JSON.parse(raw);
    return Boolean(parsed) && typeof parsed === "object" && !Array.isArray(parsed);
  } catch {
    return false;
  }
}

/** Point-in-time read of one section, outside the write queue. */
export async function readSection<T>(key: string): Promise<T | undefined> {
  const doc = await readDocument(settingsPath());
  return doc[key] as T | undefined;
}
