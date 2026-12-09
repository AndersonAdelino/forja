import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { DaemonEvent } from "./App";
import Projects, { readable, type Project } from "./Projects";
import {
  PERMISSION_EVENT, answerPermission, listPendingPermissions,
  type PendingPermission, type PermissionEventPayload, type PermissionMode,
} from "./permissions";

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
  result:
    | { status: "kept"; files: string[]; total_files: number }
    | { status: "no_changes" }
    | { status: "preserved"; error: string }
    | { status: "discarded" }
    | null;
  work_item_id: number | null;
};

type Chunk = { seq: number; kind: "stdout" | "stderr" | "note" | "tool" | "error" | "perm"; text: string };

const SCENARIOS: { label: string; scenario: { name: string; [key: string]: unknown }; needsProject?: boolean }[] = [
  { label: "Print 200 lines", scenario: { name: "stream", lines: 200 } },
  { label: "Keep running (to cancel)", scenario: { name: "hang" } },
  { label: "Tree of 4 processes", scenario: { name: "tree", depth: 3 } },
  { label: "Fail on purpose", scenario: { name: "crash", code: 1 } },
  { label: "Large output (4 MiB)", scenario: { name: "flood", bytes: 4_194_304 } },
  { label: "Write a file (needs a project)", scenario: { name: "touch" }, needsProject: true },
];

// Mirrors the daemon's limit (supervisor.rs MAX_PROMPT_BYTES); the daemon enforces it anyway.
const MAX_PROMPT_BYTES = 64 * 1024;
// Only recorded by the daemon for the opencode runtime; it has no effect on what runs.
const AGENT_SCENARIO = { name: "silent", ms: 0 };

const MODES: { value: PermissionMode; label: string; help: string }[] = [
  { value: "supervised", label: "Supervised (ask for every request)", help: "Every permission request waits for you." },
  { value: "auto_edits", label: "Auto edits (allow edits inside the worktree)", help: "Edits the agent says are inside the worktree are allowed; everything else asks." },
  { value: "full_access", label: "Full access (allow everything)", help: "" },
];

const promptBytes = (text: string) => new TextEncoder().encode(text).length;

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
  if (event.event_type === PERMISSION_EVENT) {
    const note = JSON.parse(event.payload_json) as PermissionEventPayload;
    const text = note.decision === "mode"
      ? `\n[permission mode: ${note.source.replace("mode:", "")}]\n`
      : `\n[permission ${note.decision}] ${note.title}${note.paths.length ? ` (${note.paths.join(", ")})` : ""}${note.decision === "pending" ? "" : ` by ${note.source}`}\n`;
    return { seq: event.seq, kind: "perm", text };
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
  const [runtime, setRuntime] = useState<"fake" | "opencode">("fake");
  const [prompt, setPrompt] = useState("");
  const [mode, setMode] = useState<PermissionMode>("supervised");
  const [model, setModel] = useState("");
  const [pending, setPending] = useState<{ runId: number; at: number; items: PendingPermission[] }>({ runId: 0, at: 0, items: [] });
  const [now, setNow] = useState(() => Date.now());
  const [answering, setAnswering] = useState(false);
  const [permError, setPermError] = useState("");
  const agentRuns = useRef(new Set<number>());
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
    // Permission requests only exist while the run is active; a failure here is not "offline".
    const chosen = next.find((run) => run.id === id);
    if (chosen && active(chosen)) {
      const items = await listPendingPermissions(id).catch(() => [] as PendingPermission[]);
      setPending({ runId: id, at: Date.now(), items });
    } else {
      setPending((current) => (current.items.length === 0 ? current : { runId: id, at: Date.now(), items: [] }));
    }
    return next.some(active) || fresh.length > 0;
  }, [selected]);

  useEffect(() => {
    invoke<string>("opencode_model").then(setModel).catch(() => setModel("unknown"));
  }, []);

  // The countdown only ticks while something waits for the human.
  const waiting = pending.items.length > 0;
  useEffect(() => {
    if (!waiting) return;
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [waiting]);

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

  const decide = async (item: PendingPermission, allow: boolean) => {
    setAnswering(true);
    setPermError("");
    try {
      await answerPermission(pending.runId, item.request_id, allow, true);
      setPending((current) => ({ ...current, items: current.items.filter((other) => other.request_id !== item.request_id) }));
    } catch (failure) {
      const text = String(failure);
      setPermError(/NotFound|Conflict/.test(text) ? "That request is no longer waiting (it was answered or timed out)." : readable(text));
    }
    setAnswering(false);
  };

  const act = async (work: () => Promise<Run>) => {
    setBusy(true);
    setError("");
    try {
      const run = await work();
      if (runtime === "opencode") agentRuns.current.add(run.id);
      setRuns((current) => [run, ...current.filter((other) => other.id !== run.id)].sort((a, b) => b.id - a.id));
      setSelected(run.id);
    } catch (failure) {
      const text = String(failure);
      setError(text.startsWith("Conflict") ? "A run is already active. Cancel it or wait for it to finish." : readable(text));
    }
    setBusy(false);
  };

  const current = runs.find((run) => run.id === (selected ?? runs[0]?.id));
  // The list omits file names; they are fetched for the run on screen only.
  const [changed, setChanged] = useState<{ id: number; files: string[] }>({ id: 0, files: [] });
  const [discarding, setDiscarding] = useState<number | null>(null);
  const keptId = current?.result?.status === "kept" ? current.id : null;
  useEffect(() => {
    setDiscarding(null);
    if (keptId === null) return;
    invoke<Run>("get_run", { id: keptId })
      .then((run) => setChanged({ id: keptId, files: run.result?.status === "kept" ? run.result.files : [] }))
      .catch(() => setChanged({ id: 0, files: [] }));
  }, [keptId]);
  const files = current && changed.id === current.id ? changed.files : [];
  const discard = async (id: number) => {
    setBusy(true);
    setError("");
    try {
      const run = await invoke<Run>("discard_result", { id });
      setRuns((all) => all.map((other) => (other.id === run.id ? run : other)));
    } catch (failure) {
      setError(readable(String(failure)));
    }
    setDiscarding(null);
    setBusy(false);
  };
  const hasActive = runs.some(active);
  const refreshProjects = async () => setProjects(await invoke<Project[]>("list_projects"));
  // A removed project falls back to "No project".
  const projectId = projects.some((project) => String(project.id) === projectChoice) ? Number(projectChoice) : null;
  const agent = runtime === "opencode";
  const missingProject = (agent || Boolean(SCENARIOS[choice].needsProject)) && projectId === null;
  const bytes = promptBytes(prompt);
  const promptProblem = !agent ? "" : prompt.trim() === "" ? "Write a prompt for the agent." : bytes > MAX_PROMPT_BYTES ? `The prompt is ${bytes} bytes; the limit is ${MAX_PROMPT_BYTES} bytes (64 KiB).` : "";
  const startRun = () => invoke<Run>("start_run", agent
    ? { scenario: AGENT_SCENARIO, projectId, prompt, runtime: "opencode", permissionMode: mode }
    : { scenario: SCENARIOS[choice].scenario, projectId });
  const seconds = (item: PendingPermission) => Math.max(0, Math.ceil((item.expires_in_ms - Math.max(0, now - pending.at)) / 1000));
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
          <label htmlFor="runtime">Runtime</label>
          <select id="runtime" value={runtime} onChange={(event) => setRuntime(event.target.value as "fake" | "opencode")}>
            <option value="fake">Test agent (fake)</option>
            <option value="opencode">OpenCode (real agent)</option>
          </select>
          {!agent && (
            <>
              <label htmlFor="scenario">Scenario</label>
              <select id="scenario" value={choice} onChange={(event) => setChoice(Number(event.target.value))}>
                {SCENARIOS.map((item, index) => <option key={item.label} value={index}>{item.label}</option>)}
              </select>
            </>
          )}
          <label htmlFor="project">Project</label>
          <select id="project" value={projectId ?? ""} onChange={(event) => setProjectChoice(event.target.value)}>
            <option value="">No project</option>
            {projects.map((project) => <option key={project.id} value={project.id}>{project.name}</option>)}
          </select>
          <button
            type="button"
            className="refresh-button primary-button"
            disabled={busy || !online || hasActive || missingProject || promptProblem !== ""}
            aria-describedby={missingProject ? "start-hint" : undefined}
            title={hasActive ? "Only one run at a time" : undefined}
            onClick={() => void act(startRun)}
          >
            Start
          </button>
        </div>
      </div>

      {agent && (
        <div className="agent-form">
          <label htmlFor="prompt">Prompt</label>
          <textarea
            id="prompt"
            rows={4}
            value={prompt}
            required
            aria-invalid={promptProblem !== "" && prompt !== ""}
            aria-describedby="prompt-hint"
            onChange={(event) => setPrompt(event.target.value)}
            placeholder="What should the agent do in the project's worktree?"
          />
          <p id="prompt-hint" className="run-hint">
            {promptProblem || "Required. Up to 64 KiB."} {bytes} / {MAX_PROMPT_BYTES} bytes.
          </p>
          <div className="agent-row">
            <label htmlFor="permission-mode">Permissions</label>
            <select id="permission-mode" value={mode} aria-describedby="mode-help" onChange={(event) => setMode(event.target.value as PermissionMode)}>
              {MODES.map((item) => <option key={item.value} value={item.value}>{item.label}</option>)}
            </select>
            <label htmlFor="model">Model</label>
            <input id="model" className="path-input model-input" value={model} readOnly />
          </div>
          {mode === "full_access" ? (
            <p id="mode-help" className="run-warning" role="note">
              Warning: full access allows every request without asking. A worktree is not a sandbox: the agent can read or change anything your user account can. Do not use it with untrusted prompts or repositories.
            </p>
          ) : (
            <p id="mode-help" className="run-hint">
              {MODES.find((item) => item.value === mode)?.help} A worktree is not a sandbox, and the agent edits inside its folder without asking.
            </p>
          )}
        </div>
      )}

      {missingProject && <p id="start-hint" className="run-hint">{agent ? "The agent works in a project's worktree." : "This scenario writes into a project."} Choose a project first.</p>}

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
                  <span className="run-name">{agentRuns.current.has(run.id) ? "OpenCode" : (NAMES[run.scenario.name] ?? run.scenario.name)}</span>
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
                {current.worktree_path && (active(current) || current.result?.status === "preserved") && (<><dt>Worktree</dt><dd>{current.worktree_path}</dd></>)}
              </dl>
            )}
            {current.result?.status === "no_changes" && <p className="run-meta">No changes: the worktree and branch were removed.</p>}
            {current.result?.status === "discarded" && <p className="run-meta">Result discarded: the branch was deleted.</p>}
            {current.result?.status === "preserved" && (
              <p className="run-warning" role="note">
                The changes could not be committed, so nothing was deleted: the worktree and branch are still there. {current.result.error}
              </p>
            )}
            {current.result?.status === "kept" && (
              <section className="run-result" aria-label="Kept result">
                <p>Changes kept on branch {current.branch}. Changed files: {current.result.total_files}.</p>
                {files.length > 0 && (
                  <ul tabIndex={0} aria-label="Changed files">
                    {files.map((file) => <li key={file}>{file}</li>)}
                    {current.result.total_files > files.length && <li>and {current.result.total_files - files.length} more</li>}
                  </ul>
                )}
                {discarding === current.id ? (
                  <div className="permission-actions" role="group" aria-label="Confirm discard">
                    <span role="alert">Delete {current.branch} and its changes? Forja cannot undo this.</span>
                    <button type="button" className="refresh-button danger-button" disabled={busy || !online} onClick={() => void discard(current.id)}>
                      Delete branch
                    </button>
                    <button type="button" className="refresh-button" disabled={busy} onClick={() => setDiscarding(null)} autoFocus>
                      Keep
                    </button>
                  </div>
                ) : (
                  <button type="button" className="refresh-button danger-button" disabled={busy || !online} onClick={() => setDiscarding(current.id)}>
                    Discard
                  </button>
                )}
              </section>
            )}
            {pending.runId === current.id && pending.items.length > 0 && (
              <section className="permissions" aria-labelledby="perm-title">
                <h3 id="perm-title">
                  <span className="waiting-badge">Waiting for you</span>{" "}
                  {pending.items.length} permission {pending.items.length === 1 ? "request" : "requests"}
                </h3>
                <p className="sr-only" role="alert">
                  The agent is waiting for you: {pending.items.length} permission {pending.items.length === 1 ? "request" : "requests"} pending.
                </p>
                <ul>
                  {pending.items.map((item) => (
                    <li key={item.request_id} className="permission">
                      <div className="permission-info">
                        <strong>{item.title}</strong>
                        <span className="permission-kind">kind: {item.kind}</span>
                        {item.paths.length > 0 && <span className="permission-paths">{item.paths.join(", ")}</span>}
                        <span className="permission-timer">Denied automatically in {seconds(item)} s</span>
                      </div>
                      <div className="permission-actions">
                        <button type="button" className="refresh-button primary-button" disabled={answering} onClick={() => void decide(item, true)}>
                          Allow once
                        </button>
                        <button type="button" className="refresh-button danger-button" disabled={answering} onClick={() => void decide(item, false)}>
                          Deny
                        </button>
                      </div>
                    </li>
                  ))}
                </ul>
              </section>
            )}
            {permError && <p className="run-error" role="alert">{permError}</p>}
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
