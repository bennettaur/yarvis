import { ensureOk, sidecarFetch } from "./api";
import type { AttentionNavTarget } from "./attention";

/** What came of a problem a check raised, mirroring the server's `Outcome`. */
export type ReportOutcome = "real" | "rejected" | "ignored" | "notOpened" | "unknown";

export interface ReportEntry {
  id: string;
  periodStart: string;
  periodEnd: string;
  /** The days a scheduled report covers, the end not included; null for one made by hand. */
  startDate: string | null;
  endDate: string | null;
  openedAt: string | null;
}

export type CheckTally = { section: string; label: string } & Record<ReportOutcome, number>;

export interface ReportItem {
  section: string;
  title: string;
  path: string | null;
  line: number | null;
  /** The label of one of the report's `prs`. */
  pr: string;
  outcome: ReportOutcome;
}

export interface Agreement {
  label: string;
  answered: number;
  agreed: number;
  /** Null when there are too few answers for one. */
  percent: number | null;
  tooHigh: number;
  tooLow: number;
}

export interface VerificationReportDetail {
  id: string;
  summary: string;
  prs: { label: string; target: AttentionNavTarget }[];
  checks: CheckTally[];
  silentChecks: string[];
  /** Checks that didn't finish on some commit. */
  failedChecks: string[];
  items: ReportItem[];
  agreement: Agreement[];
  reasons: { check: string; pr: string; title: string; reason: string }[];
  /** The user's PR comments where the report showed nothing. */
  missed: { pr: string; path: string; line: number | null; comment: string }[];
  /** The user's own PRs the checks ran on in the period, or with a comment below. */
  ownPrs?: { label: string; target: AttentionNavTarget }[];
  /** What other people and bots wrote on them where the report showed nothing. */
  reviewersFound?: {
    pr: string;
    author: string;
    path: string;
    line: number | null;
    comment: string;
  }[];
  /** The PRs whose comments couldn't all be read, by label. */
  commentsUnread: string[];
  /** The providers that couldn't say who the user is: "GitHub", "Azure DevOps". */
  accountsUnread: string[];
  suggestions: ReportSuggestions;
}

export interface ReportSuggestion {
  id: string;
  title: string;
  change: string;
  /** What supports it, as counted by the server. */
  evidence: string | null;
  /** The user sent it to a workspace. */
  started: boolean;
  /** Null until started, and once that workspace is deleted. */
  workspaceId: string | null;
}

export interface ReportSuggestions {
  state: "tooFewAnswers" | "running" | "failed" | "done";
  error: string | null;
  /** How many the user isn't shown, by why. */
  leftOut: { named: number; repeated: number; unsupported: number; overLimit: number };
  /** What the run that wrote them cost, for information. */
  costUsd: number | null;
  items: ReportSuggestion[];
}

export type ReportSchedule = "off" | "weekly" | "biweekly";

const PATH = "/api/verification-reports";
export const REPORTS_KEY = "verification-reports";
export const reportKey = (id: string) => `${REPORTS_KEY}:${id}`;

export async function listReports(): Promise<ReportEntry[]> {
  const res = await sidecarFetch(PATH);
  await ensureOk(res, "loading reports");
  return (await res.json()).reports;
}

export async function getReport(id: string): Promise<VerificationReportDetail> {
  const res = await sidecarFetch(`${PATH}/${id}`);
  await ensureOk(res, "loading the report");
  return res.json();
}

/** Makes a report on the days up to today and returns its id. */
export async function makeReport(): Promise<string> {
  const res = await sidecarFetch(PATH, { method: "POST" });
  await ensureOk(res, "making a report");
  return (await res.json()).id;
}

export async function markReportOpened(id: string): Promise<void> {
  const res = await sidecarFetch(`${PATH}/${id}/opened`, { method: "POST" });
  await ensureOk(res, "marking the report as opened");
}

/** Reads the comments a report couldn't, and adds them to it. */
export async function readCommentsAgain(id: string): Promise<void> {
  const res = await sidecarFetch(`${PATH}/${id}/comments`, { method: "POST" });
  await ensureOk(res, "reading the comments");
}

/** Asks for a report's suggestions again, after a run that failed. */
export async function retrySuggestions(id: string): Promise<void> {
  const res = await sidecarFetch(`${PATH}/${id}/suggestions`, { method: "POST" });
  await ensureOk(res, "asking for suggestions");
}

/** Opens a workspace on Yarvis's repo for the ticked suggestions and returns its id. */
export async function startSuggestionSession(id: string, suggestionIds: string[]): Promise<string> {
  const res = await sidecarFetch(`${PATH}/${id}/session`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ suggestionIds }),
  });
  await ensureOk(res, "starting a session");
  return (await res.json()).workspaceId;
}

export async function getReportSchedule(): Promise<ReportSchedule> {
  const res = await sidecarFetch(`${PATH}/settings`);
  await ensureOk(res, "loading report settings");
  return (await res.json()).schedule;
}

export async function saveReportSchedule(schedule: ReportSchedule): Promise<ReportSchedule> {
  const res = await sidecarFetch(`${PATH}/settings`, {
    method: "PUT",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ schedule }),
  });
  await ensureOk(res, "saving report settings");
  return (await res.json()).schedule;
}
