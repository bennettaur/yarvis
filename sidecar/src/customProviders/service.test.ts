import { afterEach, beforeEach, describe, expect, it } from "bun:test";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { withSection } from "../settings/store.ts";
import {
  type CustomProviderInput,
  createCustomProvider,
  deleteCustomProvider,
  getCustomProvider,
  listCustomProviders,
  updateCustomProvider,
} from "./service.ts";

let dir: string;
let originalPath: string | undefined;

beforeEach(async () => {
  dir = await mkdtemp(join(tmpdir(), "yarvis-custom-providers-"));
  originalPath = process.env.YARVIS_SETTINGS_PATH;
  process.env.YARVIS_SETTINGS_PATH = join(dir, "settings.json");
});

afterEach(async () => {
  if (originalPath === undefined) delete process.env.YARVIS_SETTINGS_PATH;
  else process.env.YARVIS_SETTINGS_PATH = originalPath;
  await rm(dir, { recursive: true, force: true });
});

const input: CustomProviderInput = {
  name: "litellm",
  baseUrl: "https://litellm.example.com/v1",
  apiKind: "openai",
  models: [{ id: "gpt-4o", capabilities: ["chat"] }],
  headerNames: ["X-Tenant"],
};

describe("customProviders/service", () => {
  it("lists an empty array initially", async () => {
    expect(await listCustomProviders()).toEqual([]);
  });

  it("lists providers sorted by name", async () => {
    await createCustomProvider({ ...input, name: "zeta" });
    await createCustomProvider({ ...input, name: "alpha" });
    await createCustomProvider({ ...input, name: "mike" });
    const names = (await listCustomProviders()).map((r) => r.name);
    expect(names).toEqual(["alpha", "mike", "zeta"]);
  });

  it("creates a provider with a generated id and timestamps", async () => {
    const row = await createCustomProvider(input);
    expect(row.id).toBeTruthy();
    expect(row.name).toBe("litellm");
    expect(row.createdAt).toBe(row.updatedAt);
    expect(new Date(row.createdAt).toString()).not.toBe("Invalid Date");
  });

  it("gets a provider by id", async () => {
    const row = await createCustomProvider(input);
    expect(await getCustomProvider(row.id)).toEqual(row);
  });

  it("reads a provider saved with bare model ids as chat models", async () => {
    await withSection<Record<string, unknown>, void>("customProviders", () => ({
      next: {
        legacy: {
          id: "legacy",
          ...input,
          models: ["gpt-4o"],
          createdAt: "2026-01-01T00:00:00.000Z",
          updatedAt: "2026-01-01T00:00:00.000Z",
        },
      },
      result: undefined,
    }));
    expect((await getCustomProvider("legacy"))?.models).toEqual([
      { id: "gpt-4o", capabilities: ["chat"] },
    ]);
    // An update that leaves the models alone still writes them back tagged.
    expect((await updateCustomProvider("legacy", { name: "renamed" }))?.models).toEqual([
      { id: "gpt-4o", capabilities: ["chat"] },
    ]);
  });

  it("drops unknown tags and skips entries it can't read, rather than failing the section", async () => {
    await withSection<Record<string, unknown>, void>("customProviders", () => ({
      next: {
        edited: {
          id: "edited",
          ...input,
          models: [
            { id: "gpt-4o", capabilities: ["chat", "telepathy"] },
            { id: "no-tags" },
            { capabilities: ["chat"] },
            null,
          ],
          createdAt: "2026-01-01T00:00:00.000Z",
          updatedAt: "2026-01-01T00:00:00.000Z",
        },
      },
      result: undefined,
    }));
    expect((await listCustomProviders())[0]?.models).toEqual([
      { id: "gpt-4o", capabilities: ["chat"] },
      { id: "no-tags", capabilities: [] },
    ]);
  });

  it("doesn't read a provider off the object prototype", async () => {
    await createCustomProvider(input);
    expect(await getCustomProvider("__proto__")).toBeNull();
    expect(await updateCustomProvider("constructor", { name: "x" })).toBeNull();
    expect(await deleteCustomProvider("__proto__")).toBe(false);
  });

  it("returns null getting an unknown id", async () => {
    expect(await getCustomProvider("does-not-exist")).toBeNull();
  });

  it("updates merges the patch and bumps updatedAt", async () => {
    const row = await createCustomProvider(input);
    await new Promise((resolve) => setTimeout(resolve, 2));
    const updated = await updateCustomProvider(row.id, {
      models: [{ id: "gpt-4o-mini", capabilities: ["chat"] }],
    });
    expect(updated).not.toBeNull();
    expect(updated?.models).toEqual([{ id: "gpt-4o-mini", capabilities: ["chat"] }]);
    expect(updated?.name).toBe(row.name);
    expect(updated?.createdAt).toBe(row.createdAt);
    expect(updated?.updatedAt).not.toBe(row.createdAt);
  });

  it("returns null updating an unknown id", async () => {
    expect(await updateCustomProvider("does-not-exist", { name: "x" })).toBeNull();
  });

  it("deletes a provider, returning true, then false for the same id", async () => {
    const row = await createCustomProvider(input);
    expect(await deleteCustomProvider(row.id)).toBe(true);
    expect(await deleteCustomProvider(row.id)).toBe(false);
    expect(await getCustomProvider(row.id)).toBeNull();
  });

  const writeHandEdited = (models: unknown) =>
    writeFile(
      process.env.YARVIS_SETTINGS_PATH!,
      JSON.stringify({
        customProviders: { p: { ...input, id: "p", createdAt: "x", updatedAt: "x", models } },
      }),
    );
  const handEditedModels = [
    "gpt-4o",
    { id: "gemini-4-argon", capabilities: ["chat"] },
    { name: "x" },
    7,
  ];

  it("keeps a hand-edited model object, tags and all, and drops what it can't read", async () => {
    await writeHandEdited(handEditedModels);
    expect((await getCustomProvider("p"))?.models).toEqual([
      { id: "gpt-4o", capabilities: ["chat"] },
      { id: "gemini-4-argon", capabilities: ["chat"] },
    ]);
    expect((await listCustomProviders())[0]?.models).toEqual([
      { id: "gpt-4o", capabilities: ["chat"] },
      { id: "gemini-4-argon", capabilities: ["chat"] },
    ]);
  });

  it("reads a hand-edited models value that isn't a list as no models", async () => {
    await writeHandEdited("gpt-4o");
    expect((await getCustomProvider("p"))?.models).toEqual([]);
  });

  it("saves the read models when an update leaves hand-edited models alone", async () => {
    await writeHandEdited(handEditedModels);
    const updated = await updateCustomProvider("p", { name: "renamed" });
    expect(updated?.models).toEqual([
      { id: "gpt-4o", capabilities: ["chat"] },
      { id: "gemini-4-argon", capabilities: ["chat"] },
    ]);
    expect((await getCustomProvider("p"))?.models).toEqual([
      { id: "gpt-4o", capabilities: ["chat"] },
      { id: "gemini-4-argon", capabilities: ["chat"] },
    ]);
  });

  it("finds no provider under an inherited key", async () => {
    await createCustomProvider(input);
    expect(await getCustomProvider("constructor")).toBeNull();
    expect(await updateCustomProvider("constructor", { name: "x" })).toBeNull();
  });
});
