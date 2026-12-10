// The shell: a narrow rail and one screen at a time.
import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import Home from "./Home";
import { CATALOGUES, I18n, initialLang, read, rememberLang, write, type Lang } from "./i18n";
import Projects from "./Projects";
import Settings from "./Settings";
import FirstRun, { setupReady } from "./FirstRun";
import { getSetupStatus } from "./setup";
import Task from "./Task";
import Tasks from "./Tasks";
import Team from "./Team";
import type { Diagnostics } from "./types";
import { useForja } from "./useForja";

export type View =
  | { name: "home" | "team" | "projects" | "settings" | "setup" }
  | { name: "tasks"; create?: boolean }
  | { name: "task"; id: number };
export type Go = (view: View) => void;

const SKIPPED_KEY = "forja.setupSkipped";

const ICONS = {
  home: <><path d="M3 11l9-7 9 7" /><path d="M5 10v10h14V10" /></>,
  tasks: <path d="M9 6h11M9 12h11M9 18h11M4 6h1M4 12h1M4 18h1" />,
  team: <><circle cx="9" cy="8" r="3.5" /><path d="M3 20c.7-3.5 3-5.5 6-5.5s5.3 2 6 5.5" /><path d="M16 5a3.5 3.5 0 010 6.5M18 15c1.8.8 2.8 2.5 3 5" /></>,
  projects: <path d="M3 7a2 2 0 012-2h4l2 2h8a2 2 0 012 2v8a2 2 0 01-2 2H5a2 2 0 01-2-2z" />,
  settings: <><circle cx="12" cy="12" r="3" /><path d="M12 3v3M12 18v3M3 12h3M18 12h3M5.6 5.6l2.1 2.1M16.3 16.3l2.1 2.1M18.4 5.6l-2.1 2.1M7.7 16.3l-2.1 2.1" /></>,
};

export default function App() {
  const [lang, setLang] = useState<Lang>(initialLang);
  const t = CATALOGUES[lang];
  const forja = useForja();
  const [view, setView] = useState<View>({ name: "home" });
  const [diagnostics, setDiagnostics] = useState<Diagnostics | null>(null);
  const main = useRef<HTMLElement>(null);
  // Until the launch attempt ends, a failed poll only means the daemon is still starting.
  const [booted, setBooted] = useState(false);
  const moved = useRef(false);

  const go = useCallback<Go>((next) => {
    moved.current = true;
    setView(next);
  }, []);

  // Starts the daemon if needed; everything else only connects.
  const refresh = useCallback(async () => {
    try {
      setDiagnostics(await invoke<Diagnostics>("get_diagnostics"));
      await forja.reload();
    } catch {
      setDiagnostics(null);
      void getCurrentWindow().setTitle(t.windowOffline);
    }
    setBooted(true);
  }, [forja.reload, t]);

  useEffect(() => {
    void refresh();
    // Once, at launch.
  }, []);

  useEffect(() => {
    if (forja.online === null || (!forja.online && !booted)) return;
    // Set after the screen painted: the benchmark scripts wait for this title.
    requestAnimationFrame(() => requestAnimationFrame(() =>
      void getCurrentWindow().setTitle(forja.online ? t.windowOnline : t.windowOffline)));
  }, [forja.online, booted, t]);

  // First run: the checklist until the computer is ready and there is a project.
  const decided = useRef(false);
  useEffect(() => {
    if (!forja.online || decided.current) return;
    decided.current = true;
    if (read(SKIPPED_KEY)) return;
    if (forja.projects.length === 0) {
      setView({ name: "setup" });
      return;
    }
    getSetupStatus()
      .then((status) => { if (!setupReady(status) && !moved.current) setView({ name: "setup" }); })
      .catch(() => undefined);
  }, [forja.online, forja.projects.length]);

  const leaveSetup = useCallback(() => {
    write(SKIPPED_KEY, "yes");
    go({ name: "home" });
  }, [go]);

  useEffect(() => {
    document.documentElement.lang = lang;
  }, [lang]);

  const screen = view.name === "task" ? `task-${view.id}` : view.name;
  useEffect(() => {
    if (moved.current) main.current?.focus();
    main.current?.scrollTo(0, 0);
  }, [screen]);

  const waitingCount = (forja.waiting?.items.length ?? 0) + forja.tasks.filter((task) => task.state === "review").length;
  const current = view.name === "task" ? "tasks" : view.name;

  const item = (name: keyof typeof ICONS) => (
    <button type="button" className={`nav nav--${name}`} data-do={`nav-${name}`} aria-current={current === name ? "page" : undefined} onClick={() => go({ name })}>
      <svg aria-hidden="true" width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.7" strokeLinecap="round" strokeLinejoin="round">{ICONS[name]}</svg>
      {t.nav[name]}
      {name === "home" && waitingCount > 0 && (
        <span className="badge"><span aria-hidden="true">{waitingCount}</span><span className="sr-only">{t.navWaiting(waitingCount)}</span></span>
      )}
    </button>
  );

  return (
    <I18n.Provider value={{ lang, t }}>
      <div className="app">
        <nav className="rail" aria-label={t.nav.label}>
          <svg role="img" aria-label={t.appName} width="34" height="34" viewBox="0 0 40 40" className="logo">
            <path d="M4 12h23c0 5 4 8 9 8v3H27c-3 0-5 2-5 5h4l3 6H9l3-6h4c0-3-2-5-5-6-4-1-7-4-7-10z" fill="#ff8a3d" />
          </svg>
          {item("home")}
          {item("tasks")}
          {item("team")}
          {item("projects")}
          {item("settings")}
        </nav>
        <main ref={main} tabIndex={-1} data-screen={view.name}>
          {booted && forja.online === false && (
            <p className="offline" role="alert">
              {t.common.offline}{" "}
              <button type="button" className="button" data-do="reconnect" onClick={() => void refresh()}>{t.common.reconnect}</button>
            </p>
          )}
          {view.name === "home" && <Home forja={forja} go={go} />}
          {view.name === "tasks" && <Tasks forja={forja} create={view.create} go={go} />}
          {view.name === "task" && <Task key={view.id} forja={forja} id={view.id} go={go} />}
          {view.name === "team" && <Team forja={forja} go={go} />}
          {view.name === "projects" && <Projects forja={forja} />}
          {view.name === "setup" && <FirstRun forja={forja} onDone={leaveSetup} />}
          {view.name === "settings" && (
            <Settings
              forja={forja}
              diagnostics={diagnostics}
              onRefresh={() => void refresh()}
              onLanguage={(next) => { rememberLang(next); setLang(next); }}
              onSetup={() => go({ name: "setup" })}
            />
          )}
        </main>
        {/* Always mounted, so a new request is announced wherever the user is. */}
        <p className="sr-only" aria-live="assertive" data-testid="announce">
          {forja.waiting ? t.permission.announce(forja.waiting.items.length) : ""}
        </p>
      </div>
    </I18n.Provider>
  );
}
