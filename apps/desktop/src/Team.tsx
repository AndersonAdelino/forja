// Employees and what each one should remember (FOR-39).
import { useCallback, useEffect, useState } from "react";
import type { Go } from "./App";
import EmployeeAvatar from "./EmployeeAvatar";
import { hireEmployee, removeEmployee, type Employee } from "./employees";
import { useT } from "./i18n";
import { addMemoryNote, deleteMemoryNote, editMemoryNote, listMemoryNotes, type MemoryNote } from "./memory";
import { byteLength, Confirm, Header, Problem, useAction } from "./ui";
import { employeeStatus, type ForjaApi } from "./useForja";

// Mirrors forja-core (memory.rs); the daemon enforces them anyway.
const MAX_NOTES = 50;
const MAX_NOTE_BYTES = 2 * 1024;

export default function Team({ forja, go }: { forja: ForjaApi; go: Go }) {
  const { t } = useT();
  const { employees, project } = forja;
  const [selected, setSelected] = useState<number | null>(null);
  const [hiring, setHiring] = useState(false);
  const [name, setName] = useState("");
  const { busy, error, act } = useAction(forja.reload);
  const employee = employees.find((item) => item.id === selected) ?? employees[0];
  const form = project && (hiring || employees.length === 0);

  return (
    <div className="page">
      <Header title={t.team.title} forja={forja}>
        {!form && project && (
          <button type="button" className="button primary" data-do="hire" onClick={() => setHiring(true)}>{t.team.hire}</button>
        )}
      </Header>
      {!project && (
        <p className="lead">
          {t.home.noProject}{" "}
          <button type="button" className="link" onClick={() => go({ name: "projects" })}>{t.nav.projects}</button>
        </p>
      )}
      {form && (
        <form
          className="card form"
          aria-label={t.team.hire}
          onSubmit={(event) => {
            event.preventDefault();
            void act(async () => setSelected((await hireEmployee(project.id, name, "full-stack", 1)).id), () => {
              setName("");
              setHiring(false);
            });
          }}
        >
          <label>
            {t.team.name}
            <input id="employee-name" value={name} autoComplete="off" maxLength={100} onChange={(event) => setName(event.target.value)} />
          </label>
          <label>
            {t.team.role}
            <select defaultValue="full-stack"><option value="full-stack">{t.team.roleName}</option></select>
          </label>
          <div className="actions">
            <button type="submit" className="button primary" data-do="hire-submit" disabled={busy || !forja.online || !name.trim()}>{t.team.hire}</button>
            {employees.length > 0 && <button type="button" className="button" onClick={() => setHiring(false)}>{t.common.cancel}</button>}
          </div>
        </form>
      )}
      <Problem text={error} />
      {project && employees.length === 0 && <p className="muted">{t.team.empty}</p>}
      {employees.length > 0 && (
        <ul className="team" aria-label={t.team.list}>
          {employees.map((item) => {
            const status = employeeStatus(forja, item.id);
            return (
              <li key={item.id}>
                <button type="button" className="smith-card" data-testid="employee" aria-pressed={item.id === employee?.id} onClick={() => setSelected(item.id)}>
                  <EmployeeAvatar id={item.id} name={item.name} state={status.state} size="large" decorative />
                  <strong>{item.name}</strong>
                  <span className={`smith-status smith-status--${status.state}`}>{t.team.status[status.state]}</span>
                  <span className="muted">{status.task ? t.team.now(status.task.title) : t.team.roleName}</span>
                </button>
              </li>
            );
          })}
        </ul>
      )}
      {employee && <Detail key={employee.id} forja={forja} employee={employee} />}
    </div>
  );
}

function Detail({ forja, employee }: { forja: ForjaApi; employee: Employee }) {
  const { t } = useT();
  const { busy, error, act } = useAction(forja.reload);
  return (
    <section className="card" aria-label={employee.name}>
      <h2>{employee.name}</h2>
      <Memory employee={employee} online={forja.online === true} />
      <Problem text={error} />
      <Confirm
        name="remove-employee"
        label={t.team.remove}
        question={t.team.removeQuestion(employee.name)}
        action={t.team.removeAction}
        busy={busy || !forja.online}
        onConfirm={() => act(() => removeEmployee(employee.id))}
      />
    </section>
  );
}

function Memory({ employee, online }: { employee: Employee; online: boolean }) {
  const { t } = useT();
  const [notes, setNotes] = useState<MemoryNote[]>([]);
  const [draft, setDraft] = useState("");
  const [editing, setEditing] = useState<number | null>(null);
  const reload = useCallback(
    () => listMemoryNotes(employee.id).then(setNotes).catch(() => undefined),
    [employee.id],
  );
  const { busy, error, act } = useAction(reload);

  useEffect(() => {
    if (online) void reload();
  }, [reload, online]);

  const tooLong = byteLength(draft) > MAX_NOTE_BYTES;
  const full = editing === null && notes.length >= MAX_NOTES;
  const stop = () => {
    setEditing(null);
    setDraft("");
  };

  return (
    <details className="memory">
      <summary data-do="memory">{t.team.notes(notes.length)}</summary>
      <p className="muted">{t.team.notesHelp}</p>
      {notes.length > 0 && (
        <ul className="rows" data-testid="notes">
          {notes.map((note) => (
            <li key={note.id} className="row">
              <p className="note-text grow">{note.content}</p>
              <button type="button" className="link" disabled={busy || !online} onClick={() => { setEditing(note.id); setDraft(note.content); }}>
                {t.team.editNote}
              </button>
              <Confirm
                name="delete-note"
                label={t.team.deleteNote}
                question={t.team.deleteNoteQuestion}
                action={t.team.deleteNote}
                busy={busy || !online}
                onConfirm={() => act(() => deleteMemoryNote(note.id), () => { if (editing === note.id) stop(); })}
              />
            </li>
          ))}
        </ul>
      )}
      <form
        className="form"
        onSubmit={(event) => {
          event.preventDefault();
          void act(() => (editing === null ? addMemoryNote(employee.id, draft) : editMemoryNote(editing, draft)), stop);
        }}
      >
        <label>
          {editing === null ? t.team.newNote : t.team.editNote}
          <textarea id="note" rows={2} value={draft} aria-invalid={tooLong} onChange={(event) => setDraft(event.target.value)} />
        </label>
        {tooLong && <Problem text={t.team.noteTooLong} />}
        {full && <p className="muted">{t.team.notesFull}</p>}
        <div className="actions">
          <button type="submit" className="button" data-do="add-note" disabled={busy || !online || !draft.trim() || tooLong || full}>
            {editing === null ? t.team.addNote : t.team.saveNote}
          </button>
          {editing !== null && <button type="button" className="button" onClick={stop}>{t.common.cancel}</button>}
        </div>
      </form>
      <Problem text={error} />
    </details>
  );
}
