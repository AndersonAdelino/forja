// Small pieces shared by the screens.
import { useState, type ReactNode } from "react";
import { readable, useT } from "./i18n";
import type { ForjaApi } from "./useForja";

/** One action at a time, with the daemon's refusal in plain words; polls again afterwards. */
export function useAction(reload: () => Promise<void>) {
  const { t } = useT();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const act = async (work: () => Promise<unknown>, done?: () => void) => {
    setBusy(true);
    setError("");
    try {
      await work();
      done?.();
    } catch (failure) {
      setError(readable(failure, t));
    }
    await reload();
    setBusy(false);
  };
  return { busy, error, act, setError };
}

export const Problem = ({ text }: { text: string }) => (text ? <p className="problem" role="alert">{text}</p> : null);

/** A path with its middle cut; the full value stays on hover and for screen readers. */
export function Path({ value }: { value: string }) {
  const parts = value.split(/[\\/]/).filter(Boolean);
  const short = parts.length > 3 ? `${parts[0]}\\…\\${parts.slice(-2).join("\\")}` : value;
  return <code title={value}>{short}</code>;
}

type ConfirmProps = {
  /** The button that asks. */
  label: string;
  question: string;
  action: string;
  busy: boolean;
  onConfirm: () => Promise<unknown> | void;
  ariaLabel?: string;
  name?: string;
};

/** Inline confirmation of a destructive action (no browser modal). Escape keeps. */
export function Confirm({ label, question, action, busy, onConfirm, ariaLabel, name }: ConfirmProps) {
  const { t } = useT();
  const [open, setOpen] = useState(false);
  if (!open) {
    return (
      <button type="button" className="link danger" data-do={name} disabled={busy} aria-label={ariaLabel} onClick={() => setOpen(true)}>
        {label}
      </button>
    );
  }
  return (
    <div className="confirm" role="group" aria-label={label} onKeyDown={(event) => event.key === "Escape" && setOpen(false)}>
      <span role="alert">{question}</span>
      <button type="button" className="button danger" data-do="confirm" disabled={busy} onClick={() => { setOpen(false); void onConfirm(); }}>
        {action}
      </button>
      <button type="button" className="button" data-do="keep" onClick={() => setOpen(false)} autoFocus>
        {t.common.keep}
      </button>
    </div>
  );
}

export function ProjectPicker({ forja }: { forja: ForjaApi }) {
  const { t } = useT();
  if (!forja.project) return null;
  if (forja.projects.length < 2) return <p className="kicker">{forja.project.name}</p>;
  return (
    <p className="kicker">
      <select aria-label={t.common.project} value={forja.project.id} onChange={(event) => forja.chooseProject(Number(event.target.value))}>
        {forja.projects.map((item) => <option key={item.id} value={item.id}>{item.name}</option>)}
      </select>
    </p>
  );
}

export function Header({ title, forja, children }: { title: string; forja?: ForjaApi; children?: ReactNode }) {
  return (
    <header className="page-head">
      <div>
        {forja && <ProjectPicker forja={forja} />}
        <h1>{title}</h1>
      </div>
      {children}
    </header>
  );
}

export const byteLength = (text: string) => new TextEncoder().encode(text).length;
