import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import Developer from "./Developer";
import { LANGUAGE_NAMES, read, useT, write, type Lang } from "./i18n";
import type { Diagnostics } from "./types";
import { Header } from "./ui";
import type { ForjaApi } from "./useForja";

type Props = {
  forja: ForjaApi;
  diagnostics: Diagnostics | null;
  onRefresh: () => void;
  onLanguage: (lang: Lang) => void;
  onSetup: () => void;
};

const DEVELOPER_KEY = "forja.developer";

export default function Settings({ forja, diagnostics, onRefresh, onLanguage, onSetup }: Props) {
  const { t, lang, duration } = useT();
  const [developer, setDeveloper] = useState(() => read(DEVELOPER_KEY) === "on");
  const [model, setModel] = useState("");
  useEffect(() => {
    invoke<string>("opencode_model").then(setModel).catch(() => setModel(""));
  }, []);
  const number = (value: number) => new Intl.NumberFormat(lang, { maximumFractionDigits: 2 }).format(value);
  const facts: [string, string][] = diagnostics
    ? [
        [t.settings.version, diagnostics.version],
        [t.settings.pid, String(diagnostics.daemon.processId)],
        [t.settings.memory, `${number(diagnostics.daemon.privateBytes / 1_048_576)} MB`],
        [t.settings.workingSet, `${number(diagnostics.daemon.workingSetBytes / 1_048_576)} MB`],
        [t.settings.cpu, `${number(diagnostics.daemon.cpuPercentSinceStart)}%`],
        [t.settings.uptime, duration(diagnostics.daemon.uptimeSeconds)],
        [t.settings.latency, `${diagnostics.ipcLatencyMs} ms`],
      ]
    : [];
  if (model) facts.push([t.settings.model, model]);

  return (
    <div className="page">
      <Header title={t.settings.title} />
      <section aria-labelledby="lang-title">
        <h2 id="lang-title">{t.settings.language}</h2>
        <select id="language" aria-labelledby="lang-title" value={lang} onChange={(event) => onLanguage(event.target.value as Lang)}>
          {Object.entries(LANGUAGE_NAMES).map(([value, name]) => <option key={value} value={value} lang={value}>{name}</option>)}
        </select>
      </section>
      <section aria-labelledby="service-title">
        <h2 id="service-title">{t.settings.service}</h2>
        <p className={`service service--${forja.online ? "on" : "off"}`} role="status" data-testid="service">
          {forja.online ? t.settings.online : t.settings.offline}
        </p>
        <div className="actions">
          {!forja.online && <button type="button" className="button" onClick={onRefresh}>{t.common.reconnect}</button>}
          <button type="button" className="button" data-do="open-setup" onClick={onSetup}>{t.setup.open}</button>
        </div>
        <details onToggle={(event) => event.currentTarget.open && onRefresh()}>
          <summary>{t.common.details}</summary>
          <dl className="facts-list">
            {facts.map(([label, value]) => (
              <div key={label}><dt>{label}</dt><dd>{value}</dd></div>
            ))}
          </dl>
        </details>
      </section>
      <section aria-labelledby="developer-title">
        <h2 id="developer-title">{t.settings.developer}</h2>
        <label className="switch">
          <input
            type="checkbox"
            id="developer"
            checked={developer}
            onChange={(event) => {
              setDeveloper(event.target.checked);
              write(DEVELOPER_KEY, event.target.checked ? "on" : "off");
              if (event.target.checked) onRefresh();
            }}
          />
          {t.settings.developerSwitch}
        </label>
      </section>
      {developer && <Developer forja={forja} journal={diagnostics?.events ?? []} onRefresh={onRefresh} />}
    </div>
  );
}
