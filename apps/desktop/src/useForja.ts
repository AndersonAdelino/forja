// The one poller. It only connects (a stopped daemon stays stopped) and rests while hidden.
import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listEmployees, type Employee } from "./employees";
import { getEvidence, type Evidence } from "./evidence";
import { read, write } from "./i18n";
import { listPendingPermissions, type PendingPermission } from "./permissions";
import { isActive, type Project, type Run } from "./types";
import { getWorkItem, listWorkItems, type WorkItem } from "./workItems";

/** The requests of the one active run that wait for the human. */
export type Waiting = { run: Run; at: number; items: PendingPermission[]; task: WorkItem | null; who: string | null };

export type Forja = {
  /** `null` until the first poll answered. */
  online: boolean | null;
  projects: Project[];
  project: Project | null;
  employees: Employee[];
  tasks: WorkItem[];
  runs: Run[];
  /** By run id: `null` when the run has none, absent while not read yet. */
  evidence: Record<number, Evidence | null>;
  waiting: Waiting | null;
  /** Grows with every successful poll, for views that read more on their own. */
  beat: number;
};

const EMPTY: Forja = {
  online: null, projects: [], project: null, employees: [], tasks: [], runs: [], evidence: {}, waiting: null, beat: 0,
};

const PROJECT_KEY = "forja.project";

export function useForja() {
  const [state, setState] = useState<Forja>(EMPTY);
  const chosen = useRef(Number(read(PROJECT_KEY)) || 0);
  const evidence = useRef<Record<number, Evidence | null>>({});
  const names = useRef<Record<number, string>>({});
  const beat = useRef(0);
  const kick = useRef<() => Promise<void>>(async () => undefined);

  const poll = useCallback(async () => {
    const runs = await invoke<Run[]>("list_runs");
    const projects = await invoke<Project[]>("list_projects");
    const project = projects.find((item) => item.id === chosen.current) ?? projects[0] ?? null;
    const employees = project ? await listEmployees(project.id) : [];
    const tasks = project ? await listWorkItems(project.id) : [];
    for (const employee of employees) names.current[employee.id] = employee.name;
    for (const task of tasks) {
      if (task.state !== "review" || task.run_id === null) continue;
      const known = evidence.current[task.run_id];
      if (known === null || (known && known.state !== "running")) continue;
      try {
        evidence.current[task.run_id] = await getEvidence(task.run_id);
      } catch (failure) {
        // Recorded before the item reaches review, so "not found" is final.
        if (String(failure).startsWith("NotFound")) evidence.current[task.run_id] = null;
      }
    }

    let waiting: Waiting | null = null;
    const run = runs.find(isActive);
    if (run) {
      const items = await listPendingPermissions(run.id).catch(() => [] as PendingPermission[]);
      if (items.length > 0) {
        const task = run.work_item_id === null ? null : await getWorkItem(run.work_item_id).catch(() => null);
        if (task && !names.current[task.employee_id]) {
          for (const employee of await listEmployees(task.project_id)) names.current[employee.id] = employee.name;
        }
        waiting = { run, at: Date.now(), items, task, who: task ? (names.current[task.employee_id] ?? null) : null };
      }
    }
    beat.current += 1;
    setState({
      online: true, projects, project, employees, tasks, runs,
      evidence: { ...evidence.current }, waiting, beat: beat.current,
    });
    return runs.some(isActive) || Object.values(evidence.current).some((item) => item?.state === "running");
  }, []);

  useEffect(() => {
    let timer: number | undefined;
    let stopped = false;
    let running: Promise<void> | null = null;
    let again = false;
    const cycle = async () => {
      let busy = false;
      do {
        again = false;
        try {
          busy = await poll();
        } catch {
          if (!stopped) setState((current) => ({ ...current, online: false, waiting: null }));
        }
      } while (again && !stopped);
      running = null;
      if (!stopped) timer = window.setTimeout(() => void tick(), busy ? 400 : 1500);
    };
    // Resolves after a poll that started no earlier than the call.
    const tick = () => {
      window.clearTimeout(timer);
      if (stopped || document.visibilityState === "hidden") return Promise.resolve();
      if (running) again = true;
      else running = cycle();
      return running;
    };
    kick.current = tick;
    const onVisibility = () => void tick();
    document.addEventListener("visibilitychange", onVisibility);
    void tick();
    return () => {
      stopped = true;
      window.clearTimeout(timer);
      document.removeEventListener("visibilitychange", onVisibility);
    };
  }, [poll]);

  const reload = useCallback(() => kick.current(), []);
  const chooseProject = useCallback((id: number) => {
    chosen.current = id;
    write(PROJECT_KEY, String(id));
    void kick.current();
  }, []);

  return { ...state, reload, chooseProject };
}

export type ForjaApi = ReturnType<typeof useForja>;

export type SmithState = "idle" | "working" | "testing" | "waiting";

/** What a task is doing, from its record and its evidence only. */
export function taskState(task: WorkItem, evidence: Forja["evidence"]) {
  return task.state === "review" && task.run_id !== null && evidence[task.run_id]?.state === "running"
    ? "testing"
    : task.state;
}

export function employeeStatus(forja: Forja, employeeId: number): { state: SmithState; task: WorkItem | null } {
  const mine = forja.tasks.filter((task) => task.employee_id === employeeId);
  const find = (wanted: string) => mine.find((task) => taskState(task, forja.evidence) === wanted);
  const working = find("running");
  if (working) return { state: "working", task: working };
  const testing = find("testing");
  if (testing) return { state: "testing", task: testing };
  const waiting = find("review");
  if (waiting) return { state: "waiting", task: waiting };
  return { state: "idle", task: null };
}
