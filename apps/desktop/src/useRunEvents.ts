import { useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { DaemonEvent } from "./types";

/** Journal events of one run, extended on every poll beat. */
export function useRunEvents(runId: number | null, beat: number) {
  const [state, setState] = useState<{ id: number | null; events: DaemonEvent[] }>({ id: null, events: [] });
  const cursor = useRef({ id: 0, seq: 0, reading: false });

  useEffect(() => {
    if (runId === null) return;
    if (cursor.current.id !== runId) cursor.current = { id: runId, seq: 0, reading: false };
    const mine = cursor.current;
    if (mine.reading) return;
    mine.reading = true;
    void (async () => {
      const first = mine.seq === 0;
      const fresh: DaemonEvent[] = [];
      // Bounded per beat so a large output never blocks the controls.
      for (let page = 0; page < 5; page += 1) {
        const events = await invoke<DaemonEvent[]>("run_output", { id: runId, after: mine.seq }).catch(() => []);
        if (events.length === 0) break;
        mine.seq = events[events.length - 1].seq;
        fresh.push(...events);
      }
      mine.reading = false;
      if (cursor.current === mine && (first || fresh.length > 0)) {
        setState((current) => ({ id: runId, events: first || current.id !== runId ? fresh : [...current.events, ...fresh] }));
      }
    })();
  }, [runId, beat]);

  return state.id === runId ? state.events : [];
}
