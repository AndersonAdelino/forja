// First run (FOR-47): what this computer still needs, in three steps.
import { useCallback, useEffect, useState, type ReactNode } from "react";
import AddProject from "./AddProject";
import { readable, useT } from "./i18n";
import { getSetupStatus, openDownloadPage, openOpencodeLogin, type SetupStatus } from "./setup";
import { Problem } from "./ui";
import type { ForjaApi } from "./useForja";

export const setupReady = (status: SetupStatus) =>
  status.git.reason === "ready" && status.opencode.reason === "ready" && status.opencode_login === "ready";

export default function FirstRun({ forja, onDone }: { forja: ForjaApi; onDone: () => void }) {
  const { t } = useT();
  const [status, setStatus] = useState<SetupStatus | null>(null);
  const [checking, setChecking] = useState(true);
  const [error, setError] = useState("");
  const online = forja.online === true;

  const check = useCallback(async (refresh: boolean) => {
    setChecking(true);
    setError("");
    try {
      setStatus(await getSetupStatus(refresh));
    } catch (failure) {
      setError(readable(failure, t));
    }
    setChecking(false);
  }, [t]);

  useEffect(() => {
    if (online) void check(false);
  }, [online, check]);

  const hasProject = forja.projects.length > 0;
  const ready = status !== null && setupReady(status);
  useEffect(() => {
    if (ready && hasProject) onDone();
  }, [ready, hasProject, onDone]);

  const open = (work: Promise<void>) => void work.catch((failure) => setError(readable(failure, t)));
  const again = (
    <button type="button" className="button" data-do="check-again" disabled={checking || !online} onClick={() => void check(true)}>
      {t.setup.again}
    </button>
  );
  const download = (tool: "git" | "opencode") => (
    <button type="button" className="button primary" data-do={`download-${tool}`} onClick={() => open(openDownloadPage(tool))}>
      {t.setup.download}
    </button>
  );

  const gitDone = status?.git.reason === "ready";
  const aiDone = status?.opencode.reason === "ready" && status.opencode_login === "ready";
  const aiInstalled = status?.opencode.reason === "ready";
  // Until the first result is in, nothing is said to be missing.
  const unknown = status === null;
  const pending = (waiting: string, failed: string) => (checking ? waiting : failed);

  return (
    <div className="page page--narrow">
      <header>
        <h1>{t.setup.title}</h1>
        <p className="muted">{t.setup.intro}</p>
      </header>
      {checking && <p role="status" data-testid="checking">{t.setup.checking}</p>}
      <Problem text={error} />
      <ol className="steps">
        <Step
          number={1}
          done={gitDone}
          title={unknown ? pending(t.setup.git.checking, t.setup.git.unchecked) : gitDone ? t.setup.git.done : t.setup.git.todo}
          help={status?.git.reason === "not_working" ? t.setup.git.broken : t.setup.git.help}
        >
          {unknown && !checking && again}
          {status && !gitDone && <>{download("git")}{again}</>}
        </Step>
        <Step
          number={2}
          done={aiDone}
          title={unknown ? pending(t.setup.ai.checking, t.setup.ai.unchecked) : aiDone ? t.setup.ai.done : aiInstalled ? t.setup.ai.connect : t.setup.ai.install}
          help={unknown || aiDone ? "" : aiInstalled ? t.setup.ai.connectHelp : status?.opencode.reason === "not_working" ? t.setup.ai.broken : t.setup.ai.installHelp}
        >
          {unknown && !checking && again}
          {status && !aiDone && (
            <>
              {aiInstalled ? (
                <button type="button" className="button primary" data-do="login" onClick={() => open(openOpencodeLogin())}>{t.setup.connect}</button>
              ) : download("opencode")}
              {again}
            </>
          )}
        </Step>
        <Step number={3} done={hasProject} title={hasProject ? t.setup.project.done : t.setup.project.todo} help={hasProject ? "" : t.setup.project.help}>
          {!hasProject && <AddProject forja={forja} />}
        </Step>
      </ol>
      <div className="actions">
        <button type="button" className="link" data-do="skip" onClick={onDone}>{t.setup.skip}</button>
      </div>
    </div>
  );
}

function Step({ number, done, title, help, children }: { number: number; done: boolean; title: string; help: string; children: ReactNode }) {
  const { t } = useT();
  return (
    <li className="step" data-done={done} data-testid={`step-${number}`}>
      <span className="step-mark" role="img" aria-label={done ? t.setup.done : t.setup.todo}>{done ? "✓" : number}</span>
      <div className="grow">
        <strong>{title}</strong>
        {help && <p className="muted">{help}</p>}
        <div className="actions">{children}</div>
      </div>
    </li>
  );
}
