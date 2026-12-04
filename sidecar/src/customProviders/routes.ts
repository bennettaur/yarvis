import { Hono } from "hono";
import { z } from "zod";
import type { Config } from "../config.ts";
import { UrlSafetyError, validateOutboundUrl } from "../lib/urlSafety.ts";
import { MODEL_CAPABILITIES } from "../llm/catalog.ts";
import { testProviderConnection, testProviderModel } from "./connectionTest.ts";
import {
  createCustomProvider,
  deleteCustomProvider,
  getCustomProvider,
  listCustomProviders,
  updateCustomProvider,
} from "./service.ts";

const apiKind = z.enum(["openai", "openai-chat", "anthropic", "ollama", "systemone"]);

/** RFC 7230 token characters, the legal set for HTTP header names. */
const HEADER_NAME = /^[A-Za-z0-9!#$%&'*+\-.^_`|~]+$/;
/**
 * Reserved header names the user must not be able to override on outbound
 * provider requests — preventing auth-bypass and request smuggling.
 */
const RESERVED_HEADER_NAMES = new Set([
  "authorization",
  "proxy-authorization",
  "cookie",
  "host",
  "content-length",
  "transfer-encoding",
  "connection",
]);

const headerName = z
  .string()
  .min(1)
  .max(64)
  .refine((v) => HEADER_NAME.test(v), "header name must match RFC 7230 token charset")
  .refine(
    (v) => !RESERVED_HEADER_NAMES.has(v.toLowerCase()),
    "header name is reserved and cannot be customised",
  );

/** No whitespace or control characters, which no model id has and which would split a log line. */
const modelId = z
  .string()
  .trim()
  .min(1)
  .max(256)
  .refine(
    (v) => !/\s/.test(v) && [...v].every((ch) => ch >= " "),
    "model id must not contain spaces or control characters",
  );

/** A bare id is read as a chat model, the same way a saved one is (see `withTaggedModels`). */
const models = z.array(
  z.union([
    modelId.transform((id) => ({ id, capabilities: ["chat" as const] })),
    z.object({ id: modelId, capabilities: z.array(z.enum(MODEL_CAPABILITIES)).min(1) }),
  ]),
);
const headerNames = z.array(headerName);

const baseUrl = z
  .string()
  .url()
  .max(2048)
  .superRefine((value, ctx) => {
    try {
      validateOutboundUrl(value, { allowLoopback: true });
    } catch (e) {
      ctx.addIssue({
        code: z.ZodIssueCode.custom,
        message: e instanceof UrlSafetyError ? e.message : "url is not allowed",
      });
    }
  });

/** Logged when a test fails, so no control characters that would split the line. */
const providerName = z
  .string()
  .min(1)
  .refine((v) => [...v].every((ch) => ch >= " "), "name must not contain control characters");

const createSchema = z.object({
  name: providerName,
  baseUrl,
  apiKind,
  models: models.default([]),
  headerNames: headerNames.default([]),
});

const updateSchema = z.object({
  name: providerName.optional(),
  baseUrl: baseUrl.optional(),
  apiKind: apiKind.optional(),
  models: models.optional(),
  headerNames: headerNames.optional(),
});

/**
 * Custom provider CRUD, mounted under /api/custom-providers. Rows live in
 * `~/.yarvis/settings.json`, so no database handle is needed. `config` carries
 * the saved credentials the connection tests send.
 */
export function createCustomProviderRoutes(config: Config): Hono {
  const router = new Hono();

  router.get("/", async (c) => c.json(await listCustomProviders()));

  router.get("/:id", async (c) => {
    const row = await getCustomProvider(c.req.param("id"));
    if (!row) return c.json({ error: "not found" }, 404);
    return c.json(row);
  });

  router.post("/", async (c) => {
    const body = await c.req.json().catch(() => null);
    const parsed = createSchema.safeParse(body);
    if (!parsed.success) return c.json({ error: parsed.error.flatten() }, 400);
    return c.json(await createCustomProvider(parsed.data), 201);
  });

  router.patch("/:id", async (c) => {
    const body = await c.req.json().catch(() => null);
    const parsed = updateSchema.safeParse(body);
    if (!parsed.success) return c.json({ error: parsed.error.flatten() }, 400);
    const row = await updateCustomProvider(c.req.param("id"), parsed.data);
    if (!row) return c.json({ error: "not found" }, 404);
    return c.json(row);
  });

  /** Whether the proxy answers with the saved URL and credentials, and which models it lists. */
  router.post("/:id/test", async (c) => {
    const row = await getCustomProvider(c.req.param("id"));
    if (!row) return c.json({ error: "not found" }, 404);
    return c.json(await testProviderConnection(config, row));
  });

  /** Sends one model a short prompt through the same path a chat turn takes. */
  router.post("/:id/test-model", async (c) => {
    const parsed = z.object({ model: modelId }).safeParse(await c.req.json().catch(() => null));
    if (!parsed.success) return c.json({ error: parsed.error.flatten() }, 400);
    const row = await getCustomProvider(c.req.param("id"));
    if (!row) return c.json({ error: "not found" }, 404);
    return c.json(await testProviderModel(config, row, parsed.data.model));
  });

  router.delete("/:id", async (c) => {
    const ok = await deleteCustomProvider(c.req.param("id"));
    if (!ok) return c.json({ error: "not found" }, 404);
    return c.body(null, 204);
  });

  return router;
}
