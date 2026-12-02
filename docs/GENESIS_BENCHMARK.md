# Benchmark Genesis v0.0.1

Medição local executada em 2026-12-02, em build **release**, a partir de `7fc9a57` mais as alterações FOR-8 então não commitadas. O JSON bruto foi gerado em `artifacts/genesis-benchmark.json` (artefato local, não versionado).

## Ambiente

| Item | Valor |
|---|---|
| CPU | Intel Core i5-10210U, 8 processadores lógicos |
| RAM física | 12.698.243.072 bytes (11,83 GiB) |
| SO | Windows 11 Home Single Language 10.0.26200 |
| WebView2 | 158.0.4370.45 |
| Rust | 1.100.1 (20ddd0171 2026-11-25) |

## Resultados

| Métrica | p50 | p95 / máximo | Meta | Resultado |
|---|---:|---:|---:|---|
| Cold start, 20 amostras | 1693,72 ms | p95 2180,44 ms; máx. 2358,74 ms | p95 <2000 ms | **Não atingida** |
| IPC, 20 amostras | 1 ms | p95 1 ms; máx. 2 ms | p95 <500 ms | Atingida |
| Daemon, commit privado | 1,25 MiB | máx. 1,25 MiB | ≤30 MiB | Atingida |
| Daemon, working set | 6,96 MiB | máx. 6,96 MiB | separado do commit | Medido |
| Desktop + WebView, commit privado | 234,09 MiB | máx. 240,94 MiB | ≤250 MiB | Atingida |
| Desktop + WebView, working set | 364,86 MiB | máx. 366,40 MiB | separado do commit | Medido |
| Desktop + daemon, commit privado máximo combinado | — | 242,19 MiB | informativo | Medido |
| CPU ociosa do daemon no intervalo | — | 0% | próxima de zero | Compatível |
| CPU ociosa da árvore desktop no intervalo | — | 1,4922% | próxima de zero | **Desvio** |

A árvore desktop teve 8 processos em todas as 10 amostras. O máximo combinado soma os máximos independentes de desktop e daemon, portanto é conservador e não representa necessariamente o mesmo instante.

## Método

- **Cold start:** `Start-Process` até o título nativo `Online`, definido após o primeiro diagnóstico renderizado. Cada rodada usou diretório de dados e daemon novos. Caches do SO e WebView2 permaneceram quentes.
- **IPC:** tempo interno de `forjad diagnostics`: conexão named pipe, handshake autenticado, `GetDiagnostics` e replay de um evento. O startup do processo CLI fica fora da medida.
- **Memória:** `PrivateMemorySize64` para commit privado e `WorkingSet64` separadamente. Dez amostras após 2 s de espera, com intervalo de 500 ms. A árvore desktop inclui os WebViews associados e exclui `forjad`.
- **CPU:** delta de `TotalProcessorTime` dividido pelo tempo de parede e pelos 8 processadores lógicos durante a amostragem. Na janela, a CPU do daemon usa `GetProcessTimes` e é a média desde o startup.
- **Percentis:** nearest-rank sobre as amostras brutas. Com 10 amostras de memória, p95 é o máximo.

## Desvios e limitações

- O cold start p95 ficou **180,44 ms acima** da meta. As duas maiores rodadas foram 2180,44 e 2358,74 ms; as demais ficaram abaixo de 2 s. A causa não foi isolada. Não há evidência para atribuir o desvio ao daemon, WebView ou sistema sem um profile adicional.
- A CPU desktop de 1,4922% não é “próxima de zero”. A janela permaneceu visível e a fonte do consumo não foi identificada. A UI não faz polling automático; atualização ocorre apenas por ação do usuário. Isso não elimina atividade do WebView ou do SO.
- O orçamento de 250 MiB usa commit privado, conforme a metodologia escolhida. O working set de 366,40 MiB não foi escondido nem comparado a um orçamento diferente.
- Medição de uma única máquina, sem agentes, builds ou carga de trabalho. Não representa Heartbeat nem cenários de produção futuros.

## Reprodução

```powershell
cargo build --workspace --release
pnpm --dir apps/desktop build
pnpm --dir apps/desktop tauri build --no-bundle
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/benchmark-genesis.ps1 -Iterations 20
```

Validação associada: `cargo test --workspace --release` com 19 testes aprovados e `cargo clippy --workspace --all-targets --release -- -D warnings` sem findings.
