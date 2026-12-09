import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";

export type Project = { id: number; name: string; path: string; created_at: number };

// The daemon reports "Code: message"; show a sentence a person can act on.
export function readable(failure: unknown): string {
  const text = String(failure);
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
