// Types and thin invoke wrappers for work items (FOR-37).
import { invoke } from "@tauri-apps/api/core";

/** `review` means a run ended (however it ended). Only the human accepts or rejects. */
export type WorkItemState = "open" | "running" | "review" | "accepted" | "rejected";

export type WorkItem = {
  id: number;
  employee_id: number;
  project_id: number;
  title: string;
  /** Empty in lists; `getWorkItem` carries it. */
  description: string;
  state: WorkItemState;
  created_at: number;
  updated_at: number;
  /** Newest run. `get_run` on it gives the evidence: state, reason, branch, changed files. */
  run_id: number | null;
};

export const createWorkItem = (employeeId: number, title: string, description: string) =>
  invoke<WorkItem>("create_work_item", { employeeId, title, description });

export const getWorkItem = (id: number) => invoke<WorkItem>("get_work_item", { id });

/** Newest first, at most 50. */
export const listWorkItems = (projectId: number, employeeId: number | null = null) =>
  invoke<WorkItem[]>("list_work_items", { projectId, employeeId });

/** Resolves to the started run. `null` uses the role's default mode; `full_access` is refused. */
export const startWorkItem = (id: number, permissionMode: "supervised" | "auto_edits" | null = null) =>
  invoke<{ id: number; work_item_id: number | null }>("start_work_item", { id, permissionMode });

/** Records the verdict only: nothing is merged, pushed or deleted. */
export const acceptWorkItem = (id: number) => invoke<WorkItem>("accept_work_item", { id });

export const rejectWorkItem = (id: number) => invoke<WorkItem>("reject_work_item", { id });

/** Deletes only the task record; runs and result branches stay. Refused while it runs. */
export const deleteWorkItem = (id: number) => invoke<WorkItem>("delete_work_item", { id });
