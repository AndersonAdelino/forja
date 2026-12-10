// The one moment that needs the human right now.
import { useEffect, useState } from "react";
import { readable, useT } from "./i18n";
import { answerPermission, type PendingPermission } from "./permissions";
import { Path, Problem } from "./ui";
import type { ForjaApi, Waiting } from "./useForja";

export default function Permission({ forja, waiting }: { forja: ForjaApi; waiting: Waiting }) {
  const { t } = useT();
  const [now, setNow] = useState(() => Date.now());
  const [answering, setAnswering] = useState(false);
  const [error, setError] = useState("");

  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, []);

  const decide = async (item: PendingPermission, allow: boolean) => {
    setAnswering(true);
    setError("");
    try {
      await answerPermission(waiting.run.id, item.request_id, allow, true);
    } catch (failure) {
      setError(/NotFound|Conflict/.test(String(failure)) ? t.permission.gone : readable(failure, t));
    }
    await forja.reload();
    setAnswering(false);
  };

  const who = waiting.who ?? t.permission.someone;
  return (
    <>
      <ul className="requests">
        {waiting.items.map((item) => {
          const wants = t.permission.wants[item.kind as keyof typeof t.permission.wants] ?? t.permission.wants.other;
          const seconds = Math.max(0, Math.ceil((item.expires_in_ms - Math.max(0, now - waiting.at)) / 1000));
          return (
            <li key={item.request_id} className="request">
              <div className="grow">
                <h2>{wants(who)}</h2>
                {waiting.task && <p className="muted">{waiting.task.title}</p>}
                {item.paths.length > 0 && (
                  <p className="request-paths">
                    {item.paths.map((path) => <code key={path} title={path}>{path.split(/[\\/]/).pop()}</code>)}
                  </p>
                )}
                <details>
                  <summary>{t.permission.request}</summary>
                  <p><code>{item.title}</code></p>
                  {item.paths.map((path) => <p key={path}><Path value={path} /></p>)}
                </details>
                <p className="muted" data-testid="countdown">{t.permission.expires(seconds)}</p>
              </div>
              <div className="actions">
                <button type="button" className="button primary big" data-do="allow" disabled={answering} onClick={() => void decide(item, true)}>
                  {t.permission.allow}
                </button>
                <button type="button" className="button big" data-do="deny" disabled={answering} onClick={() => void decide(item, false)}>
                  {t.permission.deny}
                </button>
              </div>
            </li>
          );
        })}
      </ul>
      <Problem text={error} />
    </>
  );
}
