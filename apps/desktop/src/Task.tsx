// One task: start it, follow it, and decide on its result with the evidence in front of you.
import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import Activity from "./Activity";
import type { Go } from "./App";
import EmployeeAvatar from "./EmployeeAvatar";
import { getEvidence, getResultDiff, type Evidence, type ResultDiff } from "./evidence";
import { readable, useT } from "./i18n";
import Permission from "./Permission";
import { isActive, type Run } from "./types";
import { Confirm, Problem, useAction } from "./ui";
import { taskState, type ForjaApi, type SmithState } from "./useForja";
import { acceptWorkItem, deleteWorkItem, getWorkItem, rejectWorkItem, startWorkItem, type WorkItem } from "./workItems";

export default function Task({ forja, id, go }: { forja: ForjaApi; id: number; go: Go }) {
  const { t, date, duration } = useT();
  const [task, setTask] = useState<WorkItem | null>(null);
  const [run, setRun] = useState<Run | null>(null);
  const [loadedEvidence, setEvidence] = useState<Evidence | null | undefined>(undefined);
  const [stamped, setStamped] = useState(false);
  const [missing, setMissing] = useState("");
  const { busy, error, act } = useAction(forja.reload);

  // Read again on every poll: the run, its result and the checks all change under us.
  useEffect(() => {
    let stale = false;
    void (async () => {
      try {
        const next = await getWorkItem(id);
        const nextRun = next.run_id === null ? null : await invoke<Run>("get_run", { id: next.run_id });
        const nextEvidence = next.run_id === null ? null : await getEvidence(next.run_id).catch((failure) =>
          String(failure).startsWith("NotFound") ? null : undefined);
        if (stale) return;
        setTask(next);
        setRun(nextRun);
        setEvidence(nextEvidence);
      } catch (failure) {
        if (!stale && String(failure).startsWith("NotFound")) setMissing(t.task.missing);
      }
    })();
    return () => { stale = true; };
  }, [id, forja.beat, t]);

  const back = <button type="button" className="link" onClick={() => go({ name: "home" })}>{t.common.backHome}</button>;
  if (missing || !task || task.id !== id) {
    return <div className="page page--narrow">{back}<p className="muted">{missing || t.common.loading}</p></div>;
  }

  const who = forja.employees.find((item) => item.id === task.employee_id)?.name ?? "";
  const state = loadedEvidence?.state === "running" && task.state === "review" ? "testing" : taskState(task, forja.evidence);
  const smith: SmithState = state === "running" ? "working" : state === "testing" ? "testing" : state === "review" ? "waiting" : "idle";
  const finished = run && !isActive(run) ? run : null;
  const waiting = forja.waiting?.task?.id === task.id ? forja.waiting : null;
  const checking = loadedEvidence === undefined || loadedEvidence?.state === "running";
  const anyActive = forja.runs.some(isActive);

  return (
    <div className="page page--narrow">
      {back}
      <header className="task-head">
        <EmployeeAvatar id={task.employee_id} name={who} state={smith} />
        <div>
          <h1>{task.title}</h1>
          <p className="muted">
            {task.state === "running" ? t.task.workingBy(who)
              : finished ? t.task.madeBy(who, duration(finished.updated_at - finished.created_at)) : t.task.by(who)}
          </p>
          <p className={`state state--${state}`} data-testid="task-state">{t.state[state]}</p>
        </div>
        {task.state === "accepted" && (
          <div className={`stamp${stamped ? " stamp--slam" : ""}`} role="status" data-testid="stamp">
            <strong>{t.task.stamp}</strong>
            <span>{t.task.stampBy(date(task.updated_at))}</span>
            {[1, 2, 3, 4].map((spark) => <i key={spark} aria-hidden="true" />)}
          </div>
        )}
      </header>

      {waiting && (
        <section className="hero hero--permission">
          <div className="grow"><Permission forja={forja} waiting={waiting} /></div>
        </section>
      )}

      {task.description && (
        <section aria-labelledby="asked-title">
          <h2 id="asked-title">{t.task.asked}</h2>
          <p className="description">{task.description}</p>
        </section>
      )}

      {task.state === "running" && run && (
        <div className="actions">
          <button type="button" className="button" data-do="stop" disabled={busy || !forja.online} onClick={() => void act(() => invoke("cancel_run", { id: run.id }))}>
            {t.task.stop}
          </button>
        </div>
      )}

      {finished && task.state !== "running" && (
        <>
          {finished.state !== "succeeded" && (
            <p className="warning" role="note">{finished.state === "cancelled" ? t.task.unfinished.cancelled : t.task.unfinished.failed}</p>
          )}
          {loadedEvidence && <Checks evidence={loadedEvidence} />}
          <Changes run={finished} />
        </>
      )}

      {run && <Activity runId={run.id} beat={forja.beat} />}
      <Problem text={error} />

      {task.state === "review" && (
        <div className="decide">
          <div className="actions">
            <button
              type="button"
              className="button primary big"
              data-do="approve"
              disabled={busy || !forja.online || !run || checking}
              aria-describedby="decide-hint"
              onClick={() => void act(() => acceptWorkItem(task.id).then(setTask), () => setStamped(true))}
            >
              {t.task.approve}
            </button>
            <button type="button" className="button big" data-do="another" disabled={busy || !forja.online} onClick={() => void act(() => rejectWorkItem(task.id).then(setTask))}>
              {t.task.another}
            </button>
          </div>
          <p id="decide-hint" className="muted">{checking ? t.task.approveWait : t.task.separate}</p>
        </div>
      )}
      {task.state === "accepted" && (
        <div className="decide actions">
          <span>{t.task.delivered}</span>
          <button type="button" className="button primary" data-do="done-home" onClick={() => go({ name: "home" })}>{t.common.backHome}</button>
        </div>
      )}
      {(task.state === "open" || task.state === "rejected") && (
        <Start task={task} busy={busy} blocked={anyActive} online={forja.online === true} onStart={(mode) => void act(() => startWorkItem(task.id, mode))} />
      )}

      {task.state !== "running" && (
        <div className="secondary">
          {run?.result?.status === "kept" && (
            <Confirm
              name="discard"
              label={t.task.discard}
              question={t.task.discardQuestion}
              action={t.task.discardAction}
              busy={busy || !forja.online}
              onConfirm={() => act(() => invoke("discard_result", { id: run.id }))}
            />
          )}
          <Confirm
            name="delete-task"
            label={t.task.delete}
            question={t.task.deleteQuestion}
            action={t.task.deleteAction}
            busy={busy || !forja.online}
            onConfirm={() => {
              let gone = false;
              return act(() => deleteWorkItem(task.id).then(() => (gone = true))).then(() => { if (gone) go({ name: "tasks" }); });
            }}
          />
        </div>
      )}
    </div>
  );
}

function Start({ task, busy, blocked, online, onStart }: {
  task: WorkItem; busy: boolean; blocked: boolean; online: boolean; onStart: (mode: "supervised" | "auto_edits") => void;
}) {
  const { t } = useT();
  const [mode, setMode] = useState<"supervised" | "auto_edits">("supervised");
  const modes = [
    { value: "supervised" as const, label: t.task.supervised, help: t.task.supervisedHelp },
    { value: "auto_edits" as const, label: t.task.autoEdits, help: t.task.autoEditsHelp },
  ];
  return (
    <div className="decide">
      {task.state === "rejected" && <p>{t.task.rejected}</p>}
      <fieldset className="modes">
        <legend>{t.task.startTitle}</legend>
        {modes.map((item) => (
          <label key={item.value}>
            <input type="radio" name="mode" value={item.value} checked={mode === item.value} onChange={() => setMode(item.value)} />
            <span><strong>{item.label}</strong><span className="muted">{item.help}</span></span>
          </label>
        ))}
        <p className="muted">{t.task.notSandbox}</p>
      </fieldset>
      <div className="actions">
        <button type="button" className="button primary big" data-do="start" disabled={busy || blocked || !online} aria-describedby={blocked ? "blocked-hint" : undefined} onClick={() => onStart(mode)}>
          {task.state === "rejected" ? t.task.startAgain : t.task.start}
        </button>
      </div>
      {blocked && <p id="blocked-hint" className="muted">{t.task.busy}</p>}
    </div>
  );
}

function Checks({ evidence }: { evidence: Evidence }) {
  const { t } = useT();
  const label = (check: Evidence["checks"][number]) => {
    if (!check.builtin) return t.task.check[check.status](check.name);
    if (check.status === "passed") return t.task.secretOk;
    if (check.status === "failed") return t.task.secretBad;
    return check.status === "pending" || check.status === "running" ? t.task.checking : t.task.secretUnknown;
  };
  const tone = (status: Evidence["checks"][number]["status"]) =>
    status === "passed" ? "ok" : status === "pending" || status === "running" ? "wait" : "bad";
  return (
    <section aria-labelledby="checks-title">
      <h2 id="checks-title">{evidence.state === "running" ? t.task.checking : t.task.checked}</h2>
      <div className={`checks${evidence.checks.some((check) => tone(check.status) === "bad") || evidence.error ? " checks--bad" : ""}`} data-testid="checks">
        {evidence.error && <p>{t.task.checkError} <code>{evidence.error}</code></p>}
        {evidence.checks.length === 0 && <p>{t.task.checkedNothing}</p>}
        <ul>
          {evidence.checks.map((check) => (
            <li key={check.name} data-tone={tone(check.status)}>
              <span>{label(check)}</span>
              {check.output && tone(check.status) === "bad" && (
                <details>
                  <summary>{t.task.output}</summary>
                  <pre tabIndex={0}>{check.output}</pre>
                </details>
              )}
            </li>
          ))}
        </ul>
      </div>
      {evidence.checks.every((check) => check.builtin) && <p className="muted">{t.task.noChecks}</p>}
    </section>
  );
}

function Changes({ run }: { run: Run }) {
  const { t } = useT();
  const [diff, setDiff] = useState<ResultDiff | null>(null);
  const [lines, setLines] = useState(false);
  const [error, setError] = useState("");
  const result = run.result;
  const kept = result?.status === "kept";

  useEffect(() => {
    setDiff(null);
    setError("");
    if (kept) getResultDiff(run.id).then(setDiff).catch((failure) => setError(readable(failure, t)));
  }, [run.id, kept, t]);

  const how = (file: ResultDiff["files"][number]) =>
    file.status === "added" ? t.task.newFile
      : file.status === "deleted" ? t.task.removedFile
        : file.additions === null || file.deletions === null || (file.additions === 0 && file.deletions === 0) ? t.task.changedFile
          : t.task.lines(file.additions, file.deletions);

  return (
    <section aria-labelledby="changes-title">
      <h2 id="changes-title">{t.task.changes}</h2>
      {result?.status === "no_changes" && <p className="muted">{t.task.noChanges}</p>}
      {result?.status === "discarded" && <p className="muted">{t.task.discarded}</p>}
      {result?.status === "preserved" && <p className="warning" role="note">{t.task.preserved} <code>{result.error}</code></p>}
      <Problem text={error} />
      {kept && diff && (
        <>
          <ul className="files" data-testid="files">
            {diff.files.map((file) => (
              <li key={file.path}>
                <code title={file.path}>{file.path}</code>
                <span className={`file--${file.status}`}>{how(file)}</span>
              </li>
            ))}
          </ul>
          {diff.total_files > diff.files.length && <p className="muted">{t.task.moreFiles(diff.total_files - diff.files.length)}</p>}
          <button type="button" className="link" data-do="diff" aria-expanded={lines} onClick={() => setLines(!lines)}>
            {lines ? t.task.hideDiff : t.task.showDiff}
          </button>
          {lines && (
            <>
              <pre className="diff" tabIndex={0} aria-label={t.task.diffLabel}>
                {diff.patch.split("\n").map((line, index) => (
                  <span key={index} className={line.startsWith("+") ? "add" : line.startsWith("-") ? "del" : undefined}>{`${line}\n`}</span>
                ))}
              </pre>
              {diff.patch_truncated && <p className="muted">{t.task.diffCut}</p>}
            </>
          )}
        </>
      )}
      {(kept || result?.status === "preserved") && run.branch && (
        <details>
          <summary>{t.common.details}</summary>
          <p><code>{t.task.branch(run.branch)}</code></p>
          {run.reason && <p><code>{t.task.reason(run.reason)}</code></p>}
        </details>
      )}
    </section>
  );
}
