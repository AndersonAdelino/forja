// Employees of a project, their memory notes and tasks (FOR-39).
import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import Confirm from "./Confirm";
import RunResult, { STATES, type Run } from "./RunResult";
import { readable, type Project } from "./Projects";
import { hireEmployee, listEmployees, removeEmployee, type Employee } from "./employees";
import { addMemoryNote, deleteMemoryNote, editMemoryNote, listMemoryNotes, type MemoryNote } from "./memory";
import {
  acceptWorkItem, createWorkItem, deleteWorkItem, getWorkItem, listWorkItems, rejectWorkItem, startWorkItem,
  type WorkItem, type WorkItemState,
} from "./workItems";

// Mirrors forja-core (memory.rs, work_items.rs); the daemon enforces them anyway.
const MAX_NOTES = 50;
const MAX_NOTE_BYTES = 2 * 1024;
const MAX_NOTES_TOTAL_BYTES = 24 * 1024;
const MAX_TITLE_CHARS = 200;
const MAX_DESCRIPTION_BYTES = 16 * 1024;
const MAX_LIST_TASKS = 50;

const TASK_STATES: Record<WorkItemState, string> = {
  open: "Open", running: "Running", review: "Waiting for your review", accepted: "Accepted", rejected: "Rejected",
};

const byteLength = (text: string) => new TextEncoder().encode(text).length;

/** One action at a time, with the daemon's refusal in plain language. */
function useAction(reload: () => Promise<void>) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const act = async (work: () => Promise<unknown>, done?: () => void) => {
    setBusy(true);
    setError("");
    try {
      await work();
      done?.();
    } catch (failure) {
      setError(readable(failure));
    }
    await reload().catch(() => undefined);
    setBusy(false);
  };
  return { busy, error, act };
}

type Shared = {
  online: boolean;
  /** Changes whenever a run starts, ends or loses its result, so tasks are read again. */
  runsKey: string;
  runActive: boolean;
  onOpenRun: (id: number) => void;
};

type Props = Shared & { projects: Project[] };

export default function Team({ projects, ...shared }: Props) {
  const [projectChoice, setProjectChoice] = useState("");
  const project = projects.find((item) => String(item.id) === projectChoice) ?? projects[0];

  return (
    <section className="team" aria-labelledby="team-title">
      <div className="section-heading">
        <div>
          <p className="eyebrow">Employees</p>
          <h2 id="team-title">Team</h2>
        </div>
        {project && (
          <div className="run-controls">
            <label htmlFor="team-project">Team of project</label>
            <select id="team-project" value={project.id} onChange={(event) => setProjectChoice(event.target.value)}>
              {projects.map((item) => <option key={item.id} value={item.id}>{item.name}</option>)}
            </select>
          </div>
        )}
      </div>
      {project ? (
        <Staff key={project.id} project={project} {...shared} />
      ) : (
        <p className="run-hint">Add a project to hire an employee for it.</p>
      )}
    </section>
  );
}

function Staff({ project, ...shared }: Shared & { project: Project }) {
  const [employees, setEmployees] = useState<Employee[]>([]);
  const [selected, setSelected] = useState<number | null>(null);
  const [removing, setRemoving] = useState<number | null>(null);
  const [name, setName] = useState("");
  const reload = useCallback(async () => setEmployees(await listEmployees(project.id)), [project.id]);
  const { busy, error, act } = useAction(reload);
  const { online } = shared;

  useEffect(() => {
    if (online) void reload().catch(() => undefined);
  }, [reload, online]);

  const employee = employees.find((item) => item.id === selected) ?? employees[0];

  return (
    <>
      <form
        className="run-controls team-form"
        onSubmit={(event) => {
          event.preventDefault();
          void act(
            async () => setSelected((await hireEmployee(project.id, name, "full-stack", 1)).id),
            () => setName(""),
          );
        }}
      >
        <label htmlFor="employee-name">Name</label>
        <input id="employee-name" className="path-input" value={name} autoComplete="off" maxLength={100} onChange={(event) => setName(event.target.value)} />
        <label htmlFor="employee-role">Role</label>
        <select id="employee-role" defaultValue="full-stack">
          <option value="full-stack">Full Stack</option>
        </select>
        <button type="submit" className="refresh-button primary-button" disabled={busy || !online || !name.trim()}>
          Hire
        </button>
      </form>
      {error && <p className="run-error" role="alert">{error}</p>}
      {employees.length === 0 ? (
        <p className="run-hint">No employees in {project.name} yet.</p>
      ) : (
        <ul className="project-list" aria-label="Employees">
          {employees.map((item) => (
            <li key={item.id} className="project-row">
              <button type="button" className="employee-pick" aria-pressed={item.id === employee?.id} onClick={() => setSelected(item.id)}>
                <strong>{item.name}</strong> <span>Full Stack</span>
              </button>
              {removing === item.id ? (
                <Confirm
                  label={`Confirm removing ${item.name}`}
                  question={`Remove ${item.name}? Tasks and notes must be deleted first.`}
                  action="Remove employee"
                  busy={busy}
                  onConfirm={() => void act(() => removeEmployee(item.id), () => setRemoving(null))}
                  onCancel={() => setRemoving(null)}
                />
              ) : (
                <button type="button" className="refresh-button" disabled={busy || !online} aria-label={`Remove ${item.name}`} onClick={() => setRemoving(item.id)}>
                  Remove employee
                </button>
              )}
            </li>
          ))}
        </ul>
      )}
      {employee && (
        <div className="employee" key={employee.id}>
          <Tasks employee={employee} {...shared} />
          <Memory employee={employee} online={online} />
        </div>
      )}
    </>
  );
}

function Tasks({ employee, online, runsKey, runActive, onOpenRun }: Shared & { employee: Employee }) {
  const [tasks, setTasks] = useState<WorkItem[]>([]);
  const [title, setTitle] = useState("");
  const [description, setDescription] = useState("");
  const [mode, setMode] = useState<"supervised" | "auto_edits">("supervised");
  const [deleting, setDeleting] = useState<number | null>(null);
  const reload = useCallback(
    async () => setTasks(await listWorkItems(employee.project_id, employee.id)),
    [employee.project_id, employee.id],
  );
  const { busy, error, act } = useAction(reload);

  useEffect(() => {
    if (online) void reload().catch(() => undefined);
  }, [reload, online, runsKey]);

  const tooLong = byteLength(description) > MAX_DESCRIPTION_BYTES;

  return (
    <section className="tasks" aria-label={`Tasks of ${employee.name}`}>
      <h3>Tasks of {employee.name}</h3>
      <form
        className="agent-form"
        onSubmit={(event) => {
          event.preventDefault();
          void act(() => createWorkItem(employee.id, title, description), () => {
            setTitle("");
            setDescription("");
          });
        }}
      >
        <label htmlFor="task-title">Title</label>
        <input id="task-title" className="text-input" value={title} maxLength={MAX_TITLE_CHARS} autoComplete="off" onChange={(event) => setTitle(event.target.value)} />
        <label htmlFor="task-description">Description</label>
        <textarea id="task-description" rows={3} value={description} aria-invalid={tooLong} aria-describedby="task-description-hint" onChange={(event) => setDescription(event.target.value)} />
        <p id="task-description-hint" className="run-hint">
          {byteLength(description)} / {MAX_DESCRIPTION_BYTES} bytes. The title has up to {MAX_TITLE_CHARS} characters.
        </p>
        <div className="agent-row">
          <button type="submit" className="refresh-button" disabled={busy || !online || !title.trim() || tooLong}>
            Create task
          </button>
          <label htmlFor="task-mode">Permissions when started</label>
          <select id="task-mode" value={mode} onChange={(event) => setMode(event.target.value as "supervised" | "auto_edits")}>
            <option value="supervised">Supervised (ask for every request)</option>
            <option value="auto_edits">Auto edits (allow edits inside the worktree)</option>
          </select>
        </div>
      </form>
      {error && <p className="run-error" role="alert">{error}</p>}
      {tasks.length === 0 ? (
        <p className="run-hint">No tasks yet.</p>
      ) : (
        <ul className="project-list" aria-label="Task list">
          {tasks.map((task) => (
            <li key={task.id} className="task">
              <div className="task-row">
                <div className="project-info">
                  <strong>{task.title}</strong>
                  <span className={`task-state task-state--${task.state}`}>{TASK_STATES[task.state]}</span>
                </div>
                {deleting === task.id ? (
                  <Confirm
                    label={`Confirm deleting ${task.title}`}
                    question="Delete this task? Its runs and result branches stay."
                    action="Delete task"
                    busy={busy}
                    onConfirm={() => void act(() => deleteWorkItem(task.id), () => setDeleting(null))}
                    onCancel={() => setDeleting(null)}
                  />
                ) : (
                  <div className="permission-actions">
                    {task.state !== "running" && task.state !== "accepted" && (
                      <button
                        type="button"
                        className="refresh-button primary-button"
                        disabled={busy || !online || runActive}
                        title={runActive ? "Only one run at a time" : undefined}
                        aria-label={`Start task ${task.title}`}
                        onClick={() => void act(async () => onOpenRun((await startWorkItem(task.id, mode)).id))}
                      >
                        Start task
                      </button>
                    )}
                    {task.run_id !== null && (
                      <button type="button" className="refresh-button" aria-label={`Open run of ${task.title}`} onClick={() => onOpenRun(task.run_id!)}>
                        Open run
                      </button>
                    )}
                    {task.state !== "running" && (
                      <button type="button" className="refresh-button" disabled={busy || !online} aria-label={`Delete task ${task.title}`} onClick={() => setDeleting(task.id)}>
                        Delete task
                      </button>
                    )}
                  </div>
                )}
              </div>
              {task.state === "review" && task.run_id !== null && (
                <Review
                  taskId={task.id}
                  runId={task.run_id}
                  runsKey={runsKey}
                  online={online}
                  busy={busy}
                  onDecide={(accept) => void act(() => (accept ? acceptWorkItem : rejectWorkItem)(task.id))}
                />
              )}
            </li>
          ))}
        </ul>
      )}
      {tasks.length >= MAX_LIST_TASKS && <p className="run-hint">Only the newest {MAX_LIST_TASKS} tasks are shown.</p>}
    </section>
  );
}

type ReviewProps = {
  taskId: number;
  runId: number;
  runsKey: string;
  online: boolean;
  busy: boolean;
  onDecide: (accept: boolean) => void;
};

/** The evidence of the newest run, read from the daemon, and the human's verdict. */
function Review({ taskId, runId, runsKey, online, busy, onDecide }: ReviewProps) {
  const [run, setRun] = useState<Run | null>(null);
  const [description, setDescription] = useState("");

  useEffect(() => {
    invoke<Run>("get_run", { id: runId }).then(setRun).catch(() => setRun(null));
    getWorkItem(taskId).then((task) => setDescription(task.description)).catch(() => setDescription(""));
  }, [taskId, runId, runsKey]);

  return (
    <div className="review">
      {description && <p className="review-description">{description}</p>}
      {run ? (
        <>
          <p>
            Run #{run.id}: {STATES[run.state]}
            {run.reason && ` · ${run.reason}`}
          </p>
          <RunResult run={run} online={online} onDiscarded={setRun} />
        </>
      ) : (
        <p>The run record could not be read.</p>
      )}
      <p className="run-hint">Accept or reject only records your verdict. Nothing is merged, pushed or deleted.</p>
      <div className="permission-actions">
        <button type="button" className="refresh-button primary-button" disabled={busy || !online || !run} onClick={() => onDecide(true)}>
          Accept
        </button>
        <button type="button" className="refresh-button danger-button" disabled={busy || !online} onClick={() => onDecide(false)}>
          Reject
        </button>
      </div>
    </div>
  );
}

function Memory({ employee, online }: { employee: Employee; online: boolean }) {
  const [notes, setNotes] = useState<MemoryNote[]>([]);
  const [draft, setDraft] = useState("");
  const [editing, setEditing] = useState<number | null>(null);
  const [deleting, setDeleting] = useState<number | null>(null);
  const reload = useCallback(async () => setNotes(await listMemoryNotes(employee.id)), [employee.id]);
  const { busy, error, act } = useAction(reload);

  useEffect(() => {
    if (online) void reload().catch(() => undefined);
  }, [reload, online]);

  const bytes = byteLength(draft);
  const total = notes.reduce((sum, note) => sum + byteLength(note.content), 0);
  const full = editing === null && notes.length >= MAX_NOTES;
  const stop = () => {
    setEditing(null);
    setDraft("");
  };

  return (
    <section className="memory" aria-label={`Memory of ${employee.name}`}>
      <h3>Memory of {employee.name}</h3>
      <p className="run-hint">
        Sent word for word to the model with every task. Never put passwords or keys here. {notes.length} / {MAX_NOTES} notes,{" "}
        {total} / {MAX_NOTES_TOTAL_BYTES} bytes in total.
      </p>
      {notes.length > 0 && (
        <ul className="project-list" aria-label="Memory notes">
          {notes.map((note) => (
            <li key={note.id} className="project-row">
              <p className="note-text">{note.content}</p>
              {deleting === note.id ? (
                <Confirm
                  label="Confirm deleting the note"
                  question="Delete this note?"
                  action="Delete note"
                  busy={busy}
                  onConfirm={() => void act(() => deleteMemoryNote(note.id), () => {
                    setDeleting(null);
                    if (editing === note.id) stop();
                  })}
                  onCancel={() => setDeleting(null)}
                />
              ) : (
                <div className="permission-actions">
                  <button type="button" className="refresh-button" disabled={busy || !online} onClick={() => {
                    setEditing(note.id);
                    setDraft(note.content);
                  }}>
                    Edit note
                  </button>
                  <button type="button" className="refresh-button" disabled={busy || !online} onClick={() => setDeleting(note.id)}>
                    Delete note
                  </button>
                </div>
              )}
            </li>
          ))}
        </ul>
      )}
      <form
        className="agent-form"
        onSubmit={(event) => {
          event.preventDefault();
          void act(() => (editing === null ? addMemoryNote(employee.id, draft) : editMemoryNote(editing, draft)), stop);
        }}
      >
        <label htmlFor="note">{editing === null ? "New note" : "Edit note"}</label>
        <textarea id="note" rows={2} value={draft} aria-invalid={bytes > MAX_NOTE_BYTES} aria-describedby="note-hint" onChange={(event) => setDraft(event.target.value)} />
        <p id="note-hint" className="run-hint">{bytes} / {MAX_NOTE_BYTES} bytes.</p>
        <div className="agent-row">
          <button type="submit" className="refresh-button" disabled={busy || !online || !draft.trim() || bytes > MAX_NOTE_BYTES || full}>
            {editing === null ? "Add note" : "Save note"}
          </button>
          {editing !== null && (
            <button type="button" className="refresh-button" onClick={stop}>
              Cancel edit
            </button>
          )}
        </div>
      </form>
      {error && <p className="run-error" role="alert">{error}</p>}
    </section>
  );
}
