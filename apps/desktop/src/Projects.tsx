import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";

export type Project = { id: number; name: string; path: string; created_at: number };

// The daemon reports "Code: message"; show a sentence a person can act on.
export function readable(failure: unknown): string {
  const text = String(failure);
  if (text.includes("employee has work items")) return "This employee still has tasks. Delete them first.";
  if (text.includes("employee has memory notes")) return "This employee still has memory notes. Delete them first.";
  if (text.includes("project has employees")) return "This project still has employees. Remove them in Team first.";
  if (text.includes("employee with this name")) return "This project already has an employee with that name.";
  if (text.includes("a run is already active")) return "A run is already active. Cancel it or wait for it to finish.";
  if (text.includes("already has a running work item")) return "This employee is already working on a task.";
  if (text.includes("running or already accepted")) return "This task is running or was already accepted.";
  if (text.includes("running work item cannot be deleted")) return "This task is running. Cancel its run or wait before deleting it.";
  if (text.includes("only a work item in review")) return "This task is no longer waiting for review.";
  if (text.includes("contains a credential")) return "That note looks like it holds a password or key. Remove it and save again.";
  if (text.includes("reserved section delimiter")) return "The text cannot contain <<<forja: (Forja uses it to separate parts of the prompt).";
  if (text.includes("composed prompt exceeds")) return "The task and the memory notes together are too long (64 KiB). Shorten them.";
  if (text.includes("could not create the worktree")) return "Forja could not create the isolated copy of the project. Is the repository healthy?";
  if (text.includes("operation failed")) return "The daemon could not do that. Details are in forjad.log.";
  if (text.includes("not a Git repository")) return "That folder is not a Git repository.";
  if (text.includes("already registered")) return "This repository is already in the list.";
  if (text.includes("project path")) return "That path cannot be used. Type the full path of an existing folder.";
  if (text.includes("project not found")) return "That project no longer exists.";
  return text.replace(/^(InvalidRequest|Conflict|NotFound|Internal): /, "");
}

type Props = { projects: Project[]; online: boolean; onChange: () => Promise<void> };

export default function Projects({ projects, online, onChange }: Props) {
  const [path, setPath] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [confirming, setConfirming] = useState<number | null>(null);

  const act = async (work: () => Promise<unknown>, done?: () => void) => {
    setBusy(true);
    setError("");
    try {
      await work();
      done?.();
      await onChange();
    } catch (failure) {
      setError(readable(failure));
    }
    setBusy(false);
  };

  return (
    <section className="projects" aria-labelledby="projects-title">
      <div className="section-heading">
        <div>
          <p className="eyebrow">Git repositories</p>
          <h2 id="projects-title">Projects</h2>
        </div>
        <form
          className="run-controls"
          onSubmit={(event) => {
            event.preventDefault();
            if (path.trim()) void act(() => invoke("add_project", { path: path.trim() }), () => setPath(""));
          }}
        >
          <label htmlFor="project-path">Repository path</label>
          <input
            id="project-path"
            className="path-input"
            type="text"
            value={path}
            placeholder="C:\code\my-repo"
            autoComplete="off"
            spellCheck={false}
            onChange={(event) => setPath(event.target.value)}
          />
          <button type="submit" className="refresh-button primary-button" disabled={busy || !online || !path.trim()}>
            Add project
          </button>
        </form>
      </div>

      {error && <p className="run-error" role="alert">{error}</p>}

      {projects.length === 0 ? (
        <div className="empty-state">
          <span className="empty-line" aria-hidden="true" />
          <p>{online ? "No projects yet. Add a Git repository to run work in an isolated branch." : "Not connected to the daemon."}</p>
        </div>
      ) : (
        <ul className="project-list" aria-label="Projects">
          {projects.map((project) => (
            <li key={project.id} className="project-row">
              <div className="project-info">
                <strong>{project.name}</strong>
                <span className="project-path">{project.path}</span>
              </div>
              {confirming === project.id ? (
                <div
                  className="project-confirm"
                  role="group"
                  aria-label={`Confirm removing ${project.name}`}
                  onKeyDown={(event) => event.key === "Escape" && setConfirming(null)}
                >
                  <span>Remove from Forja? Files on disk are not deleted.</span>
                  <button
                    type="button"
                    className="refresh-button danger-button"
                    disabled={busy}
                    autoFocus
                    onClick={() => void act(() => invoke("remove_project", { id: project.id }), () => setConfirming(null))}
                  >
                    Remove
                  </button>
                  <button type="button" className="refresh-button" onClick={() => setConfirming(null)}>
                    Keep
                  </button>
                </div>
              ) : (
                <button
                  type="button"
                  className="refresh-button"
                  disabled={busy || !online}
                  aria-label={`Remove ${project.name}`}
                  onClick={() => setConfirming(project.id)}
                >
                  Remove
                </button>
              )}
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
