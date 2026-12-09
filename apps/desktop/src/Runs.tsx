import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { DaemonEvent } from "./App";
import Projects, { readable, type Project } from "./Projects";

type RunState = "starting" | "running" | "succeeded" | "failed" | "cancelled";

type Run = {
  id: number;
  state: RunState;
  scenario: { name: string };
  exit_code: number | null;
  reason: string | null;
  created_at: number;
  updated_at: number;
  project_id: number | null;
  branch: string | null;
  worktree_path: string | null;
};

type Chunk = { seq: number; kind: "stdout" | "stderr" | "note" | "tool" | "error"; text: string };

const SCENARIOS: { label: string; scenario: { name: string; [key: string]: unknown }; needsProject?: boolean }[] = [
  { label: "Print 200 lines", scenario: { name: "stream", lines: 200 } },
  { label: "Keep running (to cancel)", scenario: { name: "hang" } },
  { label: "Tree of 4 processes", scenario: { name: "tree", depth: 3 } },
  { label: "Fail on purpose", scenario: { name: "crash", code: 1 } },
  { label: "Large output (4 MiB)", scenario: { name: "flood", bytes: 4_194_304 } },
  { label: "Write a file (needs a project)", scenario: { name: "touch" }, needsProject: true },
];

const NAMES: Record<string, string> = {
  stream: "Lines", hang: "Long running", tree: "Process tree", crash: "Crash", flood: "Large output", silent: "Silent", touch: "Write a file",
};

const STATES: Record<RunState, string> = {
  starting: "Starting", running: "Running", succeeded: "Succeeded", failed: "Failed", cancelled: "Cancelled",
};

const active = (run: Run) => run.state === "starting" || run.state === "running";

function toChunk(event: DaemonEvent): Chunk {
  const payload = JSON.parse(event.payload_json) as {
    stream: string; text?: string; dropped_bytes?: number; dropped_events?: number;
    title?: string; status?: string; message?: string;
  };
  // Normalized agent events; kinds an older UI does not know fall through to plain output.
  if (event.event_type === "run_tool_call") {
    return { seq: event.seq, kind: "tool", text: `\n[tool] ${payload.title ?? "tool"} (${payload.status ?? "?"})\n` };
  }
  if (event.event_type === "run_error") {
    return { seq: event.seq, kind: "error", text: `\n[error] ${payload.message ?? "unknown error"}\n` };
  }
  if (event.event_type === "run_events_truncated") {
    const text = `\n[limit reached: ${payload.dropped_events} tool or error events were not stored]\n`;
    return { seq: event.seq, kind: "note", text };
  }
  if (event.event_type === "run_output_truncated") {
    const text = `\n[limit reached: ${payload.dropped_bytes} bytes of ${payload.stream} were not stored]\n`;
    return { seq: event.seq, kind: "note", text };
  }
  return { seq: event.seq, kind: payload.stream === "stderr" ? "stderr" : "stdout", text: payload.text ?? "" };
}

export default function Runs({ onReachable }: { onReachable: (alive: boolean) => void }) {
  const [runs, setRuns] = useState<Run[]>([]);
  const [selected, setSelected] = useState<number | null>(null);
  const [output, setOutput] = useState<{ id: number | null; chunks: Chunk[] }>({ id: null, chunks: [] });
  const [choice, setChoice] = useState(0);
  const [projects, setProjects] = useState<Project[]>([]);
  const [projectChoice, setProjectChoice] = useState("");
  const [busy, setBusy] = useState(false);
  const [online, setOnline] = useState(false);
  const [error, setError] = useState("");
  const cursor = useRef<{ id: number | null; seq: number }>({ id: null, seq: 0 });
  const log = useRef<HTMLPreElement>(null);
  const pinned = useRef(true);
  const reachable = useRef(onReachable);
  reachable.current = onReachable;

  const poll = useCallback(async () => {
    // The state is read before the output: a finished run has all of its output journaled.
    const next = await invoke<Run[]>("list_runs");
    setRuns(next);
    setProjects(await invoke<Project[]>("list_projects"));
    const id = selected ?? next[0]?.id ?? null;
    if (id === null) return false;
    if (cursor.current.id !== id) {
      cursor.current = { id, seq: 0 };
      pinned.current = true;
      setOutput({ id, chunks: [] });
    }
    const fresh: Chunk[] = [];
    const from = cursor.current.seq;
    let after = from;
    // Bounded per tick so a large output never blocks the controls.
    for (let page = 0; page < 5; page += 1) {
      const events = await invoke<DaemonEvent[]>("run_output", { id, after });
      if (events.length === 0) break;
      after = events[events.length - 1].seq;
      fresh.push(...events.map(toChunk));
    }
    // An overlapping poll may have appended these already; only one may advance the cursor.
    if (cursor.current.id === id && cursor.current.seq === from && after > from) {
      cursor.current.seq = after;
      setOutput((current) => ({ id, chunks: [...current.chunks, ...fresh] }));
    }
    return next.some(active) || fresh.length > 0;
  }, [selected]);

  // Polls only while the window exists and is visible; closing the window ends the process.
  useEffect(() => {
    let timer: number | undefined;
    let stopped = false;
    let running = false;
    const tick = async () => {
      window.clearTimeout(timer);
      if (stopped || running || document.visibilityState === "hidden") return;
      running = true;
      let busyDaemon = false;
      try {
        busyDaemon = await poll();
        if (!stopped) {
          setOnline(true);
          reachable.current(true);
        }
      } catch {
        if (!stopped) {
          setOnline(false);
          reachable.current(false);
        }
      }
      running = false;
      if (!stopped) timer = window.setTimeout(() => void tick(), busyDaemon ? 250 : 1500);
    };
    const onVisibility = () => void tick();
    document.addEventListener("visibilitychange", onVisibility);
    void tick();
    return () => {
      stopped = true;
      window.clearTimeout(timer);
      document.removeEventListener("visibilitychange", onVisibility);
    };
  }, [poll]);

  useEffect(() => {
    const element = log.current;
    if (element && pinned.current) element.scrollTop = element.scrollHeight;
  }, [output]);

  const act = async (work: () => Promise<Run>) => {
    setBusy(true);
    setError("");
    try {
      const run = await work();
      setRuns((current) => [run, ...current.filter((other) => other.id !== run.id)].sort((a, b) => b.id - a.id));
      setSelected(run.id);
    } catch (failure) {
      const text = String(failure);
      setError(text.startsWith("Conflict") ? "A run is already active. Cancel it or wait for it to finish." : readable(text));
    }
    setBusy(false);
  };

  const current = runs.find((run) => run.id === (selected ?? runs[0]?.id));
  const hasActive = runs.some(active);
  const refreshProjects = async () => setProjects(await invoke<Project[]>("list_projects"));
  // A removed project falls back to "No project".
  const projectId = projects.some((project) => String(project.id) === projectChoice) ? Number(projectChoice) : null;
  const missingProject = Boolean(SCENARIOS[choice].needsProject) && projectId === null;
  const runProject = current?.project_id == null ? undefined : projects.find((project) => project.id === current.project_id);

  return (
    <>
    <Projects projects={projects} online={online} onChange={refreshProjects} />
    <section className="runs" aria-labelledby="runs-title">
      <div className="section-heading">
        <div>
          <p className="eyebrow">Test agent</p>
          <h2 id="runs-title">Runs</h2>
        </div>
        <div className="run-controls">
          <label htmlFor="scenario">Scenario</label>
          <select id="scenario" value={choice} onChange={(event) => setChoice(Number(event.target.value))}>
            {SCENARIOS.map((item, index) => <option key={item.label} value={index}>{item.label}</option>)}
          </select>
          <label htmlFor="project">Project</label>
          <select id="project" value={projectId ?? ""} onChange={(event) => setProjectChoice(event.target.value)}>
            <option value="">No project</option>
            {projects.map((project) => <option key={project.id} value={project.id}>{project.name}</option>)}
          </select>
          <button
            type="button"
            className="refresh-button primary-button"
            disabled={busy || !online || hasActive || missingProject}
            aria-describedby={missingProject ? "start-hint" : undefined}
            title={hasActive ? "Only one run at a time" : undefined}
            onClick={() => void act(() => invoke<Run>("start_run", { scenario: SCENARIOS[choice].scenario, projectId }))}
          >
            Start
          </button>
        </div>
      </div>

      {missingProject && <p id="start-hint" className="run-hint">This scenario writes into a project. Choose a project first.</p>}

      {error && <p className="run-error" role="alert">{error}</p>}

      {!current ? (
        <div className="empty-state">
          <span className="empty-line" aria-hidden="true" />
          <p>{online ? "No runs yet. Pick a scenario and press Start." : "Not connected to the daemon."}</p>
        </div>
      ) : (
        <div className="run-grid">
          <ol className="run-list" aria-label="Recent runs">
            {runs.map((run) => (
              <li key={run.id}>
                <button
                  type="button"
                  className="run-item"
                  aria-current={run.id === current.id}
                  onClick={() => setSelected(run.id)}
                >
                  <span>#{run.id}</span>
                  <span className="run-name">{NAMES[run.scenario.name] ?? run.scenario.name}</span>
                  <span className={`badge badge--${run.state}`}>{STATES[run.state]}</span>
                </button>
              </li>
            ))}
          </ol>
          <div className="run-detail">
            <div className="run-summary">
              <p role="status">
                #{current.id} {STATES[current.state]}
                {!active(current) && ` in ${current.updated_at - current.created_at}s`}
                {current.exit_code !== null && ` · exit ${current.exit_code}`}
                {current.reason && ` · ${current.reason}`}
              </p>
              {active(current) && (
                <button
                  type="button"
                  className="refresh-button"
                  disabled={busy || !online}
                  onClick={() => void act(() => invoke<Run>("cancel_run", { id: current.id }))}
                >
                  Cancel
                </button>
              )}
            </div>
            {current.project_id === null ? (
              <p className="run-meta">This run used no project (it ran in the daemon's own directory).</p>
            ) : (
              <dl className="run-meta">
                <dt>Project</dt>
                <dd>{runProject?.name ?? `#${current.project_id} (removed)`}</dd>
                {current.branch && (<><dt>Branch</dt><dd>{current.branch}</dd></>)}
                {current.worktree_path && (<><dt>Worktree</dt><dd>{current.worktree_path}</dd></>)}
              </dl>
            )}
            <pre
              ref={log}
              className="log"
              tabIndex={0}
              aria-label={`Output of run ${current.id}`}
              onScroll={(event) => {
                const element = event.currentTarget;
                pinned.current = element.scrollHeight - element.scrollTop - element.clientHeight < 24;
              }}
            >
              {output.id === current.id && output.chunks.length > 0
                ? output.chunks.map((chunk) => <span key={chunk.seq} className={`log-${chunk.kind}`}>{chunk.text}</span>)
                : "No output yet."}
            </pre>
          </div>
        </div>
      )}
    </section>
    </>
  );
}
