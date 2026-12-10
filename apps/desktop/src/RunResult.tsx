// What a finished run left behind, with discard. Used by the run detail and the task review.
import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import Confirm from "./Confirm";
import { readable } from "./Projects";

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

export const STATES: Record<RunState, string> = {
  starting: "Starting", running: "Running", succeeded: "Succeeded", failed: "Failed", cancelled: "Cancelled",
};

type Props = { run: Run; online: boolean; onDiscarded: (run: Run) => void };

export default function RunResult({ run, online, onDiscarded }: Props) {
  // The list omits file names; they are fetched for the run on screen only.
  const [changed, setChanged] = useState<{ id: number; files: string[] }>({ id: 0, files: [] });
  const [discarding, setDiscarding] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const keptId = run.result?.status === "kept" ? run.id : null;

  useEffect(() => {
    setDiscarding(false);
    setError("");
    if (keptId === null) return;
    invoke<Run>("get_run", { id: keptId })
      .then((full) => setChanged({ id: keptId, files: full.result?.status === "kept" ? full.result.files : [] }))
      .catch(() => setChanged({ id: 0, files: [] }));
  }, [keptId]);

  const discard = async () => {
    setBusy(true);
    setError("");
    try {
      onDiscarded(await invoke<Run>("discard_result", { id: run.id }));
    } catch (failure) {
      setError(readable(failure));
    }
    setDiscarding(false);
    setBusy(false);
  };

  const result = run.result;
  if (result?.status === "no_changes") return <p className="run-meta">No changes: the worktree and branch were removed.</p>;
  if (result?.status === "discarded") return <p className="run-meta">Result discarded: the branch was deleted.</p>;
  if (result?.status === "preserved") {
    return (
      <p className="run-warning" role="note">
        The changes could not be committed, so nothing was deleted: the worktree and branch are still there. {result.error}
      </p>
    );
  }
  if (result?.status !== "kept") return null;
  const files = changed.id === run.id ? changed.files : [];
  return (
    <section className="run-result" aria-label={`Kept result of run ${run.id}`}>
      <p>Changes kept on branch {run.branch}. Changed files: {result.total_files}.</p>
      {files.length > 0 && (
        <ul tabIndex={0} aria-label={`Changed files of run ${run.id}`}>
          {files.map((file) => <li key={file}>{file}</li>)}
          {result.total_files > files.length && <li>and {result.total_files - files.length} more</li>}
        </ul>
      )}
      {error && <p className="run-error" role="alert">{error}</p>}
      {discarding ? (
        <Confirm
          label="Confirm discard"
          question={`Delete ${run.branch} and its changes? Forja cannot undo this.`}
          action="Delete branch"
          busy={busy || !online}
          onConfirm={() => void discard()}
          onCancel={() => setDiscarding(false)}
        />
      ) : (
        <button type="button" className="refresh-button danger-button" disabled={busy || !online} onClick={() => setDiscarding(true)}>
          Discard
        </button>
      )}
    </section>
  );
}
