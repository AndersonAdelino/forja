# Validação Genesis v0.0.1 (FOR-10)

Executada em 2026-12-08, Windows 11 10.0.26300, Rust 1.100.1, build **release**, sobre o código do commit que introduz este arquivo.

## Evidências

| Verificação | Comando | Resultado |
|---|---|---|
| Formatação | `cargo fmt --all --check` | passou |
| Lint | `cargo clippy --workspace --all-targets --release -- -D warnings` | passou |
| Testes | `cargo test --workspace --release` | 19 aprovados, 0 falhas |
| Instalador | `pnpm --dir apps/desktop tauri build` | gerado |
| Recuperação UI/daemon | `scripts/smoke-ui.ps1` | passou: daemon sobrevive ao fechamento, é reutilizado na reabertura e recriado após `stop` |
| Instalação e remoção | `scripts/smoke-installer.ps1` | passou: dados preservados após desinstalar |
| Atualização com daemon ativo | verificação manual abaixo | passou |
| Benchmark | `scripts/benchmark-genesis.ps1 -Iterations 20` | executado; cold start inconclusivo, ver [benchmark](GENESIS_BENCHMARK.md) |

Atualização: instalar em diretório isolado (`/S /D=`), iniciar `forjad run`, executar o mesmo instalador por cima. Os dois instaladores saíram com código 0, o daemon encerrou e o log registrou `daemon stopped cleanly`.

## Segurança IPC

Coberto por testes: ACL nega principal fora da DACL, token errado é recusado sem eco, frame acima de 64 KiB é rejeitado, versão de protocolo incompatível gera erro tipado, `Debug` não expõe o token. Não há socket TCP. A capability Tauri é limitada a `core:default` e `set-title`.

## Corrigido nesta validação

- O painel pedia `Replay { after: 0 }` e exibia os 20 eventos **mais antigos**; após cerca de 10 ciclos do daemon a lista congelava. Novo comando `Recent`.
- `forjad stop` retornava antes de o daemon sair, enquanto o hook NSIS substitui `forjad.exe` em seguida. Agora espera até 10 s.

## Limitações conhecidas

- Cold start p95 acima da meta de 2 s (ver benchmark).
- Instalador sem assinatura de código: o SmartScreen pode alertar.
- Máquina sem WebView2 precisa de rede na instalação; esse caso não foi testado.
- O cliente não verifica o dono do named pipe. Outro usuário local que crie o pipe antes do daemon receberia o token (a ACL do daemon continua impedindo o uso por ele) e impediria o daemon de iniciar.
- Mutex de instância é por sessão de logon (`Local\`); uma segunda sessão do mesmo usuário falha ao abrir o pipe em vez de reportar "já em execução".
- `forjad.log` e o journal não têm retenção.
- Não testados: outra máquina, máquina limpa, outro usuário Windows, `/DELETEAPPDATA`, atualização a partir de versão anterior (não existe).

## Rollback

- Usuário: desinstalar pelo Windows. Banco, token e logs permanecem em `%LOCALAPPDATA%\com.groupia.forja`.
- Repositório: nada foi mesclado nem publicado; `main` está intacta. Basta fechar o PR.

## Pendente de decisão humana

Merge, tag e publicação. Heartbeat (v0.0.2) não foi iniciado.
