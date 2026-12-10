// Choose a folder; if it has no Git yet, explain and offer to prepare it (never on its own).
import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { readable, useT } from "./i18n";
import { initRepository, pickProjectFolder } from "./setup";
import type { Project } from "./types";
import { Path, Problem } from "./ui";
import type { ForjaApi } from "./useForja";

export default function AddProject({ forja }: { forja: ForjaApi }) {
  const { t } = useT();
  const [typed, setTyped] = useState("");
  const [unprepared, setUnprepared] = useState("");
  const [busy, setBusy] = useState<"" | "adding" | "preparing">("");
  const [error, setError] = useState("");

  const add = async (path: string) => {
    const project = await invoke<Project>("add_project", { path });
    forja.chooseProject(project.id);
    setTyped("");
    setUnprepared("");
  };

  const run = async (path: string, prepare: boolean) => {
    setBusy(prepare ? "preparing" : "adding");
    setError("");
    try {
      await add(prepare ? await initRepository(path) : path);
    } catch (failure) {
      if (!prepare && String(failure).includes("not a Git repository")) setUnprepared(path);
      else setError(readable(failure, t));
    }
    await forja.reload();
    setBusy("");
  };

  const choose = async () => {
    setError("");
    try {
      const folder = await pickProjectFolder(t.projects.pickerTitle);
      if (folder) await run(folder, false);
    } catch (failure) {
      setError(readable(failure, t));
    }
  };

  return (
    <div className="add-project">
      <div className="actions">
        <button type="button" className="button primary" data-do="choose-folder" disabled={busy !== "" || !forja.online} onClick={() => void choose()}>
          {t.projects.choose}
        </button>
      </div>
      <details>
        <summary data-do="type-path">{t.projects.typeInstead}</summary>
        <form
          className="inline"
          onSubmit={(event) => {
            event.preventDefault();
            if (typed.trim()) void run(typed.trim(), false);
          }}
        >
          <label className="grow">
            {t.projects.path}
            <input id="project-path" value={typed} placeholder="C:\…" autoComplete="off" spellCheck={false} onChange={(event) => setTyped(event.target.value)} />
          </label>
          <button type="submit" className="button" data-do="add-path" disabled={busy !== "" || !forja.online || !typed.trim()}>{t.projects.add}</button>
        </form>
      </details>
      {unprepared && (
        <div className="card" role="group" aria-label={t.projects.notRepo} data-testid="prepare">
          <strong>{t.projects.notRepo}</strong>
          <p><Path value={unprepared} /></p>
          <p className="muted">{t.projects.prepareExplain}</p>
          {busy === "preparing" && <p role="status">{t.projects.preparing}</p>}
          <div className="actions">
            <button type="button" className="button primary" data-do="prepare" disabled={busy !== ""} onClick={() => void run(unprepared, true)}>{t.projects.prepare}</button>
            <button type="button" className="button" disabled={busy !== ""} onClick={() => setUnprepared("")}>{t.common.cancel}</button>
          </div>
        </div>
      )}
      <Problem text={error} />
    </div>
  );
}
