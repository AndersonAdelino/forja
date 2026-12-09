import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import Runs from "./Runs";

export type DaemonEvent = {
  seq: number;
  event_type: string;
  payload_json: string;
  created_at: number;
};

type DaemonMetrics = {
  daemonVersion: string;
  processId: number;
  uptimeSeconds: number;
  privateBytes: number;
  workingSetBytes: number;
  cpuPercentSinceStart: number;
};

type DiagnosticsSnapshot = {
  version: string;
  daemon: DaemonMetrics;
  ipcLatencyMs: number;
  events: DaemonEvent[];
};

type ConnectionState = "connecting" | "online" | "offline";

function eventSummary(event: DaemonEvent): string {
  try {
    const payload = JSON.parse(event.payload_json) as { status?: unknown };
    if (payload.status === "running") return "Daemon started";
    if (payload.status === "stopped") return "Daemon stopped";
  } catch {
    // The event type below remains useful if a future payload is not JSON.
  }
  return event.event_type;
}

function eventTime(timestamp: number): string {
  return new Date(timestamp * 1000).toLocaleString("en-US", {
    day: "2-digit",
    month: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

function megabytes(bytes: number): string {
  return (bytes / 1_048_576).toFixed(1);
}

function uptime(seconds: number): string {
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  if (hours > 0) return `${hours}h ${minutes}m`;
  if (minutes > 0) return `${minutes}m ${seconds % 60}s`;
  return `${seconds}s`;
}

export default function App() {
  const [snapshot, setSnapshot] = useState<DiagnosticsSnapshot | null>(null);
  const [connection, setConnection] = useState<ConnectionState>("connecting");
  const [message, setMessage] = useState("Starting the local core…");

  const refresh = useCallback(async () => {
    setConnection("connecting");
    setMessage("Querying the daemon over authenticated IPC…");
    try {
      const next = await invoke<DiagnosticsSnapshot>("get_diagnostics");
      setSnapshot(next);
      setConnection("online");
      setMessage(`Authenticated IPC · ${next.ipcLatencyMs} ms`);
      requestAnimationFrame(() => {
        requestAnimationFrame(() => {
          void getCurrentWindow().setTitle("Forja · Online");
        });
      });
    } catch (error) {
      setSnapshot(null);
      setConnection("offline");
      setMessage(String(error));
      void getCurrentWindow().setTitle("Forja · Offline");
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  // Reported by the run poller. It only connects, so a stopped daemon stays stopped.
  const reachable = useCallback(
    (alive: boolean) => {
      if (alive && connection === "offline") void refresh();
      if (!alive && connection === "online") {
        setSnapshot(null);
        setConnection("offline");
        setMessage("The daemon is not responding.");
        void getCurrentWindow().setTitle("Forja · Offline");
      }
    },
    [connection, refresh],
  );

  const metrics = [
    {
      label: "Daemon memory",
      value: snapshot ? `${megabytes(snapshot.daemon.privateBytes)} MB` : "—",
      note: snapshot ? `private commit · WS ${megabytes(snapshot.daemon.workingSetBytes)} MB` : "waiting for connection",
    },
    {
      label: "Daemon CPU",
      value: snapshot ? `${snapshot.daemon.cpuPercentSinceStart.toFixed(2)}%` : "—",
      note: "average since start",
    },
    {
      label: "Uptime",
      value: snapshot ? uptime(snapshot.daemon.uptimeSeconds) : "—",
      note: snapshot ? `PID ${snapshot.daemon.processId}` : "waiting for connection",
    },
    {
      label: "IPC latency",
      value: snapshot ? `${snapshot.ipcLatencyMs} ms` : "—",
      note: "connect + ping + metrics + replay",
    },
  ];
  const latestSequence = snapshot?.events.at(-1)?.seq;

  return (
    <main className="shell">
      <header className="topbar">
        <a className="wordmark" href="#overview" aria-label="Forja, home">
          <span className="brand-mark" aria-hidden="true">F</span>
          <span>FORJA</span>
        </a>
        <div className="release">INTELLIGENCE <span>/</span> v{snapshot?.version ?? "0.0.4"}</div>
      </header>

      <section className="hero" id="overview" aria-labelledby="page-title">
        <div>
          <p className="eyebrow">Local execution · Windows</p>
          <h1 id="page-title">Core under control.</h1>
          <p className="intro">
            Start the test agent, follow its output and cancel at any time. No cloud.
          </p>
        </div>
        <div className={`connection connection--${connection}`} role="status" aria-live="polite">
          <span className="connection-dot" aria-hidden="true" />
          <div>
            <span className="connection-label">
              {connection === "connecting" ? "Connecting" : connection === "online" ? "Online" : "Offline"}
            </span>
            <span className="connection-message">{message}</span>
          </div>
        </div>
      </section>

      <Runs onReachable={reachable} />

      <section className="metrics" aria-label="Daemon metrics">
        {metrics.map((metric, index) => (
          <article className="metric" key={metric.label}>
            <span className="metric-index" aria-hidden="true">0{index + 1}</span>
            <h2>{metric.label}</h2>
            <strong>{metric.value}</strong>
            <p>{metric.note}</p>
          </article>
        ))}
      </section>

      <section className="journal" aria-labelledby="journal-title">
        <div className="section-heading">
          <div>
            <p className="eyebrow">SQLite persistence</p>
            <h2 id="journal-title">Event journal</h2>
          </div>
          <div className="journal-actions">
            <span className="sequence">SEQ {latestSequence ?? "—"}</span>
            <button
              className="refresh-button"
              type="button"
              onClick={() => void refresh()}
              disabled={connection === "connecting"}
            >
              {connection === "connecting" ? "Syncing" : connection === "offline" ? "Reconnect" : "Refresh"}
            </button>
          </div>
        </div>
        {snapshot && snapshot.events.length > 0 ? (
          <ol className="event-list" aria-label="Latest events">
            {snapshot.events.slice().reverse().map((event) => (
              <li className="event-row" key={event.seq}>
                <span className="event-seq">#{event.seq.toString().padStart(4, "0")}</span>
                <span className="event-summary">{eventSummary(event)}</span>
                <time className="event-time" dateTime={new Date(event.created_at * 1000).toISOString()}>
                  {eventTime(event.created_at)}
                </time>
              </li>
            ))}
          </ol>
        ) : (
          <div className="empty-state">
            <span className="empty-line" aria-hidden="true" />
            <p>
              {connection === "offline"
                ? "Connect to the daemon to read the stored journal."
                : "No events stored yet."}
            </p>
          </div>
        )}
      </section>

      <footer className="footer">
        <span>{snapshot ? `PID ${snapshot.daemon.processId} · ` : ""}LOCAL IPC · USER ACL · NO TCP PORT</span>
        <span className="footer-mark" aria-hidden="true">●</span>
      </footer>
    </main>
  );
}
