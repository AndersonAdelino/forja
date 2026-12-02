import { useCallback, useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";

type DaemonEvent = {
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
    if (payload.status === "running") return "Daemon iniciado";
    if (payload.status === "stopped") return "Daemon parado";
  } catch {
    // The event type below remains useful if a future payload is not JSON.
  }
  return event.event_type;
}

function eventTime(timestamp: number): string {
  return new Date(timestamp * 1000).toLocaleString("pt-BR", {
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
  const [message, setMessage] = useState("Inicializando o núcleo local…");

  const refresh = useCallback(async () => {
    setConnection("connecting");
    setMessage("Consultando o daemon por IPC autenticado…");
    try {
      const next = await invoke<DiagnosticsSnapshot>("get_diagnostics");
      setSnapshot(next);
      setConnection("online");
      setMessage(`IPC autenticado · ${next.ipcLatencyMs} ms`);
      requestAnimationFrame(() => {
        requestAnimationFrame(() => {
          void getCurrentWindow().setTitle("Forja — Genesis · Online");
        });
      });
    } catch (error) {
      setSnapshot(null);
      setConnection("offline");
      setMessage(String(error));
      void getCurrentWindow().setTitle("Forja — Genesis · Offline");
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  const metrics = [
    {
      label: "Memória do daemon",
      value: snapshot ? `${megabytes(snapshot.daemon.privateBytes)} MB` : "—",
      note: snapshot ? `commit privado · WS ${megabytes(snapshot.daemon.workingSetBytes)} MB` : "aguardando conexão",
    },
    {
      label: "CPU do daemon",
      value: snapshot ? `${snapshot.daemon.cpuPercentSinceStart.toFixed(2)}%` : "—",
      note: "média desde o início",
    },
    {
      label: "Tempo ativo",
      value: snapshot ? uptime(snapshot.daemon.uptimeSeconds) : "—",
      note: snapshot ? `PID ${snapshot.daemon.processId}` : "aguardando conexão",
    },
    {
      label: "Latência IPC",
      value: snapshot ? `${snapshot.ipcLatencyMs} ms` : "—",
      note: "conexão + ping + métricas + replay",
    },
  ];
  const latestSequence = snapshot?.events.at(-1)?.seq;

  return (
    <main className="shell">
      <header className="topbar">
        <a className="wordmark" href="#overview" aria-label="Forja Genesis, início">
          <span className="brand-mark" aria-hidden="true">F</span>
          <span>FORJA</span>
        </a>
        <div className="release">GENESIS <span>/</span> v{snapshot?.version ?? "0.0.1"}</div>
      </header>

      <section className="hero" id="overview" aria-labelledby="page-title">
        <div>
          <p className="eyebrow">Fundação local · Windows</p>
          <h1 id="page-title">Núcleo sob controle.</h1>
          <p className="intro">
            Diagnóstico direto do daemon. Sem nuvem, sem agentes em segundo plano,
            sem adivinhação.
          </p>
        </div>
        <div className={`connection connection--${connection}`} role="status" aria-live="polite">
          <span className="connection-dot" aria-hidden="true" />
          <div>
            <span className="connection-label">
              {connection === "connecting" ? "Conectando" : connection === "online" ? "Online" : "Offline"}
            </span>
            <span className="connection-message">{message}</span>
          </div>
        </div>
      </section>

      <section className="metrics" aria-label="Métricas do daemon">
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
            <p className="eyebrow">Persistência SQLite</p>
            <h2 id="journal-title">Journal de eventos</h2>
          </div>
          <div className="journal-actions">
            <span className="sequence">SEQ {latestSequence ?? "—"}</span>
            <button
              className="refresh-button"
              type="button"
              onClick={() => void refresh()}
              disabled={connection === "connecting"}
            >
              {connection === "connecting" ? "Sincronizando" : "Atualizar"}
            </button>
          </div>
        </div>
        {snapshot && snapshot.events.length > 0 ? (
          <ol className="event-list" aria-label="Eventos mais recentes">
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
                ? "Conecte ao daemon para recuperar o journal persistido."
                : "Nenhum evento persistido até o momento."}
            </p>
          </div>
        )}
      </section>

      <footer className="footer">
        <span>{snapshot ? `PID ${snapshot.daemon.processId} · ` : ""}IPC LOCAL · ACL DO USUÁRIO · SEM PORTA TCP</span>
        <span className="footer-mark" aria-hidden="true">●</span>
      </footer>
    </main>
  );
}
