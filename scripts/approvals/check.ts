#!/usr/bin/env bun
/**
 * Run by `.github/workflows/signed-approval.yml` when a signed approval is
 * posted on a pull request. If the signature is good, sets the "Signed
 * approval" status on the commit it covers. A push makes a new head with no
 * status, so nothing has to take one back.
 *
 * A bad approval sets no status at all: anyone can post one, and a failure
 * would replace the success a real approval had set.
 *
 * Env: GH_TOKEN (of the app that sets the status), GH_REPO, GITHUB_EVENT_PATH.
 */

import { readFileSync } from "node:fs";
import { join } from "node:path";
import { ghApi } from "../verify/exec.ts";
import { type ApprovalKey, checkApproval, parseKeys, Refused } from "./approval.ts";

const STATUS_CONTEXT = "Signed approval";
const KEY_FILE = join(import.meta.dir, "../../.github/approval-keys.json");

export interface CommentEvent {
  issue: { number: number };
  comment: { body: string; created_at: string; html_url: string };
  repository: { full_name: string; default_branch: string };
}

type Decision =
  | {
      sha: string;
      status: { state: "success"; context: string; description: string; target_url: string };
    }
  | { refused: string };

/** The status to set for a comment, or why to set none. */
export function decide(event: CommentEvent, keys: ApprovalKey[]): Decision {
  try {
    const { statement, key } = checkApproval(event.comment.body, keys, {
      repo: event.repository.full_name,
      pr: event.issue.number,
      defaultBranch: event.repository.default_branch,
      createdAt: event.comment.created_at,
    });
    return {
      sha: statement.head,
      status: {
        state: "success",
        context: STATUS_CONTEXT,
        // GitHub rejects a description over 140 characters.
        description: `Approved with the security key "${key.name}"`.slice(0, 140),
        target_url: event.comment.html_url,
      },
    };
  } catch (error) {
    if (error instanceof Refused) return { refused: error.message };
    throw error;
  }
}

/** Checks one comment and sets the status it earned, if any. */
export function handle(event: CommentEvent, keys: ApprovalKey[], api: typeof ghApi) {
  const decision = decide(event, keys);
  if ("refused" in decision) {
    console.info(`[approval] not counted: ${decision.refused}`);
    return;
  }
  api(`repos/{owner}/{repo}/statuses/${decision.sha}`, ["-X", "POST"], decision.status);
  console.info(`[approval] set "${STATUS_CONTEXT}" on ${decision.sha}`);
}

if (import.meta.main) {
  const path = process.env.GITHUB_EVENT_PATH;
  if (!path) throw new Error("GITHUB_EVENT_PATH isn't set");
  const keys = parseKeys(readFileSync(KEY_FILE, "utf8"));
  handle(JSON.parse(readFileSync(path, "utf8")), keys, ghApi);
}
