// What needs the human first and large, then the production line from real state.
import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import EmployeeAvatar from "./EmployeeAvatar";
import { useT } from "./i18n";
import type { Go } from "./App";
import Permission from "./Permission";
import type { Run } from "./types";
import { Header } from "./ui";
import { taskState, type ForjaApi, type SmithState } from "./useForja";
import type { WorkItem } from "./workItems";

export default function Home({ forja, go }: { forja: ForjaApi; go: Go }) {
  const { t } = useT();
  const { tasks, evidence, waiting, project, employees } = forja;
  const by = (state: string) => tasks.filter((task) => taskState(task, evidence) === state);
  // Oldest first: the one that has waited longest.
  const review = by("review").sort((a, b) => a.updated_at - b.updated_at);
  const running = by("running")[0];
  const testing = by("testing")[0];
  const name = (task: WorkItem) => employees.find((item) => item.id === task.employee_id)?.name ?? "";
  // Nothing is claimed before the daemon answered.
  if (forja.online === null) return <div className="page"><p className="muted">{t.common.loading}</p></div>;
  const headline = waiting ? t.home.permission
    : review.length > 0 ? t.home.review(review.length)
      : running ? t.home.working : testing ? t.home.testing : t.home.calm;

  return (
    <div className="page">
      <Header title={headline} forja={forja}>
        {employees.length > 0 && (
          <button type="button" className="button" data-do="home-new-task" onClick={() => go({ name: "tasks", create: true })}>
            {t.home.newTask}
          </button>
        )}
      </Header>

      {waiting ? (
        <section className="hero hero--permission" data-testid="hero">
          {waiting.task && waiting.who && (
            <EmployeeAvatar id={waiting.task.employee_id} name={waiting.who} state="working" decorative />
          )}
          <div className="grow">
            <Permission forja={forja} waiting={waiting} />
          </div>
        </section>
      ) : review[0] ? (
        <ReviewCard forja={forja} task={review[0]} who={name(review[0])} go={go} />
      ) : (
        <section className="hero" data-testid="hero">
          {running || testing ? (
            <>
              <EmployeeAvatar id={(running ?? testing).employee_id} name={name(running ?? testing)} state={running ? "working" : "testing"} decorative />
              <p className="grow lead">
                {running ? t.home.workingOn(name(running), running.title) : t.home.testingOn(testing.title)}
              </p>
              <button type="button" className="button big" data-do="hero-open" onClick={() => go({ name: "task", id: (running ?? testing).id })}>
                {t.home.openTask}
              </button>
            </>
          ) : !project ? (
            <Empty text={t.home.noProject} action={t.home.addProject} onAction={() => go({ name: "projects" })} />
          ) : employees.length === 0 ? (
            <Empty text={t.home.noEmployee} action={t.home.hire} onAction={() => go({ name: "team" })} />
          ) : (
            <Empty text={t.home.idle} action={t.home.newTask} onAction={() => go({ name: "tasks", create: true })} />
          )}
        </section>
      )}

      <Line forja={forja} name={name} go={go} />
    </div>
  );
}

const Empty = ({ text, action, onAction }: { text: string; action: string; onAction: () => void }) => (
  <>
    <p className="grow lead">{text}</p>
    <button type="button" className="button primary big" data-do="hero-empty" onClick={onAction}>{action}</button>
  </>
);

function ReviewCard({ forja, task, who, go }: { forja: ForjaApi; task: WorkItem; who: string; go: Go }) {
  const { t, ago } = useT();
  const [run, setRun] = useState<Run | null>(null);
  useEffect(() => {
    if (task.run_id !== null) invoke<Run>("get_run", { id: task.run_id }).then(setRun).catch(() => setRun(null));
  }, [task.run_id]);
  const evidence = task.run_id === null ? null : forja.evidence[task.run_id];
  const scan = evidence?.checks.find((check) => check.builtin);
  const others = evidence?.checks.filter((check) => !check.builtin) ?? [];
  const bad = others.filter((check) => check.status !== "passed").length;
  const files = run?.id === task.run_id && run?.result?.status === "kept" ? run.result.total_files : null;

  return (
    <section className="hero" data-testid="hero" aria-labelledby="hero-title">
      <EmployeeAvatar id={task.employee_id} name={who} state="waiting" decorative />
      <div className="grow">
        <h2 id="hero-title">{task.title}</h2>
        <p className="muted">{t.home.finished(who, ago(task.updated_at))}</p>
        <ul className="facts">
          {others.length > 0 && <li data-ok={bad === 0}>{bad === 0 ? t.home.checksOk : t.home.checksBad(bad)}</li>}
          {scan && (scan.status === "passed" || scan.status === "failed") && (
            <li data-ok={scan.status === "passed"}>{scan.status === "passed" ? t.home.secretOk : t.home.secretBad}</li>
          )}
          {files !== null && <li>{t.home.changed(files)}</li>}
        </ul>
      </div>
      <button type="button" className="button primary big" data-do="review" onClick={() => go({ name: "task", id: task.id })}>
        {t.home.reviewButton}
      </button>
    </section>
  );
}

const SHOWN_PER_STATION = 3;

function Line({ forja, name, go }: { forja: ForjaApi; name: (task: WorkItem) => string; go: Go }) {
  const { t, ago } = useT();
  const newest = (state: string) =>
    forja.tasks.filter((task) => taskState(task, forja.evidence) === state).sort((a, b) => b.updated_at - a.updated_at);
  const stations: { id: keyof typeof t.home.stations; tasks: WorkItem[]; meta: (task: WorkItem) => string; smith?: SmithState }[] = [
    { id: "queued", tasks: newest("open"), meta: () => t.home.meta.queued },
    { id: "working", tasks: newest("running"), meta: (task) => t.home.meta.working(ago(task.updated_at)), smith: "working" },
    { id: "testing", tasks: newest("testing"), meta: () => t.home.meta.testing, smith: "testing" },
    { id: "seal", tasks: newest("review"), meta: () => t.home.meta.seal, smith: "waiting" },
    { id: "delivered", tasks: newest("accepted"), meta: (task) => t.home.meta.delivered(ago(task.updated_at)) },
  ];

  return (
    <section className="line" aria-labelledby="line-title">
      <h2 id="line-title">{t.home.line}</h2>
      <ol>
        {stations.map((station) => (
          <li key={station.id} className={`station station--${station.id}`} data-testid={`station-${station.id}`} data-busy={station.tasks.length > 0}>
            <div className="marker" aria-hidden="true"><span /></div>
            <h3>{t.home.stations[station.id]}</h3>
            {station.tasks.length === 0 && <p className="muted">{t.home.empty}</p>}
            {station.tasks.slice(0, SHOWN_PER_STATION).map((task, index) => (
              <button key={task.id} type="button" className="piece" onClick={() => go({ name: "task", id: task.id })}>
                {station.smith && index === 0 && (
                  <EmployeeAvatar id={task.employee_id} name={name(task)} state={station.smith} size="small" decorative />
                )}
                <span>{task.title}</span>
                <span className="muted">{[name(task), station.meta(task)].filter(Boolean).join(", ")}</span>
              </button>
            ))}
            {station.tasks.length > SHOWN_PER_STATION && <p className="muted">{t.home.more(station.tasks.length - SHOWN_PER_STATION)}</p>}
          </li>
        ))}
      </ol>
    </section>
  );
}
