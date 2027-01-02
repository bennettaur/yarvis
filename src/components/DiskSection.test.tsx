import { afterAll, afterEach, beforeEach, describe, expect, it, spyOn } from "bun:test";
import { createElement } from "react";
import type { BuildFolderScan, DiskStatus } from "../lib/disk";
import * as disk from "../lib/disk";
import type { Settings } from "../lib/settings";
import * as settingsApi from "../lib/settings";
import { mountForInteraction, waitFor } from "../test/render";
import DiskSection from "./DiskSection";

const GB = 1e9;

function settings(overrides: Partial<Settings> = {}): Settings {
  return {
    diskWarningFreeGb: null,
    diskCriticalFreeGb: null,
    defaultDiskWarningFreeGb: 100,
    defaultDiskCriticalFreeGb: 25,
    sharedCargoTargetDir: null,
    ...overrides,
  } as Settings;
}

const STATUS: DiskStatus = {
  volumes: [
    { path: "/Users/me/dev/yarvis-workspaces", availableBytes: 42 * GB, totalBytes: 926 * GB },
  ],
  thresholds: { warningBytes: 100 * GB, criticalBytes: 25 * GB },
  level: "warning",
};

const SCAN: BuildFolderScan = {
  folders: [
    {
      workspaceId: "w-done",
      workspaceName: "Old fix",
      workspaceStatus: "archived",
      cleanReason: "archived",
      path: "/ws/old-fix/repo/target",
      kind: "cargo",
      bytes: 30 * GB,
    },
    {
      workspaceId: "w-busy",
      workspaceName: "Live work",
      workspaceStatus: "active",
      cleanReason: null,
      path: "/ws/live/repo/target",
      kind: "cargo",
      bytes: 20 * GB,
    },
  ],
  sharedCargoTarget: null,
};

let stored: Settings;
const cleaned: string[][] = [];
let confirmAnswer = true;
const realConfirm = window.confirm;

const spies = [
  spyOn(settingsApi, "getSettings").mockImplementation(async () => stored),
  spyOn(settingsApi, "setDiskThresholds").mockImplementation(async (warning, critical) => {
    if (critical !== null && warning !== null && critical > warning) {
      throw new Error("the critical threshold must not be above the warning one");
    }
    stored = { ...stored, diskWarningFreeGb: warning, diskCriticalFreeGb: critical };
    return stored;
  }),
  spyOn(settingsApi, "setSharedCargoTargetDir").mockImplementation(async (value) => {
    stored = { ...stored, sharedCargoTargetDir: value };
    return stored;
  }),
  spyOn(disk, "getDiskStatus").mockImplementation(async () => STATUS),
  spyOn(disk, "scanBuildFolders").mockImplementation(async () => SCAN),
  spyOn(disk, "cleanBuildFolders").mockImplementation(async (ids) => {
    cleaned.push(ids);
    return {
      removed: [{ path: "/ws/old-fix/repo/target", bytes: 30 * GB }],
      skipped: [],
      errors: [],
      freedBytes: 30 * GB,
    };
  }),
];

let unmount: (() => void) | null = null;

async function mount(): Promise<HTMLElement> {
  const mounted = await mountForInteraction(createElement(DiskSection));
  unmount = mounted.unmount;
  await waitFor(
    () => mounted.host.textContent?.includes("42.0 GB free") ?? false,
    "the status to load",
  );
  return mounted.host;
}

function field(host: HTMLElement, label: string): HTMLInputElement {
  const input = host.querySelector(`input[aria-label="${label}"]`);
  if (!input) throw new Error(`no ${label} field`);
  return input as HTMLInputElement;
}

function type(input: HTMLInputElement, value: string) {
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set?.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
}

function click(host: HTMLElement, startsWith: string) {
  const button = [...host.querySelectorAll("button")].find((b) =>
    b.textContent?.startsWith(startsWith),
  );
  if (!button) throw new Error(`no ${startsWith} button`);
  (button as HTMLButtonElement).click();
}

const outcome = (host: HTMLElement) =>
  waitFor(
    () => host.querySelector(".text-red-400:not(li), .text-emerald-400") !== null,
    "an outcome",
  );

beforeEach(() => {
  stored = settings();
  cleaned.length = 0;
  confirmAnswer = true;
  window.confirm = () => confirmAnswer;
});

afterEach(() => {
  unmount?.();
  unmount = null;
});

afterAll(() => {
  for (const spy of spies) spy.mockRestore();
  window.confirm = realConfirm;
});

describe("DiskSection", () => {
  it("shows free space and the default thresholds as placeholders", async () => {
    const host = await mount();
    expect(host.textContent).toContain("42.0 GB free of 926.0 GB");
    expect(field(host, "Warn below (GB)").placeholder).toBe("100");
    expect(field(host, "Pause agents below (GB)").placeholder).toBe("25");
  });

  it("loads the stored values into the fields", async () => {
    stored = settings({
      diskWarningFreeGb: 80,
      diskCriticalFreeGb: 10,
      sharedCargoTargetDir: "/stored",
    });
    const host = await mount();
    await waitFor(() => field(host, "Warn below (GB)").value === "80", "the thresholds to load");
    expect(field(host, "Pause agents below (GB)").value).toBe("10");
    expect(field(host, "Shared Cargo build folder").value).toBe("/stored");
  });

  it("saves typed thresholds, and blank as the default", async () => {
    const host = await mount();
    type(field(host, "Warn below (GB)"), "80");
    click(host, "Save thresholds");
    await outcome(host);
    expect(settingsApi.setDiskThresholds).toHaveBeenLastCalledWith(80, null);
    expect(host.textContent).toContain("Saved.");
  });

  it("refuses a fractional threshold without saving", async () => {
    const host = await mount();
    const calls = (settingsApi.setDiskThresholds as ReturnType<typeof spyOn>).mock.calls.length;
    type(field(host, "Pause agents below (GB)"), "2.5");
    click(host, "Save thresholds");
    await outcome(host);
    expect(host.textContent).toContain("whole number of GB");
    expect((settingsApi.setDiskThresholds as ReturnType<typeof spyOn>).mock.calls.length).toBe(
      calls,
    );
  });

  it("surfaces the server's refusal", async () => {
    const host = await mount();
    type(field(host, "Warn below (GB)"), "5");
    type(field(host, "Pause agents below (GB)"), "20");
    click(host, "Save thresholds");
    await outcome(host);
    expect(host.textContent).toContain("must not be above the warning one");
  });

  it("saves the shared Cargo folder, and a blank field turns it off", async () => {
    stored = settings({ sharedCargoTargetDir: "/old" });
    const host = await mount();
    type(field(host, "Shared Cargo build folder"), "  ");
    click(host, "Save folder");
    await outcome(host);
    expect(settingsApi.setSharedCargoTargetDir).toHaveBeenLastCalledWith(null);
  });

  it("keeps what is typed in the Cargo folder when the thresholds are saved", async () => {
    const host = await mount();
    type(field(host, "Shared Cargo build folder"), "/typed");
    click(host, "Save thresholds");
    await outcome(host);
    expect(field(host, "Shared Cargo build folder").value).toBe("/typed");
  });

  it("keeps the typed thresholds when the Cargo folder is saved", async () => {
    const host = await mount();
    type(field(host, "Warn below (GB)"), "80");
    type(field(host, "Pause agents below (GB)"), "10");
    click(host, "Save folder");
    await outcome(host);
    expect(field(host, "Warn below (GB)").value).toBe("80");
    expect(field(host, "Pause agents below (GB)").value).toBe("10");
  });

  it("drops the scanned list when a cleanup fails", async () => {
    (disk.cleanBuildFolders as ReturnType<typeof spyOn>).mockImplementationOnce(async () => {
      throw new Error("the cleanup timed out");
    });
    const host = await mount();
    click(host, "Scan build folders");
    await waitFor(() => host.textContent?.includes("Old fix") ?? false, "the scan");
    const reads = (disk.getDiskStatus as ReturnType<typeof spyOn>).mock.calls.length;
    click(host, "Clean 1 build folder");
    await waitFor(() => host.textContent?.includes("the cleanup timed out") ?? false, "the error");
    expect((disk.getDiskStatus as ReturnType<typeof spyOn>).mock.calls.length).toBe(reads + 1);
    await waitFor(() => !host.textContent?.includes("Old fix"), "the old list to go");
  });

  it("cleans only the workspaces the scan marked cleanable, after confirming", async () => {
    const host = await mount();
    click(host, "Scan build folders");
    await waitFor(() => host.textContent?.includes("Old fix") ?? false, "the scan");
    expect(host.textContent).toContain("Live work");
    expect(host.textContent).toContain(
      "Clean 1 build folder of archived or merged workspaces (30.0 GB)",
    );

    click(host, "Clean 1 build folder");
    await waitFor(
      () => host.textContent?.includes("Removed 1 build folder,") ?? false,
      "the cleanup",
    );
    expect(cleaned).toEqual([["w-done"]]);
  });

  it("deletes nothing when the confirmation is declined", async () => {
    const host = await mount();
    click(host, "Scan build folders");
    await waitFor(() => host.textContent?.includes("Old fix") ?? false, "the scan");
    confirmAnswer = false;
    click(host, "Clean 1 build folder");
    expect(cleaned).toEqual([]);
  });
});
