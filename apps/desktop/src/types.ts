// Daemon records the UI reads (forja-core).
export type Project = { id: number; name: string; path: string; created_at: number };

export type RunState = "starting" | "running" | "succeeded" | "failed" | "cancelled";

export type Run = {
  id: number;
  state: RunState;
  runtime: "fake" | "opencode";
  // Only fake runs have a scenario.
  scenario: { name: string } | null;
  exit_code: number | null;
  reason: string | null;
  created_at: number;
  updated_at: number;
  project_id: number | null;
  branch: string | null;
  worktree_path: string | null;
  result:
    | { status: "kept"; files: string[]; total_files: number }
    | { status: "no_changes" }
    | { status: "preserved"; error: string }
    | { status: "discarded" }
    | null;
  work_item_id: number | null;
};

export type DaemonEvent = { seq: number; event_type: string; payload_json: string; created_at: number };

export type Diagnostics = {
  version: string;
  daemon: {
    daemonVersion: string;
    processId: number;
    uptimeSeconds: number;
    privateBytes: number;
    workingSetBytes: number;
    cpuPercentSinceStart: number;
  };
  ipcLatencyMs: number;
  events: DaemonEvent[];
};

export const isActive = (run: Run) => run.state === "starting" || run.state === "running";
