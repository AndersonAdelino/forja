// Types and thin invoke wrappers for run permissions (FOR-32). No UI yet: FOR-33 builds it.
// What each mode does and does not protect is in docs/SECURITY.md.
import { invoke } from "@tauri-apps/api/core";

/** "supervised" is the default: every permission request waits for the human. */
export type PermissionMode = "supervised" | "auto_edits" | "full_access";

export type PermissionOption = {
  id: string;
  kind: "allow_once" | "allow_always" | "reject_once" | "reject_always" | string;
};

/** One tool call waiting for the human. The daemon denies it when `expires_in_ms` runs out. */
export type PendingPermission = {
  request_id: string;
  title: string;
  /** ACP tool kind: "edit", "execute", "other", ... */
  kind: string;
  paths: string[];
  options: PermissionOption[];
  expires_in_ms: number;
};

/** Journal event type (`DaemonEvent.event_type`) carrying decisions; payload is below. */
export const PERMISSION_EVENT = "run_permission";

export type PermissionEventPayload = {
  run_id: number;
  /** "mode" for the run's mode note, "auto" for decisions made on the spot. */
  request_id: string;
  title: string;
  kind: string;
  paths: string[];
  options: PermissionOption[];
  decision: "pending" | "allowed" | "denied" | "mode";
  /** "user", "timeout", "cancel", "run_ended", "limit", "no_prompt", "no_allow_option",
   * "mode:ask", "mode:auto_edits", "mode:full_access", or the mode name for decision "mode". */
  source: string;
};

export const listPendingPermissions = (runId: number) =>
  invoke<PendingPermission[]>("list_pending_permissions", { runId });

/** `allow: false` denies. `once: true` decides only this action. Rejects with a typed
 * daemon error text when the request is unknown, expired or already answered. */
export const answerPermission = (runId: number, requestId: string, allow: boolean, once: boolean) =>
  invoke<void>("answer_permission", { runId, requestId, allow, once });
