// A run's journal as readable rows. The raw log lives in the developer tools.
import { useRunEvents } from "./useRunEvents";
import { useT, type Catalogue } from "./i18n";
import type { PermissionEventPayload } from "./permissions";
import type { DaemonEvent } from "./types";

type Row = { key: number; tone: "plain" | "ok" | "bad" | "ask"; label: string; text: string; note?: string };

const MAX_ROWS = 60;
const MAX_SAID = 600;
const baseNames = (paths: string[]) => paths.map((path) => path.split(/[\\/]/).pop()).join(", ");

function toRows(events: DaemonEvent[], t: Catalogue): Row[] {
  const rows: Row[] = [];
  for (const event of events) {
    const payload = JSON.parse(event.payload_json) as { stream?: string; text?: string; title?: string; status?: string; message?: string };
    const last = rows.at(-1);
    const key = event.seq;
    if (event.event_type === "run_output") {
      if (payload.stream === "stderr" || !payload.text) continue;
      if (last?.label === t.activity.said) last.text += payload.text;
      else rows.push({ key, tone: "plain", label: t.activity.said, text: payload.text });
    } else if (event.event_type === "run_tool_call") {
      const status = t.activity.status[payload.status as keyof Catalogue["activity"]["status"]];
      const tone = payload.status === "completed" ? "ok" : payload.status === "failed" ? "bad" : "plain";
      // An update only changes how a call went, and often carries its id instead of its title.
      // ponytail: without a call id in the journal, an untitled update goes to the oldest open call.
      const unfinished = rows.filter((row) => row.label === t.activity.action && row.tone === "plain");
      const open = unfinished.find((row) => row.text === payload.title) ?? (payload.status === "pending" ? undefined : unfinished[0]);
      if (open) Object.assign(open, { tone, note: status });
      else rows.push({ key, tone, label: t.activity.action, text: payload.title ?? "", note: status });
    } else if (event.event_type === "run_permission") {
      const note = JSON.parse(event.payload_json) as PermissionEventPayload;
      if (note.decision === "mode") continue;
      const label = note.decision === "pending" ? t.activity.asked
        : note.decision === "denied" ? (note.source === "timeout" ? t.activity.timedOut : t.activity.denied)
          : note.source === "user" ? t.activity.allowed : t.activity.auto;
      const tone = note.decision === "pending" ? "ask" : note.decision === "denied" ? "bad" : "ok";
      rows.push({ key, tone, label, text: baseNames(note.paths) || note.title });
    } else if (event.event_type === "run_error") {
      rows.push({ key, tone: "bad", label: t.activity.problem, text: payload.message ?? "" });
    } else if (event.event_type === "run_output_truncated" || event.event_type === "run_events_truncated") {
      rows.push({ key, tone: "plain", label: t.activity.cut, text: "" });
    } else if (event.event_type === "run_output_compacted") {
      rows.push({ key, tone: "plain", label: t.activity.older, text: "" });
    }
  }
  return rows.slice(-MAX_ROWS);
}

export default function Activity({ runId, beat }: { runId: number; beat: number }) {
  const { t } = useT();
  const rows = toRows(useRunEvents(runId, beat), t);
  return (
    <section aria-labelledby="activity-title">
      <h2 id="activity-title">{t.activity.title}</h2>
      {rows.length === 0 ? (
        <p className="muted">{t.activity.empty}</p>
      ) : (
        <ol className="activity" data-testid="activity">
          {rows.map((row) => (
            <li key={row.key} data-tone={row.tone}>
              <span className="activity-label">{row.label}</span>
              <span className="activity-text" title={row.text}>
                {row.text.length > MAX_SAID ? `…${row.text.slice(-MAX_SAID)}` : row.text.trim()}
              </span>
              {row.note && <span className="muted">{row.note}</span>}
            </li>
          ))}
        </ol>
      )}
    </section>
  );
}
