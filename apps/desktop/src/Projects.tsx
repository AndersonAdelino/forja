// Project folders, their automatic checks, and old result copies.
import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import AddProject from "./AddProject";
import { detectProjectChecks, getProjectChecks, setProjectChecks, type CheckSpec } from "./evidence";
import { useT } from "./i18n";
import { cleanResults, listCleanableResults } from "./results";
import type { Project, Run } from "./types";
import { Confirm, Header, Path, Problem, useAction } from "./ui";
import type { ForjaApi } from "./useForja";

export default function Projects({ forja }: { forja: ForjaApi }) {
  const { t } = useT();
  const { busy, error, act } = useAction(forja.reload);
  return (
    <div className="page">
      <Header title={t.projects.title} />
      <AddProject forja={forja} />
      <Problem text={error} />
      {forja.projects.length === 0 ? (
        <p className="muted">{t.projects.empty}</p>
      ) : (
        <ul className="cards">
          {forja.projects.map((project) => (
            <li key={project.id} className="card" data-testid="project">
              <div className="inline">
                <div className="grow">
                  <h2>{project.name}</h2>
                  <Path value={project.path} />
                </div>
                <Confirm
                  name="remove-project"
                  label={t.projects.remove}
                  ariaLabel={t.projects.removeLabel(project.name)}
                  question={t.projects.removeQuestion}
                  action={t.projects.removeAction}
                  busy={busy || !forja.online}
                  onConfirm={() => act(() => invoke("remove_project", { id: project.id }))}
                />
              </div>
              <ProjectChecks project={project} online={forja.online === true} />
            </li>
          ))}
        </ul>
      )}
      <Cleanup online={forja.online === true} />
    </div>
  );
}

// Options are shown as one line; double quotes keep an option with spaces together.
const splitArgs = (line: string) => [...line.matchAll(/"([^"]*)"|(\S+)/g)].map((match) => match[1] ?? match[2]);
const joinArgs = (args: string[]) => args.map((arg) => (/\s/.test(arg) || arg === "" ? `"${arg}"` : arg)).join(" ");

type Draft = { name: string; program: string; line: string };
const toDraft = (check: CheckSpec): Draft => ({ name: check.name, program: check.program, line: joinArgs(check.args) });

function ProjectChecks({ project, online }: { project: Project; online: boolean }) {
  const { t } = useT();
  const [checks, setChecks] = useState<Draft[]>([]);
  const [suggested, setSuggested] = useState<CheckSpec[]>([]);
  const [saved, setSaved] = useState(false);
  const reload = useCallback(
    () => getProjectChecks(project.id).then((list) => setChecks(list.map(toDraft))).catch(() => undefined),
    [project.id],
  );
  const { busy, error, act } = useAction(reload);

  useEffect(() => {
    if (!online) return;
    void reload();
    detectProjectChecks(project.id).then(setSuggested).catch(() => setSuggested([]));
  }, [reload, project.id, online]);

  const change = (next: Draft[]) => {
    setChecks(next);
    setSaved(false);
  };
  const set = (index: number, patch: Partial<Draft>) =>
    change(checks.map((check, at) => (at === index ? { ...check, ...patch } : check)));
  const open = suggested.filter((item) => !checks.some((check) => check.name === item.name));

  return (
    <details>
      <summary data-do="checks">{t.projects.checks(checks.length)}</summary>
      <p className="muted">{t.projects.checksHelp}</p>
      {open.length > 0 && (
        <div data-testid="suggestions">
          <h3>{t.projects.suggestions}</h3>
          <ul className="rows">
            {open.map((item) => (
              <li key={item.name} className="row">
                <span className="grow"><strong>{item.name}</strong> <code>{`${item.program} ${joinArgs(item.args)}`}</code></span>
                <button type="button" className="button" data-do="use-check" onClick={() => change([...checks, toDraft(item)])}>{t.projects.use}</button>
              </li>
            ))}
          </ul>
        </div>
      )}
      <form
        className="form"
        onSubmit={(event) => {
          event.preventDefault();
          const list = checks.map((check) => ({ name: check.name.trim(), program: check.program.trim(), args: splitArgs(check.line) }));
          void act(() => setProjectChecks(project.id, list), () => setSaved(true));
        }}
      >
        {checks.map((check, index) => (
          <fieldset key={index} className="check-row">
            <label>{t.projects.checkName}<input data-field="name" value={check.name} maxLength={60} onChange={(event) => set(index, { name: event.target.value })} /></label>
            <label>{t.projects.checkProgram}<input data-field="program" value={check.program} spellCheck={false} onChange={(event) => set(index, { program: event.target.value })} /></label>
            <label>{t.projects.checkArgs}<input data-field="args" value={check.line} spellCheck={false} onChange={(event) => set(index, { line: event.target.value })} /></label>
            <button type="button" className="link danger" data-do="remove-check" onClick={() => change(checks.filter((_, at) => at !== index))}>{t.projects.removeCheck}</button>
          </fieldset>
        ))}
        <div className="actions">
          <button type="button" className="button" data-do="add-check" disabled={checks.length >= 6} onClick={() => change([...checks, { name: t.projects.defaultCheckName(checks.length + 1), program: "", line: "" }])}>
            {t.projects.addCheck}
          </button>
          <button type="submit" className="button primary" data-do="save-checks" disabled={busy || !online || checks.some((check) => !check.name.trim() || !check.program.trim())}>
            {t.projects.saveChecks}
          </button>
          {saved && <span role="status">{t.projects.saved}</span>}
        </div>
      </form>
      <Problem text={error} />
    </details>
  );
}

function Cleanup({ online }: { online: boolean }) {
  const { t } = useT();
  const [results, setResults] = useState<Run[]>([]);
  const reload = useCallback(() => listCleanableResults().then(setResults).catch(() => undefined), []);
  const { busy, error, act } = useAction(reload);
  useEffect(() => {
    if (online) void reload();
  }, [reload, online]);

  return (
    <section aria-labelledby="cleanup-title">
      <h2 id="cleanup-title">{t.cleanup.title}</h2>
      {results.length === 0 ? (
        <p className="muted">{t.cleanup.none}</p>
      ) : (
        <>
          <p>{t.cleanup.some(results.length)}</p>
          <details>
            <summary>{t.common.details}</summary>
            {results.map((run) => <p key={run.id}><code>{run.branch}</code></p>)}
          </details>
          <Confirm
            name="cleanup"
            label={t.cleanup.clean}
            question={t.cleanup.question}
            action={t.cleanup.action}
            busy={busy || !online}
            onConfirm={() => act(() => cleanResults(results.map((run) => run.id)))}
          />
        </>
      )}
      <Problem text={error} />
    </section>
  );
}
