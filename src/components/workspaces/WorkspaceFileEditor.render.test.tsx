import { afterAll, afterEach, beforeEach, describe, expect, it, mock } from "bun:test";
import { EditorSelection } from "@codemirror/state";
import { useState } from "react";
import { type EditorPlace, resetEditorPlaces } from "../../lib/editorPlaces";
import { resetEditorPreviews, setEditorPreview } from "../../lib/editorPreviews";
import { draftKey, getDraft, resetDrafts, setDraft } from "../../lib/fileDrafts";
import { FileConflictError, type WorkspaceFile } from "../../lib/workspaces";
import { mountForInteraction, waitFor } from "../../test/render";
import { resetWorkspacesApi, stubWorkspacesApi } from "../../test/workspacesApi";

const fileOf = (path: string, content: string, hash: string): WorkspaceFile => ({
  path,
  content,
  unreadable: null,
  hash,
  size: content.length,
});

/** The hashes the fixture files are served with, and so what an edit made in a
 *  test is based on. */
const HASH_A = "a".repeat(64);
const HASH_B = "b".repeat(64);

let file: WorkspaceFile = fileOf("src/a.ts", "const a = 1;\n", HASH_A);
/** Served instead of `file` for the paths listed here, so a test can flip a tab
 *  between two real files. */
let filesByPath: Record<string, WorkspaceFile> = {};
/** Served to reads that name a second worktree. */
let worktreeFile: WorkspaceFile | null = null;
let saved: { path: string; content: string; expectedHash: string; worktree?: string }[] = [];
/** Set to have the next save be refused the way a concurrent write is. */
let conflictOnSave = false;
let loadError: string | null = null;

stubWorkspacesApi({
  workspaceRepoFile: async (
    _workspaceId: string,
    _repoId: string,
    path: string,
    worktree?: string,
  ) => {
    if (loadError) throw new Error(loadError);
    if (worktree && worktreeFile) return worktreeFile;
    return filesByPath[path] ?? file;
  },
  saveWorkspaceRepoFile: async (
    _workspaceId: string,
    _repoId: string,
    path: string,
    content: string,
    expectedHash: string,
    worktree?: string,
  ) => {
    if (conflictOnSave) throw new FileConflictError("changed on disk");
    saved.push({ path, content, expectedHash, worktree });
    return { hash: HASH_B, size: content.length };
  },
});
afterAll(resetWorkspacesApi);

interface EditorProps {
  value: string;
  initialPlace?: EditorPlace | null;
  onPlaceChange?: (place: EditorPlace) => void;
}

/** What the most recently rendered editor was handed. */
let editorProps: EditorProps | null = null;

// The editor itself is CodeMirror, which owns a live DOM of its own. These tests
// are about the tab around it — what it loads, what it refuses, and what it
// saves — so it is replaced with a marker.
mock.module("../editor/CodeEditor", () => ({
  default: (props: EditorProps) => {
    editorProps = props;
    return <pre data-testid="editor">{props.value}</pre>;
  },
}));

const { default: WorkspaceFileEditor } = await import("./WorkspaceFileEditor");

const KEY = draftKey("ws-1", "wr-1", "src/a.ts");
const settle = () => new Promise((resolve) => setTimeout(resolve, 50));

let unmount: (() => void) | null = null;

beforeEach(() => {
  resetDrafts();
  resetEditorPlaces();
  resetEditorPreviews();
  editorProps = null;
  saved = [];
  filesByPath = {};
  worktreeFile = null;
  conflictOnSave = false;
  loadError = null;
  file = fileOf("src/a.ts", "const a = 1;\n", HASH_A);
});

afterEach(() => {
  unmount?.();
  unmount = null;
});

const mount = async () => {
  const mounted = await mountForInteraction(
    <WorkspaceFileEditor workspaceId="ws-1" repoId="wr-1" path="src/a.ts" />,
  );
  unmount = mounted.unmount;
  return mounted.host;
};

/**
 * Mounts the editor under a wrapper that owns `path`, so a test can point the
 * same component at another file — what a tab switch does when the caller has
 * not keyed the editor. The component has to survive that on its own.
 */
let showFile: ((path: string) => void) | null = null;

function SwitchableEditor() {
  const [path, setPath] = useState("src/a.ts");
  showFile = setPath;
  return <WorkspaceFileEditor workspaceId="ws-1" repoId="wr-1" path={path} />;
}

const mountSwitchable = async () => {
  const mounted = await mountForInteraction(<SwitchableEditor />);
  unmount = mounted.unmount;
  return mounted.host;
};

const switchTo = async (path: string) => {
  showFile?.(path);
  await settle();
};

const editorText = (host: HTMLElement) => host.querySelector('[data-testid="editor"]')?.textContent;

const button = (host: HTMLElement, label: string) =>
  [...host.querySelectorAll("button")].find((b) => b.textContent?.startsWith(label));

describe("WorkspaceFileEditor", () => {
  it("shows the file's contents", async () => {
    const host = await mount();
    expect(host.querySelector('[data-testid="editor"]')?.textContent).toBe("const a = 1;\n");
  });

  it("shows a draft instead of what is on disk, and marks the file dirty", async () => {
    setDraft(KEY, { text: "const a = 2;\n", baseHash: HASH_A });
    const host = await mount();
    expect(host.querySelector('[data-testid="editor"]')?.textContent).toBe("const a = 2;\n");
    expect(button(host, "Revert")).not.toBeUndefined();
  });

  it("saves the draft against the hash the file was read with", async () => {
    setDraft(KEY, { text: "const a = 2;\n", baseHash: HASH_A });
    const host = await mount();

    button(host, "Save")?.click();
    await settle();

    expect(saved).toEqual([{ path: "src/a.ts", content: "const a = 2;\n", expectedHash: HASH_A }]);
    expect(getDraft(KEY)).toBeNull();
  });

  it("leaves Save inert with nothing edited", async () => {
    const host = await mount();
    expect(button(host, "Save")?.disabled).toBe(true);
  });

  it("keeps the edits and explains when a save is refused", async () => {
    setDraft(KEY, { text: "const a = 2;\n", baseHash: HASH_A });
    conflictOnSave = true;
    const host = await mount();

    button(host, "Save")?.click();
    await settle();

    expect(host.textContent).toContain("changed on disk after you opened it");
    expect(getDraft(KEY)?.text).toBe("const a = 2;\n");
  });

  it("throws the draft away on revert", async () => {
    setDraft(KEY, { text: "const a = 2;\n", baseHash: HASH_A });
    const host = await mount();

    button(host, "Revert")?.click();
    await settle();

    expect(getDraft(KEY)).toBeNull();
    expect(host.querySelector('[data-testid="editor"]')?.textContent).toBe("const a = 1;\n");
  });

  it("shows a markdown file rendered when asked, unsaved edits included", async () => {
    const key = draftKey("ws-1", "wr-1", "docs/plan.md");
    file = fileOf("docs/plan.md", "# Plan\n", HASH_A);
    setDraft(key, { text: '# Edited\n\n<b id="raw">x</b>\n', baseHash: HASH_A });
    setEditorPreview(key, true);
    const mounted = await mountForInteraction(
      <WorkspaceFileEditor workspaceId="ws-1" repoId="wr-1" path="docs/plan.md" />,
    );
    unmount = mounted.unmount;
    const { host } = mounted;
    await waitFor(() => host.querySelector("h1")?.textContent === "Edited", "the preview");
    expect(host.querySelector("#raw")).toBeNull();
    expect(editorText(host)).toBeUndefined();

    button(host, "Edit")?.click();
    await waitFor(() => editorText(host)?.startsWith("# Edited") === true, "the source");
  });

  it("saves from the preview on Cmd+S and no other key", async () => {
    const key = draftKey("ws-1", "wr-1", "docs/plan.md");
    // The file moved on after the edit started. The save has to carry the hash
    // the edit started from, or it would replace the newer version unnoticed.
    file = fileOf("docs/plan.md", "# Agent\n", HASH_B);
    setDraft(key, { text: "# Mine\n", baseHash: HASH_A });
    setEditorPreview(key, true);
    const mounted = await mountForInteraction(
      <WorkspaceFileEditor workspaceId="ws-1" repoId="wr-1" path="docs/plan.md" />,
    );
    unmount = mounted.unmount;
    const { host } = mounted;
    await waitFor(() => host.querySelector("h1")?.textContent === "Mine", "the preview");
    /** Presses a key in the preview; true when the editor took it. */
    const press = (init: KeyboardEventInit) => {
      const event = new KeyboardEvent("keydown", { ...init, bubbles: true, cancelable: true });
      host.querySelector("h1")?.dispatchEvent(event);
      return event.defaultPrevented;
    };

    expect(press({ key: "s" })).toBe(false);
    expect(press({ key: "a", metaKey: true })).toBe(false);
    expect(saved).toEqual([]);

    expect(press({ key: "s", metaKey: true })).toBe(true);
    await waitFor(() => saved.length === 1, "the save");
    expect(saved).toEqual([{ path: "docs/plan.md", content: "# Mine\n", expectedHash: HASH_A }]);
    await waitFor(() => getDraft(key) === null, "the draft to clear");
  });

  it("leaves Cmd+S to the source editor while it is showing", async () => {
    setDraft(KEY, { text: "const a = 2;\n", baseHash: HASH_A });
    const host = await mount();
    await waitFor(() => editorText(host) === "const a = 2;\n", "the source");
    const event = new KeyboardEvent("keydown", {
      key: "s",
      metaKey: true,
      bubbles: true,
      cancelable: true,
    });
    host.querySelector('[data-testid="editor"]')?.dispatchEvent(event);
    expect(event.defaultPrevented).toBe(false);
    expect(saved).toEqual([]);
  });

  it("offers no preview for a file that isn't markdown", async () => {
    setEditorPreview(KEY, true);
    const host = await mount();
    await waitFor(() => editorText(host) === "const a = 1;\n", "the source");
    expect(button(host, "Preview")).toBeUndefined();
  });

  it("describes a binary file rather than opening an editor on it", async () => {
    file = {
      path: "logo.png",
      content: null,
      unreadable: "binary",
      hash: "c".repeat(64),
      size: 42,
    };
    const host = await mount();
    expect(host.textContent).toContain("This is a binary file.");
    expect(host.querySelector('[data-testid="editor"]')).toBeNull();
  });

  it("shows the file it was pointed at, not the one it was showing", async () => {
    filesByPath = {
      "src/a.ts": fileOf("src/a.ts", "AAA\n", HASH_A),
      "src/b.ts": fileOf("src/b.ts", "BBB\n", HASH_B),
    };
    const host = await mountSwitchable();

    await switchTo("src/b.ts");

    expect(host.querySelector('[data-testid="editor"]')?.textContent).toBe("BBB\n");
  });

  it("drops a conflict raised on the file it has left", async () => {
    filesByPath = {
      "src/a.ts": fileOf("src/a.ts", "AAA\n", HASH_A),
      "src/b.ts": fileOf("src/b.ts", "BBB\n", HASH_B),
    };
    setDraft(draftKey("ws-1", "wr-1", "src/a.ts"), { text: "MINE\n", baseHash: HASH_A });
    conflictOnSave = true;
    const host = await mountSwitchable();
    await waitFor(() => editorText(host) === "MINE\n", "src/a.ts's draft to load");
    button(host, "Save")?.click();
    await waitFor(
      () => host.textContent?.includes("changed on disk after you opened it") === true,
      "the conflict to show",
    );

    conflictOnSave = false;
    showFile?.("src/b.ts");
    await waitFor(() => editorText(host) === "BBB\n", "src/b.ts to load");

    expect(host.textContent).not.toContain("changed on disk after you opened it");
  });

  it("overwrites with the buffer of the file on screen", async () => {
    // The hash guard cannot catch a save that carries another file's *content*:
    // re-reading for the current hash makes such a write look entirely valid.
    filesByPath = {
      "src/a.ts": fileOf("src/a.ts", "AAA\n", HASH_A),
      "src/b.ts": fileOf("src/b.ts", "BBB\n", HASH_B),
    };
    setDraft(draftKey("ws-1", "wr-1", "src/b.ts"), { text: "B EDITED\n", baseHash: HASH_B });
    const host = await mountSwitchable();
    await switchTo("src/b.ts");

    conflictOnSave = true;
    button(host, "Save")?.click();
    await settle();
    conflictOnSave = false;
    [...host.querySelectorAll("button")]
      .find((b) => b.textContent === "Overwrite with mine")
      ?.click();
    await settle();

    expect(saved).toEqual([{ path: "src/b.ts", content: "B EDITED\n", expectedHash: HASH_B }]);
  });

  it("overwrites a file in a second worktree against that worktree's copy", async () => {
    worktreeFile = fileOf("src/a.ts", "WORKTREE\n", HASH_B);
    setDraft(draftKey("ws-1", "wr-1", "src/a.ts", "/ws/second"), {
      text: "MINE\n",
      baseHash: HASH_A,
    });
    const mounted = await mountForInteraction(
      <WorkspaceFileEditor
        workspaceId="ws-1"
        repoId="wr-1"
        path="src/a.ts"
        worktree="/ws/second"
      />,
    );
    unmount = mounted.unmount;
    const { host } = mounted;
    await waitFor(() => button(host, "Overwrite with mine") !== undefined, "the conflict to show");

    button(host, "Overwrite with mine")?.click();
    await waitFor(() => saved.length === 1, "the save");

    expect(saved).toEqual([
      { path: "src/a.ts", content: "MINE\n", expectedHash: HASH_B, worktree: "/ws/second" },
    ]);
  });

  it("keeps a save from running twice against the same base hash", async () => {
    setDraft(KEY, { text: "const a = 2;\n", baseHash: HASH_A });
    const host = await mountSwitchable();

    button(host, "Save")?.click();
    button(host, "Save")?.click();
    await settle();

    expect(saved.length).toBe(1);
  });

  it("keeps what was typed while the save was in flight", async () => {
    setDraft(KEY, { text: "const a = 2;\n", baseHash: HASH_A });
    const host = await mountSwitchable();

    button(host, "Save")?.click();
    // A keystroke lands before the write returns.
    setDraft(KEY, { text: "const a = 3;\n", baseHash: HASH_A });
    await settle();

    expect(getDraft(KEY)?.text).toBe("const a = 3;\n");
  });

  it("warns when the buffer outlived the tab and the file moved underneath", async () => {
    // The tab was closed with an edit in it; the agent rewrote the file; the tab
    // is reopened. Nothing about a fresh read would refuse the save — its hash
    // matches disk — so the file having moved has to be noticed here.
    setDraft(KEY, { text: "MINE\n", baseHash: HASH_A });
    file = fileOf("src/a.ts", "AGENT WROTE THIS\n", HASH_B);

    const host = await mount();

    expect(host.textContent).toContain("changed on disk after you opened it");
    expect(getDraft(KEY)?.text).toBe("MINE\n");
  });

  it("saves against what the edit started from, not the latest read", async () => {
    setDraft(KEY, { text: "MINE\n", baseHash: HASH_A });
    file = fileOf("src/a.ts", "AGENT WROTE THIS\n", HASH_B);
    const host = await mount();

    button(host, "Save")?.click();
    await settle();

    // HASH_A, so the server refuses it. Sending HASH_B would be accepted and
    // would drop the agent's work with no warning anywhere.
    expect(saved).toEqual([{ path: "src/a.ts", content: "MINE\n", expectedHash: HASH_A }]);
  });

  it("leaves a clean reopened file alone", async () => {
    // No buffer, so a file that changed while the tab was closed is just the
    // file — nothing to warn about.
    file = fileOf("src/a.ts", "AGENT WROTE THIS\n", HASH_B);

    const host = await mount();

    expect(host.textContent).not.toContain("changed on disk after you opened it");
  });

  it("reopens the editor where it was left", async () => {
    const place: EditorPlace = { selection: EditorSelection.single(6), scrollSnapshot: null };
    await mount();
    editorProps?.onPlaceChange?.(place);
    unmount?.();

    await mount();

    expect(editorProps?.initialPlace).toBe(place);
  });

  it("keeps one file's place out of another file's editor", async () => {
    filesByPath = {
      "src/a.ts": fileOf("src/a.ts", "AAA\n", HASH_A),
      "src/b.ts": fileOf("src/b.ts", "BBB\n", HASH_B),
    };
    const placeInA: EditorPlace = { selection: EditorSelection.single(2), scrollSnapshot: null };
    await mountSwitchable();
    editorProps?.onPlaceChange?.(placeInA);

    await switchTo("src/b.ts");
    expect(editorProps?.initialPlace).toBeNull();
    editorProps?.onPlaceChange?.({ selection: EditorSelection.single(3), scrollSnapshot: null });

    await switchTo("src/a.ts");
    expect(editorProps?.initialPlace).toBe(placeInA);
  });

  it("reports a file it could not read", async () => {
    loadError = "load file failed: not found";
    const host = await mount();
    expect(host.textContent).toContain("load file failed: not found");
  });
});
