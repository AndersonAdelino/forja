// Inline confirmation of a destructive action (no browser modal). Escape keeps.
type Props = {
  label: string;
  question: string;
  action: string;
  busy: boolean;
  onConfirm: () => void;
  onCancel: () => void;
};

export default function Confirm({ label, question, action, busy, onConfirm, onCancel }: Props) {
  return (
    <div className="project-confirm" role="group" aria-label={label} onKeyDown={(event) => event.key === "Escape" && onCancel()}>
      <span role="alert">{question}</span>
      <button type="button" className="refresh-button danger-button" disabled={busy} onClick={onConfirm}>
        {action}
      </button>
      <button type="button" className="refresh-button" onClick={onCancel} autoFocus>
        Keep
      </button>
    </div>
  );
}
