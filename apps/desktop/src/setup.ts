// First-run setup (FOR-47): typed invoke wrappers and constants.
import { invoke } from "@tauri-apps/api/core";

/**
 * - `ready`: found and working, or logged in.
 * - `not_installed`: not found on PATH (OpenCode: nor in its usual install folders, nor at
 *   `FORJA_OPENCODE_PATH`).
 * - `not_working`: installed but failed, timed out or answered something unexpected.
 * - `not_logged_in`: OpenCode works but no provider is configured.
 * - `unknown`: the login cannot be checked because OpenCode is missing or not working.
 */
export type SetupReason = "ready" | "not_installed" | "not_working" | "not_logged_in" | "unknown";

export type ToolCheck = { reason: SetupReason; path: string | null; version: string | null };

export type SetupStatus = {
  git: ToolCheck;
  opencode: ToolCheck;
  /** "ready", "not_logged_in" or "unknown". */
  opencode_login: SetupReason;
};

/** Official download pages, opened by `openDownloadPage`. Keep in sync with lib.rs. */
export const DOWNLOAD_PAGES = {
  git: "https://git-scm.com/downloads/win",
  opencode: "https://opencode.ai/terminal",
} as const;

export type SetupTool = keyof typeof DOWNLOAD_PAGES;

/**
 * Takes up to about 5 s on a cold check (OpenCode starts twice); cached by the daemon for 15 s.
 * Pass `refresh: true` after the user installed something or logged in.
 */
export const getSetupStatus = (refresh = false) =>
  invoke<SetupStatus>("get_setup_status", { refresh });

/** Opens `opencode auth login` in a new console window; the user completes it there. */
export const openOpencodeLogin = () => invoke<void>("open_opencode_login");

/** Opens the official download page in the default browser. */
export const openDownloadPage = (tool: SetupTool) => invoke<void>("open_download_page", { tool });

/** Native folder picker; `null` when the user cancels. */
export const pickProjectFolder = (title: string) =>
  invoke<string | null>("pick_project_folder", { title });

/**
 * Human action only: makes the folder a Git repository with one commit of its files (author
 * "Forja", no hooks). Resolves to the canonical path; then call `add_project` with it.
 */
export const initRepository = (path: string) => invoke<string>("init_repository", { path });
