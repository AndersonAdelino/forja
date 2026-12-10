// Test agent runs and the raw journal, shown only with the developer switch.
import { useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { useT } from "./i18n";
import { isActive, type DaemonEvent, type Run } from "./types";
import { Problem, useAction } from "./ui";
import type { ForjaApi } from "./useForja";
import { useRunEvents } from "./useRunEvents";

const SCENARIOS = [
  { name: "stream", lines: 200 },
  { name: "hang" },
  { name: "tree", depth: 3 },
  { name: "crash", code: 1 },
  { name: "flood", bytes: 4_194_304 },
  { name: "touch" },
] as const;

function line(event: DaemonEvent) {
  if (event.event_type === "run_output") return (JSON.parse(event.payload_json) as { text: string }).text;
  return `\n[${event.event_type}] ${event.payload_json}\n`;
}

export default function Developer({ forja, journal, onRefresh }: { forja: ForjaApi; journal: DaemonEvent[]; onRefresh: () => void }) {
  const { t } = useT();
  const [choice, setChoice] = useState(0);
  const [project, setProject] = useState(0);
  const [selected, setSelected] = useState<number | null>(null);
  const { busy, error, act } = useAction(forja.reload);
  const current = forja.runs.find((run) => run.id === selected) ?? forja.runs[0];
  const events = useRunEvents(current?.id ?? null, forja.beat);
  const projectId = forja.projects.some((item) => item.id === project) ? project : null;
  const hasActive = forja.runs.some(isActive);
  const name = (run: Run) =>
    run.scenario ? (t.dev.scenarios[run.scenario.name as keyof typeof t.dev.scenarios] ?? run.scenario.name) : t.dev.agent;

  return (
    <section className="card developer" aria-labelledby="dev-title">
      <h2 id="dev-title">{t.dev.title}</h2>
      <div className="inline">
        <label>
          {t.dev.scenario}
          <select id="scenario" value={choice} onChange={(event) => setChoice(Number(event.target.value))}>
            {SCENARIOS.map((item, index) => <option key={item.name} value={index}>{t.dev.scenarios[item.name]}</option>)}
          </select>
        </label>
        <label>
          {t.common.project}
          <select id="dev-project" value={projectId ?? 0} onChange={(event) => setProject(Number(event.target.value))}>
            <option value={0}>{t.dev.noProject}</option>
            {forja.projects.map((item) => <option key={item.id} value={item.id}>{item.name}</option>)}
          </select>
        </label>
        <button
          type="button"
          className="button"
          data-do="dev-start"
          disabled={busy || !forja.online || hasActive || (SCENARIOS[choice].name === "touch" && !projectId)}
          onClick={() => void act(async () => setSelected((await invoke<Run>("start_run", { scenario: SCENARIOS[choice], projectId })).id))}
        >
          {t.dev.start}
        </button>
        {current && isActive(current) && (
          <button type="button" className="button" data-do="dev-cancel" disabled={busy} onClick={() => void act(() => invoke("cancel_run", { id: current.id }))}>
            {t.dev.cancel}
          </button>
        )}
      </div>
      <Problem text={error} />
      {current && (
        <>
          <label>
            {t.dev.runs}
            <select id="dev-run" value={current.id} onChange={(event) => setSelected(Number(event.target.value))}>
              {forja.runs.map((run) => <option key={run.id} value={run.id}>{`#${run.id} ${name(run)}: ${t.dev.states[run.state]}`}</option>)}
            </select>
          </label>
          <p role="status" data-testid="dev-state">{`#${current.id} ${t.dev.states[current.state]}`}{current.reason && ` · ${current.reason}`}</p>
          <pre className="log" tabIndex={0} aria-label={t.dev.output(current.id)}>
            {events.length > 0 ? events.map(line).join("") : t.dev.noOutput}
          </pre>
        </>
      )}
      <div className="inline">
        <h3 className="grow">{t.dev.journal}</h3>
        <button type="button" className="button" onClick={onRefresh}>{t.dev.refresh}</button>
      </div>
      {journal.length === 0 ? (
        <p className="muted">{t.dev.noEvents}</p>
      ) : (
        <pre className="log" tabIndex={0} aria-label={t.dev.journal}>
          {journal.slice().reverse().map((event) => `#${event.seq} ${event.event_type} ${event.payload_json}\n`).join("")}
        </pre>
      )}
    </section>
  );
}
