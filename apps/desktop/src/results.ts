// Thin invoke wrappers for cleaning up kept run results (FOR-44). No UI yet.
import { invoke } from "@tauri-apps/api/core";
import type { Run } from "./RunResult";

/**
 * Kept results whose task was accepted or rejected, or that had no task. Oldest first, at
 * most 50, without file lists. Forja never merges an accepted result: merge it first.
 */
export const listCleanableResults = () => invoke<Run[]>("list_cleanable_results");

/**
 * Deletes the `forja/run-<id>` branches of these runs (1 to 50). Refused as a whole when one is
 * not in `listCleanableResults`. Resolves to the runs, now `discarded`.
 */
export const cleanResults = (ids: number[]) => invoke<Run[]>("clean_results", { ids });
