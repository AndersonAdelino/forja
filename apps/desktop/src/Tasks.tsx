// The task list; the form opens only when asked.
import { useState } from "react";
import type { Go } from "./App";
import { useT } from "./i18n";
import { byteLength, Header, Problem, useAction } from "./ui";
import { taskState, type ForjaApi } from "./useForja";
import { createWorkItem } from "./workItems";

// Mirrors forja-core (work_items.rs); the daemon enforces them anyway.
const MAX_TITLE_CHARS = 200;
const MAX_DESCRIPTION_BYTES = 16 * 1024;
const MAX_LIST_TASKS = 50;

export default function Tasks({ forja, create, go }: { forja: ForjaApi; create?: boolean; go: Go }) {
  const { t } = useT();
  const [open, setOpen] = useState(Boolean(create));
  const { tasks, employees, evidence } = forja;

  return (
    <div className="page">
      <Header title={t.tasks.title} forja={forja}>
        {!open && employees.length > 0 && (
          <button type="button" className="button primary" data-do="new-task" onClick={() => setOpen(true)}>{t.tasks.new}</button>
        )}
      </Header>
      {employees.length === 0 && (
        <p className="lead">
          {t.tasks.needEmployee}{" "}
          <button type="button" className="link" onClick={() => go({ name: "team" })}>{t.nav.team}</button>
        </p>
      )}
      {open && employees.length > 0 && <NewTask forja={forja} go={go} onClose={() => setOpen(false)} />}
      {tasks.length === 0 ? (
        employees.length > 0 && !open && <p className="muted">{t.tasks.empty}</p>
      ) : (
        <ul className="rows" aria-label={t.tasks.list}>
          {tasks.map((task) => {
            const state = taskState(task, evidence);
            return (
              <li key={task.id}>
                <button type="button" className="row" data-testid="task-row" onClick={() => go({ name: "task", id: task.id })}>
                  <span className="grow">
                    <strong>{task.title}</strong>
                    <span className="muted">{employees.find((item) => item.id === task.employee_id)?.name}</span>
                  </span>
                  <span className={`state state--${state}`}>{t.state[state]}</span>
                </button>
              </li>
            );
          })}
        </ul>
      )}
      {tasks.length >= MAX_LIST_TASKS && <p className="muted">{t.tasks.limit(MAX_LIST_TASKS)}</p>}
    </div>
  );
}

function NewTask({ forja, go, onClose }: { forja: ForjaApi; go: Go; onClose: () => void }) {
  const { t } = useT();
  const [employee, setEmployee] = useState(0);
  const [title, setTitle] = useState("");
  const [description, setDescription] = useState("");
  const { busy, error, act } = useAction(forja.reload);
  const who = forja.employees.find((item) => item.id === employee) ?? forja.employees[0];
  const tooLong = byteLength(description) > MAX_DESCRIPTION_BYTES;

  return (
    <form
      className="card form"
      aria-label={t.tasks.new}
      onSubmit={(event) => {
        event.preventDefault();
        let id = 0;
        void act(async () => (id = (await createWorkItem(who.id, title, description)).id), () => go({ name: "task", id }));
      }}
    >
      <label>
        {t.tasks.name}
        <input id="task-title" value={title} maxLength={MAX_TITLE_CHARS} autoComplete="off" autoFocus placeholder={t.tasks.namePlaceholder} onChange={(event) => setTitle(event.target.value)} />
      </label>
      <label>
        {t.tasks.description}
        <textarea id="task-description" rows={4} value={description} aria-invalid={tooLong} onChange={(event) => setDescription(event.target.value)} />
      </label>
      {tooLong && <Problem text={t.tasks.tooLong} />}
      <label>
        {t.tasks.who}
        <select value={who.id} onChange={(event) => setEmployee(Number(event.target.value))}>
          {forja.employees.map((item) => <option key={item.id} value={item.id}>{item.name}</option>)}
        </select>
      </label>
      <Problem text={error} />
      <div className="actions">
        <button type="submit" className="button primary" data-do="create-task" disabled={busy || !forja.online || !title.trim() || tooLong}>{t.tasks.create}</button>
        <button type="button" className="button" onClick={onClose}>{t.common.cancel}</button>
      </div>
    </form>
  );
}
