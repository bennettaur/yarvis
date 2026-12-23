import { ensureOk, sidecarFetch } from "./api";

/** Something Yarvis suggested would help it, waiting for an answer or kept as an idea. */
export interface ImprovementSuggestion {
  id: string;
  /** "tool" is one Yarvis doesn't have; accepting it only keeps the idea. */
  kind: "specialist" | "improvement" | "tool";
  title: string;
  reason: string;
  /** The chat behind it had read text other people wrote. */
  fromOutsideContent: boolean;
  suggestedBy: "chat" | "heads-down";
  status: "pending" | "accepted";
  createdAt: string;
  /** For a specialist: the whole file accepting it writes, and where. */
  file: { path: string; content: string } | null;
}

export const IMPROVEMENTS_KEY = "improvements";

export async function listImprovements(): Promise<ImprovementSuggestion[]> {
  const res = await sidecarFetch("/api/improvements");
  await ensureOk(res, "loading suggestions");
  return (await res.json()).suggestions;
}

async function answer(id: string, action: "accept" | "dismiss", body: object): Promise<void> {
  const res = await sidecarFetch(`/api/improvements/${id}/${action}`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  await ensureOk(res, `${action} suggestion`);
}

/** Sends back the file that was on screen; the server saves nothing else. */
export const acceptImprovement = (suggestion: ImprovementSuggestion) =>
  answer(suggestion.id, "accept", { file: suggestion.file?.content });

export const dismissImprovement = (id: string) => answer(id, "dismiss", {});
