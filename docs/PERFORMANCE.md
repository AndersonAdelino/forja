# Desempenho

Orçamentos iniciais, não resultados medidos. Referência: Windows 12–24 GB RAM, registrar hardware, SO, build release, método, versão e cenário.

| Métrica | Meta inicial |
|---|---|
| Daemon ocioso | ≤30 MB |
| Forja ociosa incluindo processos WebView associados | ≤250 MB |
| CPU ociosa | próxima de zero |
| Cold start janela utilizável | p95 <2 s |
| Conexão daemon | p95 <500 ms |
| Overhead de first event (Heartbeat) | p95 <150 ms |
| Hard cancel árvore (Heartbeat) | alvo ≤2 s; zero descendentes |
| Jobs duplicados | zero |

Medir árvore completa, preferir private working set/commit com metodologia explícita e registrar working set separado. Repetir cold start (20 rodadas se viável), reportar amostra, p50/p95. Debug separado de release. Medir picos de agentes/builds/QA quando existirem; não prometer limites sem medição. Sem dados: reportar desconhecido.

Filas e payloads limitados, replay paginado, logs com retenção, sem polling agressivo; suspender coleta visual quando janela fechada. Funcionários ociosos sem subprocesso. Scheduler futuro com orçamento adaptativo, reserva de RAM, um job por padrão. Docker/WSL não obrigatório. Cache de dependências só quando seguro e medido. Investigar regressões sem bloquear indefinidamente por metas experimentais.
