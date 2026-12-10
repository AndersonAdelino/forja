// Types and thin invoke wrappers for the evidence gate (FOR-43). No UI yet (FOR-48).
import { invoke } from "@tauri-apps/api/core";

/**
 * One command Forja runs on every kept result of a project's tasks. Argv only, never a shell:
 * `program` is a bare name found on PATH (`cargo`, `pnpm`) or an absolute path. At most 6 per
 * project, names unique, at most 16 arguments of 1 KiB in total.
 */
export type CheckSpec = { name: string; program: string; args: string[] };

export type CheckStatus =
  | "pending"
  | "running"
  | "passed"
  | "failed"
  | "timed_out"
  | "could_not_start"
  | "interrupted";

export type CheckResult = CheckSpec & {
  /** Run by Forja itself: the secret scan. */
  builtin: boolean;
  status: CheckStatus;
  duration_ms: number | null;
  exit_code: number | null;
  /** Last 3 KiB of stdout and stderr, credential-like text masked. For the secret scan: what it found. */
  output: string;
};

/** `interrupted`: Forja stopped while checks ran; they are not rerun on their own. */
export type EvidenceState = "running" | "finished" | "interrupted";

export type Evidence = {
  run_id: number;
  state: EvidenceState;
  /** Why checks could not run at all, if so. */
  error: string | null;
  /** The secret scan first, then the project's checks in order. */
  checks: CheckResult[];
  created_at: number;
  updated_at: number;
};

export type DiffFile = {
  path: string;
  status: "added" | "modified" | "deleted" | "type_changed";
  /** `null` for a binary file. */
  additions: number | null;
  deletions: number | null;
  binary: boolean;
};

export type ResultDiff = {
  run_id: number;
  base_commit: string;
  head_commit: string;
  /** At most 100 entries; `total_files` counts all. */
  files: DiffFile[];
  total_files: number;
  additions: number;
  deletions: number;
  /** Unified diff, cut to fit (`patch_truncated`). Binary files show as "Binary files ... differ". */
  patch: string;
  patch_truncated: boolean;
};

export const getProjectChecks = (projectId: number) =>
  invoke<CheckSpec[]>("get_project_checks", { projectId });

/** Replaces the list (an empty one turns checks off). Resolves to the stored list. */
export const setProjectChecks = (projectId: number, checks: CheckSpec[]) =>
  invoke<CheckSpec[]>("set_project_checks", { projectId, checks });

/** Suggestions only: show them and let the human confirm with `setProjectChecks`. */
export const detectProjectChecks = (projectId: number) =>
  invoke<CheckSpec[]>("detect_project_checks", { projectId });

/**
 * Rejects (not found) until a task run that kept a result has ended, and for any other run.
 * While `state` is `running` the task stays in review; poll or watch `run_evidence` events.
 */
export const getEvidence = (runId: number) => invoke<Evidence>("get_evidence", { runId });

/** Rejects when the run has no kept result (nothing changed, or it was discarded). */
export const getResultDiff = (runId: number) => invoke<ResultDiff>("get_result_diff", { runId });
