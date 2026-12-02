import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";

type Bootstrap = {
  version: string;
};

type ConnectionState = "connecting" | "offline";

const initialMetrics = [
  { label: "Memória do daemon", value: "—", note: "aguardando conexão" },
  { label: "CPU do daemon", value: "—", note: "aguardando conexão" },
  { label: "Tempo ativo", value: "—", note: "aguardando conexão" },
  { label: "Latência IPC", value: "—", note: "aguardando conexão" },
];

export default function App() {
  const [version, setVersion] = useState("0.0.1");
  const [connection, setConnection] = useState<ConnectionState>("connecting");
  const [message, setMessage] = useState("Inicializando o núcleo local…");

  useEffect(() => {
    let active = true;
    invoke<Bootstrap>("get_bootstrap")
      .then((bootstrap) => {
        if (!active) return;
        setVersion(bootstrap.version);
        setConnection("offline");
        setMessage("Daemon ainda não conectado");
      })
      .catch(() => {
        if (!active) return;
        setConnection("offline");
        setMessage("Não foi possível consultar o núcleo desktop");
      });
    return () => {
      active = false;
    };
  }, []);

  return (
    <main className="shell">
      <header className="topbar">
        <a className="wordmark" href="#overview" aria-label="Forja Genesis, início">
          <span className="brand-mark" aria-hidden="true">F</span>
          <span>FORJA</span>
        </a>
        <div className="release">GENESIS <span>/</span> v{version}</div>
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
            <span className="connection-label">{connection === "connecting" ? "Conectando" : "Offline"}</span>
            <span className="connection-message">{message}</span>
          </div>
        </div>
      </section>

      <section className="metrics" aria-label="Métricas do daemon">
        {initialMetrics.map((metric, index) => (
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
          <span className="sequence">SEQ —</span>
        </div>
        <div className="empty-state">
          <span className="empty-line" aria-hidden="true" />
          <p>O replay aparecerá quando a conexão autenticada estiver ativa.</p>
        </div>
      </section>

      <footer className="footer">
        <span>IPC LOCAL · ACL DO USUÁRIO · SEM PORTA TCP</span>
        <span className="footer-mark" aria-hidden="true">●</span>
      </footer>
    </main>
  );
}
