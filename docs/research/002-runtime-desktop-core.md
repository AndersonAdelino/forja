# Pesquisa técnica aprofundada — Forja Runtime & Desktop Core

**Data de verificação:** 1º de dezembro de 2026. Esta pesquisa trata a hipótese Rust + Tauri + React/TypeScript + SQLite como ponto de partida, não como decisão prévia. Não foi presumido acesso ao código privado da Forja; portanto, a arquitetura descrita abaixo é uma proposta de implementação, não uma descrição do estado atual do repositório.

## Arquitetura recomendada para o desktop e o Runtime Manager

A arquitetura com melhor relação entre simplicidade, robustez e capacidade de evolução é **Tauri 2 para a interface, combinado com um daemon Rust separado e executado no contexto do usuário**, em vez de colocar todo o runtime de agentes dentro do processo Tauri. Tauri usa o WebView do sistema operacional — WebView2 no Windows, WKWebView no macOS e WebKitGTK no Linux — enquanto Electron distribui Chromium e Node.js com o aplicativo. Isso dá ao Tauri uma vantagem estrutural de tamanho de distribuição e footprint inicial, embora qualquer número real de RAM/CPU deva ser medido no hardware-alvo da Forja, e não inferido de benchmarks de terceiros. O Electron, por outro lado, oferece um ambiente Chromium homogêneo entre sistemas, ao custo de carregar esse runtime junto com o produto. citeturn995740search0turn995740search2turn995740search6turn995740search9

Fontes: https://v2.tauri.app/concept/architecture/ ; https://v2.tauri.app/concept/process-model/ ; https://www.electronjs.org/docs/latest ; https://www.electronjs.org/docs/latest/tutorial/application-distribution

No Windows, Tauri depende do WebView2. O runtime já vem instalado no Windows 11; o bundler pode instalar/verificar o runtime em versões compatíveis do Windows e também oferece modos de distribuição offline ou com runtime fixo. Esses modos aumentam concretamente o pacote: a documentação do Tauri informa aproximadamente +127 MB para o instalador offline e +180 MB para o runtime fixo. Portanto, para a Forja v0.1, a escolha natural é usar o WebView2 evergreen do sistema e oferecer o modo offline apenas se a PoC demonstrar necessidade de instalações sem acesso à Internet. citeturn995740search1turn995740search5

Fonte: https://v2.tauri.app/reference/webview-versions/ ; https://v2.tauri.app/reference/config/

O Tauri também possui bundling nativo para Windows com MSI/WiX e NSIS e um plugin oficial de atualização. O Electron tem `autoUpdater` integrado no Windows e macOS, mas não fornece um mecanismo de atualização Linux integrado equivalente. Isso não é decisivo sozinho, porém reduz a quantidade de infraestrutura adicional para uma aplicação Tauri multiplataforma. citeturn995740search3turn995740search4turn493801search3turn493801search6

Fontes: https://v2.tauri.app/distribute/windows-installer/ ; https://v2.tauri.app/distribute/windows-installer/ ; https://tauri.app/plugin/updater/ ; https://www.electronjs.org/docs/latest/api/auto-updater

A razão principal para **não embutir o Runtime Manager no processo Tauri** é funcional, não estética. A Forja precisa permitir que a janela seja fechada e os funcionários digitais continuem trabalhando. Um runtime embutido poderia manter o processo Tauri vivo em tray, mas isso acoplaria a continuidade dos jobs ao ciclo de vida da UI, às atualizações do frontend e a crashes do WebView ou shell. Um daemon `forjad` independente permite que a UI seja um cliente descartável: ela pode fechar, atualizar ou reiniciar sem matar jobs em andamento. Roy chega a uma separação semelhante: daemon central, sessões long-lived, clientes finos e persistência para retomada; a implementação de Roy é uma referência arquitetural, não uma fonte de código para reutilização porque o próprio repositório declara a licença como **TBD**. citeturn849865search0

Fonte: https://github.com/strelov1/roy

A recomendação é, portanto:

```text
┌───────────────────────────────────────────────────────────────┐
│                    forja-desktop.exe                          │
│  React/TypeScript                                             │
│        │                                                      │
│        ▼ typed commands/events                                │
│  Tauri Rust shell                                             │
│        │                                                      │
│        ▼ local IPC                                            │
└────────┼───────────────────────────────────────────────────────┘
         │
         │ Named Pipe no Windows
         │ Unix-domain socket no Linux/macOS
         ▼
┌───────────────────────────────────────────────────────────────┐
│                         forjad                                │
│                                                               │
│  Job Scheduler ───── Runtime Manager ───── Agent Adapters      │
│       │                 │                    │                 │
│       │                 │                    ├─ ACP             │
│       │                 │                    ├─ Codex native    │
│       │                 │                    ├─ CLI/JSONL       │
│       │                 │                    └─ SDK/RPC         │
│       │                 │                                      │
│       ▼                 ▼                                      │
│  SQLite/WAL       Process Supervisor                           │
│       │                 │                                      │
│       │                 ├─ Job Object / process tree           │
│       │                 ├─ stdout/stderr/PTY                   │
│       │                 └─ cancellation/timeouts               │
│       ▼                                                        │
│ Event journal                                                  │
│                                                                │
│ Workspace Manager ─ Git worktrees ─ Security Gateway/MCP       │
└────────────────────────────────────────────────────────────────┘
```

Para o IPC entre `forja-desktop` e `forjad`, **não há necessidade de HTTP local, WebSocket ou gRPC na v0.1**. Uma conexão local por named pipe no Windows e Unix-domain socket nos demais sistemas evita abrir uma porta TCP e simplifica autenticação e descoberta. A crate `interprocess` fornece local sockets assíncronos com Tokio, usa named pipes no Windows e sockets locais em Unix, tem suporte explícito a Windows/Linux/macOS e licença `0BSD OR Apache-2.0`. É uma candidata melhor que inventar abstrações de IPC próprias. citeturn229260search7turn229260search8

Fontes: https://docs.rs/interprocess/latest/interprocess/ ; https://github.com/kotauskas/interprocess

O protocolo entre UI e daemon deve ser extremamente pequeno e versionado. Exemplo: `Request { request_id, command }`, `Response { request_id, result }` e `Event { seq, job_id, kind, payload }`, com framing length-prefixed ou NDJSON. O estado durável continua no SQLite; IPC não é a fonte de verdade. Ao reconectar, a UI informa o último `seq` conhecido e recebe replay a partir dali. Essa combinação é mais robusta que confiar em eventos Tauri/WebSocket voláteis.

Entre React e o shell Tauri, os commands e events podem ser gerados de Rust para TypeScript. `tauri-specta` faz exatamente isso para Tauri 2, inclusive geração de tipos de eventos, e usa licença MIT. Porém, em 1º de dezembro de 2026 sua documentação ainda usa versões release candidate do Specta v2 e recomenda pins exatos. Por isso, eu não faria dele uma dependência arquitetural fundamental: a opção conservadora é gerar tipos com `typeshare`, da 1Password, que suporta Rust → TypeScript e é MIT/Apache-2.0; `tauri-specta` pode ser adotado se a PoC mostrar estabilidade suficiente. citeturn229260search0turn229260search1turn229260search2turn229260search4

Fontes: https://github.com/specta-rs/tauri-specta ; https://specta.dev/docs/tauri-specta ; https://github.com/1Password/typeshare

**Limitação concreta do Tauri para a Forja:** Tauri é um shell desktop, não um supervisor de agentes. Seu plugin shell consegue iniciar sidecars e controla permissões de spawn/execute, e desde `tauri-plugin-shell` 2.5.0 há a opção `processGroup`, que em Windows utiliza Job Object para possibilitar matar a árvore de processos. Isso é útil para ferramentas auxiliares, mas não substitui um Runtime Manager que precise persistir sessões, correlacionar eventos, controlar backpressure, detectar processos mortos, reconciliar estado após crash e sobreviver à UI. Além disso, capabilities do Tauri protegem o frontend contra acesso irrestrito às APIs nativas, mas não constituem sandbox para o agente executado pelo daemon. citeturn493801search0turn493801search1turn493801search2turn493801search5

Fontes: https://v2.tauri.app/security/capabilities/ ; https://v2.tauri.app/plugin/shell/ ; https://v2.tauri.app/develop/sidecar/ ; https://tauri.app/release/shell/

O daemon não precisa ser um **Windows Service** na v0.1. Um processo normal no contexto do usuário é suficiente, evita elevação administrativa e simplifica acesso ao Git, CLIs, credenciais e diretórios do usuário. A UI tenta conectar; se não houver daemon, inicia `forjad`; o daemon mantém um lock de instância única e continua rodando enquanto houver jobs ativos ou enquanto uma configuração “manter fábrica ativa” estiver habilitada. Instalação como serviço pode ser reavaliada somente quando aparecer um requisito real de execução antes do login do usuário.

O Runtime Manager deveria ter cinco responsabilidades claras: **descobrir runtimes instalados, iniciar/adotar sessões, normalizar eventos, supervisionar processos e persistir estado operacional**. Ele não deve tentar reimplementar os agent loops de Claude Code, Codex, Gemini, OpenCode ou Pi.

```text
Job
 ├─ execution_id
 ├─ workspace_id
 ├─ runtime_id
 ├─ runtime_session_id?
 ├─ desired_state
 └─ observed_state
          │
          ▼
RuntimeManager
 ├─ AcpAdapter
 ├─ CodexAppServerAdapter
 ├─ JsonlCliAdapter
 └─ PiRpcAdapter
          │
          ▼
ProcessSupervisor
 ├─ spawn
 ├─ stdout/stderr
 ├─ bounded event queue
 ├─ cancellation token
 ├─ timeout
 ├─ Job Object
 └─ exit watcher
```

No Windows, os processos dos agentes devem ser adicionados a um **Job Object**. A API do Windows permite tratar um conjunto de processos como uma unidade, coletar accounting e finalizar todos com `TerminateJobObject`; `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` permite eliminar descendentes se o último handle do job for fechado. Isso é uma defesa fundamental contra órfãos quando `forjad` cai. citeturn493801search8

Fonte: https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects

Tokio é adequado para o supervisor: `tokio::process::Command` oferece subprocessos assíncronos e pipes; entretanto, **dropar um `Child` não mata o processo por padrão**, portanto a política de lifecycle precisa ser explícita. `tokio-util::sync::CancellationToken` fornece cancelamento compartilhado/hierárquico. O módulo de processos também deixa claro que limpeza rigorosa exige observar e aguardar o processo, em vez de confiar apenas no drop. citeturn991347search0turn991347search1turn991347search6

Fontes: https://docs.rs/tokio/latest/tokio/process/struct.Command.html ; https://docs.rs/tokio-util/latest/tokio_util/sync/struct.CancellationToken.html ; https://docs.rs/tokio/latest/tokio/process/

A política recomendada de cancelamento é determinística:

```text
Running
  │
  ├─ runtime-specific cancel available
  │      └─ send cancel/interruption
  │
  ▼
Cancelling
  │ grace timeout
  ▼
Terminating
  │ terminate process tree / Job Object
  ▼
Exited
```

O supervisor deve tentar primeiro o cancelamento de alto nível do runtime, porque esse caminho permite que o agente finalize journal e sessão corretamente. Se não terminar dentro de uma janela configurável, encerra a árvore inteira. O valor da janela deve ser decidido por PoC, não por suposição.

Para agentes headless estruturados, **pipes devem ser o padrão, não PTY**. PTY/ConPTY só deve ser usado em login interativo, comandos que detectem TTY ou runtimes que realmente exijam terminal. `portable-pty`, do projeto WezTerm, é MIT e abstrai PTYs; no Windows, o WezTerm usa ConPTY e documenta a necessidade de versões modernas do Windows. citeturn991347search2turn991347search5

Fontes: https://github.com/wezterm/wezterm/tree/main/pty ; https://github.com/wezterm/wezterm/blob/main/pty/LICENSE.md ; https://github.com/wezterm/wezterm/blob/main/docs/install/windows.md

O pipeline de saída deve ter **backpressure real**. Cada leitor de stdout/stderr alimenta um `mpsc` limitado; um consumer transforma eventos, grava o journal e depois transmite para observadores. Nunca usar uma fila ilimitada entre subprocesso e persistência. Para payloads arbitrários, impor limites de linha e de evento evita que uma ferramenta que imprima megabytes numa única linha faça o daemon alocar memória sem controle. Os tamanhos exatos devem ser definidos pelos testes de compatibilidade.

## Integração com agentes e papel do Agent Client Protocol

A conclusão principal da pesquisa é que **a Forja não deve escolher entre “ACP em tudo” ou “integração nativa em tudo”**. A estratégia mais robusta é **híbrida**: uma interface interna da Forja, ACP como primeiro adaptador quando o runtime oferece uma implementação boa, e adaptadores especializados quando o protocolo nativo oferece lifecycle ou telemetria materialmente melhores.

A situação verificada em 1º de dezembro de 2026 é:

| Runtime | Automação/headless | ACP | Sessões e streaming | Autenticação/assinaturas | Avaliação para Forja |
|---|---|---|---|---|---|
| **Claude Code** | CLI suporta scripting com `-p`; existe Agent SDK oficial. | Não há ACP nativo oficial identificado; integrações existentes usam adaptadores externos. | Sessões são persistidas localmente em JSONL e `--continue`/`--resume` reutilizam o mesmo session ID. Skills, MCP e subagentes existem. | A Anthropic permite ao usuário final autenticar o **binário Claude Code não modificado** com sua própria assinatura, inclusive quando uma plataforma o hospeda; porém aplicações terceiras que integrem capacidades Claude/Agent SDK devem usar API key ou provedor cloud suportado e não podem intermediar credenciais Claude.ai. | Suportar inicialmente como CLI instalada pelo usuário; para integração embutida/comercial, usar caminho oficial de API/Agent SDK. citeturn579700search0turn125998search0turn125998search4 |
| **Codex** | `codex exec` para jobs; SDK oficial; `codex app-server` para integração persistente em produto. | Adapter oficial no ecossistema ACP: `codex-acp`. | App-server cria/resume threads, inicia turns, transmite eventos, approvals e token usage. | OpenAI documenta explicitamente Sign in with ChatGPT para aplicativos open source via app-server, além de API keys; o fluxo tem regras próprias e token renewal exige reiniciar app-server e retomar thread. | **Melhor candidato para adaptador nativo especializado**, mantendo ACP como compatibilidade. citeturn672399search0turn672399search2turn672399search3turn672399search4 |
| **OpenCode** | `opencode run` headless e API/SDK. | **ACP v1 nativo** via `opencode acp`. | Um processo ACP pode servir múltiplas sessões; suporta new/load/resume/fork, cancelamento e MCP. | Usa credenciais de providers configuradas no OpenCode. | Excelente primeiro runtime para validar o adapter ACP. citeturn672399search8turn142310search4 |
| **Gemini CLI** | Headless `-p`, JSON ou `stream-json` JSONL. | **ACP nativo** via `gemini --acp`. | ACP expõe initialize, authenticate, new/load session, prompt e cancel; headless stream-json publica init/message/tool/result e estatísticas. | O fluxo interativo suporta login Google; documentação de automação/headless recomenda credenciais apropriadas para automação, como API key/Vertex, portanto não se deve pressupor que uma assinatura pessoal seja um mecanismo suportado para produto headless. | Excelente para ACP + teste separado de autenticação. citeturn672399search6turn672399search7 |
| **Pi** | Interativo, print, JSON, RPC e SDK TypeScript. | Não há ACP nativo no core identificado; adapters externos existem. | RPC usa JSONL sobre stdin/stdout; SDK possui abstrações de sessão. | O Pi permite `/login` para providers e menciona assinatura ou API key; como é um harness de terceiros, o direito de usar uma assinatura depende dos termos de cada provider. | Um adapter RPC direto é mais simples que exigir ACP externo. citeturn987834search2turn987834search4 |

Fontes principais completas:  
Claude Code: https://code.claude.com/docs/en/overview ; https://code.claude.com/docs/en/how-claude-code-works ; https://code.claude.com/docs/en/legal-and-compliance  
Codex: https://developers.openai.com/blog/codex-as-a-platform ; https://developers.openai.com/siwc/token-sharing-open-source/codex-app-server ; https://developers.openai.com/siwc/token-sharing-open-source/preview-limitations ; https://github.com/agentclientprotocol/codex-acp  
Gemini CLI: https://geminicli.com/docs/cli/headless/ ; https://geminicli.com/docs/cli/acp-mode/  
OpenCode: https://opencode.ai/docs/cli/acp ; https://github.com/anomalyco/opencode  
Pi: https://github.com/earendil-works/pi

**Claude Code merece cuidado contratual especial.** A documentação atual da Anthropic é explícita: OAuth de planos Free/Pro/Max/Ultra/Team/Enterprise é para uso do Claude Code e aplicações nativas da Anthropic; desenvolvedores que constroem produtos ou serviços usando capacidades Claude, inclusive Agent SDK, devem usar API key da Console ou provedores cloud suportados. Ao mesmo tempo, a própria página diz que isso não impede o usuário final de fazer login no binário Claude Code não modificado com sua própria assinatura quando uma plataforma hospeda esse binário. Assim, a Forja pode oferecer “usar sua instalação local do Claude Code” sem capturar tokens Claude.ai; não deve incorporar um fluxo próprio de login Claude.ai nem ler/intermediar os tokens da assinatura. citeturn125998search4

Fonte: https://code.claude.com/docs/en/legal-and-compliance

O Claude Code também oferece bons mecanismos de retomada: conversa e tool calls são gravados localmente em JSONL sob `~/.claude/projects/`; `--continue` e `--resume` reabrem sessões e mantêm o session ID. Skills carregam conteúdo sob demanda e subagentes possuem contextos separados. Isso torna o CLI local bastante utilizável mesmo sem ACP, desde que a Forja trate os arquivos internos do Claude Code como implementação privada e use flags/documentação pública para controle. citeturn579700search1turn125998search0

Fonte: https://code.claude.com/docs/en/how-claude-code-works

Para **Codex**, o cenário é particularmente favorável. A OpenAI recomenda `codex exec` para jobs simples, SDK para workflows programáticos e `codex app-server` quando o agente faz parte de um produto e precisa de conversas persistentes, streaming, interrupção, ferramentas e approvals. Essa descrição coincide quase exatamente com o Runtime Manager da Forja. Portanto, a integração Codex deve preferir app-server diretamente; ACP pode permanecer disponível através de `codex-acp` para testar a uniformização e oferecer fallback. citeturn672399search0

Fonte: https://developers.openai.com/blog/codex-as-a-platform

O adapter `codex-acp`, mantido sob a organização Agent Client Protocol, inicia Codex App Server e traduz entre ACP e operações Codex. Ele já mapeia autenticação, modelo, reasoning effort, fast mode, sandbox, approvals, MCP, token usage, eventos de terminal e subagentes. A licença é Apache-2.0. Isso o torna uma excelente referência de cobertura, embora uma integração direta com app-server evite uma camada de tradução adicional e exponha recursos Codex novos imediatamente. citeturn672399search4turn672399search5

Fontes: https://github.com/agentclientprotocol/codex-acp/blob/main/README.md ; https://github.com/agentclientprotocol/codex-acp/blob/main/LICENSE

Para **Gemini CLI**, há duas superfícies igualmente úteis. O headless `--output-format stream-json` produz JSONL com eventos `init`, `message`, `tool_use`, `tool_result`, `error` e `result`, incluindo estatísticas e uso de tokens por modelo. O modo `--acp` usa JSON-RPC por stdio e oferece lifecycle explícito de sessão e cancelamento. Portanto, Gemini é ideal para uma PoC A/B: rodar o mesmo job via ACP e headless JSONL e medir custo de integração, fidelidade de eventos, resume e cancelamento. citeturn672399search6turn672399search7

Fontes: https://geminicli.com/docs/cli/headless/ ; https://geminicli.com/docs/cli/acp-mode/

Para **OpenCode**, ACP deve ser o caminho normal. O modo `opencode acp` fala **ACP versão 1**, exclusivamente por stdin/stdout, não abre uma porta de rede e pode servir múltiplas sessões durante o mesmo processo. Ele aceita MCPs em criação, load, resume e fork. Isso é a evidência mais forte de que ACP pode reduzir significativamente código específico de runtime quando o agente realmente implementa o protocolo de forma nativa. citeturn672399search8

Fonte: https://opencode.ai/docs/cli/acp

Uma limitação importante do OpenCode é também uma advertência para a Forja: sua própria documentação de segurança afirma que o sistema de permissões é experiência de usuário, **não sandbox de segurança**, e recomenda container/VM quando isolamento real é necessário. A Forja deve aplicar a mesma distinção a todos os runtimes, mesmo quando um runtime oferece “approval mode”. citeturn653229search9

Fonte: https://opencode.ai/docs/security/

Para **Pi**, o projeto correto atualmente é `earendil-works/pi`, descrito como toolkit de agentes com API de LLM, agent loop, TUI e coding-agent CLI, sob licença MIT. O Pi oferece modo JSON e **RPC**, além de SDK TypeScript. O RPC utiliza framing JSONL estrito por stdin/stdout, o que é uma superfície de integração mais direta para a Forja do que adicionar obrigatoriamente um adapter ACP de terceiros. O projeto explicitamente não traz subagentes como funcionalidade central padrão; sua filosofia é permitir extensões. citeturn987834search2turn987834search4

Fontes: https://github.com/earendil-works/pi ; https://github.com/earendil-works/pi/blob/main/packages/client/README.md

Quanto ao **ACP em si**, o detalhe mais importante em dezembro de 2026 é que o SDK Rust oficial possui um caminho **v1 estável** e um caminho **v2 ainda draft/experimental**, habilitado por `unstable_protocol_v2`. MCP-over-ACP nativo também continua opt-in/unstable. Isso torna inadequado construir a Forja v0.1 dependendo exclusivamente de ACP v2. citeturn142310search2turn142310search3turn142310search7

Fontes: https://github.com/agentclientprotocol/rust-sdk/blob/main/README.md ; https://github.com/agentclientprotocol/rust-sdk/blob/main/md/protocol-v2.md ; https://github.com/agentclientprotocol/rust-sdk/blob/main/src/agent-client-protocol/README.md

A diferença de lifecycle entre v1 e v2 é significativa: no SDK oficial, o prompt v1 termina o turn; em v2, a resposta ao prompt apenas confirma a inserção, enquanto término é comunicado por state updates independentes. Isso é exatamente o tipo de diferença que justifica uma interface interna da Forja independente da versão do protocolo. citeturn142310search3

A matriz estratégica fica assim:

| Estratégia | Vantagens | Custos/riscos | Veredicto |
|---|---|---|---|
| **A — ACP como integração principal e exclusiva** | Menos adapters, lifecycle padronizado, Rust SDK oficial, boa compatibilidade com OpenCode/Gemini e adapter Codex. | ACP v2 ainda instável; alguns agentes não têm ACP nativo; features específicas inevitavelmente se perdem ou viram extensões. | **Não recomendada como exclusividade.** |
| **B — adapter nativo para cada runtime** | Máxima fidelidade, acesso rápido a recursos novos e telemetria específica. | Cinco integrações diferentes, cinco parsers/lifecycles, maior manutenção e testes. | **Desnecessariamente caro.** |
| **C — core neutro + ACP + adapters especializados** | Mantém uniformidade onde existe e permite usar app-server/RPC/SDK quando isso reduz risco ou expõe recursos importantes. | Exige uma camada interna própria. | **Recomendada.** |

A interface interna não deve tentar reproduzir todo ACP. Um conjunto menor basta:

```rust
trait AgentRuntime {
    async fn capabilities(&self) -> RuntimeCapabilities;
    async fn start(&self, req: StartRequest) -> Result<RuntimeSession>;
    async fn resume(&self, req: ResumeRequest) -> Result<RuntimeSession>;
    async fn prompt(&self, session: &RuntimeSession, prompt: Prompt) -> Result<()>;
    async fn cancel(&self, session: &RuntimeSession) -> Result<()>;
    async fn close(&self, session: &RuntimeSession) -> Result<()>;
    fn events(&self, session: &RuntimeSession) -> EventStream;
}
```

`RuntimeCapabilities` deve representar fatos observados, e não uma lista presumida: `resume`, `structured_events`, `token_usage`, `mcp`, `skills`, `subagents`, `permissions`, `model_selection`, `reasoning_effort`, `native_sandbox`, `fork_session`. Assim, a UI não precisa fingir que todos os agentes têm as mesmas capacidades.

Roy confirma a utilidade desse desenho: seu `SessionEngine` mantém cada sessão em uma actor task, registra eventos em journal JSONL, transmite para observers e persiste informação suficiente para retomar ACP `sessionId` após reinício. Porém o repositório declara **“License TBD”**; qualquer uso deve limitar-se a estudar ideias e comportamento, sem copiar código, arquivos ou estruturas específicas. citeturn849865search0

Fonte: https://github.com/strelov1/roy

## Persistência, jobs duráveis, workspaces e recuperação

Para a v0.1, a escolha mais simples é **SQLite em WAL + rusqlite**, com todas as mutações operacionais passando por um pequeno componente de persistência no daemon. `rusqlite` é MIT; a feature `bundled` compila e incorpora SQLite, o que a própria documentação recomenda para aplicações que controlam seu banco e é particularmente conveniente no Windows. SQLx é excelente, dual MIT/Apache-2.0 e fornece pool e queries async, mas essas vantagens não resolvem a limitação fundamental do SQLite: em WAL existe concorrência entre readers e writer, porém continua existindo apenas **um writer por vez**. Para um daemon desktop com uma única base local, adicionar pooling async imediatamente não reduz esse gargalo e aumenta superfície e build complexity. citeturn483712search1turn483712search3turn483712search4turn849865search1

Fontes: https://docs.rs/crate/rusqlite/latest ; https://docs.rs/sqlx/latest/sqlx/sqlite/ ; https://docs.rs/crate/sqlx/latest ; https://sqlite.org/wal.html

A recomendação concreta é uma **DB actor/thread dedicada**. Tokio não deve executar chamadas `rusqlite` bloqueantes diretamente em worker threads async. O daemon envia `DbCommand` para uma fila bounded; a thread de DB executa transações curtas e devolve resultado por oneshot. Isso também cria, sem infraestrutura extra, um único ponto para migrations, busy timeout, checkpoints e métricas.

O modelo mínimo pode começar com seis tabelas:

```sql
CREATE TABLE jobs (
    id              TEXT PRIMARY KEY,
    project_id      TEXT NOT NULL,
    runtime         TEXT NOT NULL,
    status          TEXT NOT NULL,
    desired_state   TEXT NOT NULL,
    runtime_session TEXT,
    workspace_path  TEXT,
    attempt         INTEGER NOT NULL DEFAULT 0,
    lease_owner     TEXT,
    lease_until_ms  INTEGER,
    created_at_ms   INTEGER NOT NULL,
    updated_at_ms   INTEGER NOT NULL
);

CREATE TABLE executions (
    id              TEXT PRIMARY KEY,
    job_id          TEXT NOT NULL REFERENCES jobs(id),
    attempt         INTEGER NOT NULL,
    pid             INTEGER,
    started_at_ms   INTEGER,
    ended_at_ms     INTEGER,
    exit_code       INTEGER,
    stop_reason     TEXT
);

CREATE TABLE events (
    seq             INTEGER PRIMARY KEY AUTOINCREMENT,
    job_id          TEXT NOT NULL,
    execution_id    TEXT,
    event_type      TEXT NOT NULL,
    payload_json    TEXT NOT NULL,
    created_at_ms   INTEGER NOT NULL
);

CREATE INDEX events_job_seq ON events(job_id, seq);

CREATE TABLE artifacts (
    id              TEXT PRIMARY KEY,
    job_id          TEXT NOT NULL,
    kind            TEXT NOT NULL,
    relative_path   TEXT NOT NULL,
    sha256          TEXT,
    created_at_ms   INTEGER NOT NULL
);

CREATE TABLE idempotency_keys (
    scope           TEXT NOT NULL,
    key             TEXT NOT NULL,
    result_json     TEXT,
    created_at_ms   INTEGER NOT NULL,
    PRIMARY KEY(scope, key)
);

CREATE TABLE schema_migrations (
    version         INTEGER PRIMARY KEY,
    applied_at_ms   INTEGER NOT NULL
);
```

O `events` não precisa ser event sourcing completo. Ele funciona como **journal operacional append-only** para UI replay, auditoria, recuperação e debugging. `jobs` e `executions` continuam sendo projeções autoritativas de estado. Isso evita o custo de reconstruir toda a aplicação de um event log, mas preserva evidências suficientes para saber o que ocorreu.

Para durable jobs, o claim deve ocorrer numa transação condicional. Um worker só assume um job se `lease_until_ms` estiver ausente ou expirado; toda renovação verifica o mesmo `lease_owner`. Isso previne duas execuções depois de restart/reconnect. A lease não torna ações externas idempotentes: ela só garante posse local. Operações que podem ser repetidas precisam de `idempotency_key` ou de uma estratégia explícita “não repetir automaticamente”.

SQLite WAL permite leitores e um writer simultaneamente, mas exige checkpoints e pode retornar `SQLITE_BUSY`; readers long-lived podem impedir a finalização de checkpoints e permitir crescimento do WAL. Portanto, a Forja deve manter read transactions curtas, configurar busy timeout e observar o tamanho do WAL. citeturn849865search1

Fonte: https://sqlite.org/wal.html

Para durabilidade, `PRAGMA synchronous=FULL` deve ser o baseline inicialmente. SQLite documenta que WAL + `NORMAL` é seguro contra corrupção, mas pode perder a transação mais recente em uma falha de energia; a diferença deve ser medida antes de trocar consistência por performance. Em um scheduler cujo estado define se código foi ou não executado, perder o último commit pode causar uma reexecução ambígua, portanto a economia de fsync não deveria ser adotada sem benchmark. citeturn139657search4

Backups devem usar a **SQLite Online Backup API** ou `VACUUM INTO`, não simples cópia do `.db` enquanto o daemon está ativo. A API oficial produz um snapshot consistente enquanto a origem continua utilizável. citeturn849865search2

Fonte: https://sqlite.org/backup.html

FTS5 é suficiente para a primeira busca local de transcripts, eventos textuais, decisões e memória de projeto. É parte do ecossistema SQLite e fornece full-text search por virtual tables. Isso não deve ser confundido com memória semântica: FTS5 resolve lexical search; embeddings podem ser adicionados somente quando um caso de uso real provar necessidade. citeturn483712search0

Fonte: https://www.sqlite.org/fts5.html

A recuperação após crash deve seguir reconciliação, não “retomar tudo” cegamente:

```text
forjad inicia
   │
   ├─ abre SQLite
   ├─ aplica migrations
   ├─ identifica jobs status=running/cancelling
   │
   ├─ verifica se processos ainda pertencem a esta instância
   │      ├─ sim → reassocia observação
   │      └─ não → execution = interrupted
   │
   ├─ se runtime possui resume confiável
   │      └─ oferece/agenda resume
   │
   └─ se side effects são ambíguos
          └─ exige nova decisão, não repete silenciosamente
```

No caso em que o daemon é proprietário do Job Object com `KILL_ON_JOB_CLOSE`, um crash do daemon deve matar os processos associados no Windows. Isso simplifica a recuperação: em vez de tentar “adotar” processos sem canal de controle, a Forja sabe que a execução anterior morreu e decide se retoma a sessão lógica. citeturn493801search8

Para Git, a Forja v0.1 deve usar o **Git CLI**, não libgit2 nem gix. `git worktree` é um mecanismo oficial para múltiplas working trees do mesmo repositório e já implementa detalhes de metadata, prune, remove, repair e locks. Usar o mesmo Git que o desenvolvedor usa reduz discrepâncias em credenciais, filtros, hooks, submodules e comportamento. citeturn162211search0

Fonte: https://git-scm.com/docs/git-worktree

`gix` é uma opção futura atraente, pure Rust e MIT/Apache-2.0, especialmente para operações read-heavy que precisem de performance ou integração interna; seu próprio projeto mantém uma lista de shortcomings. `libgit2` é maduro e cross-platform, com GPLv2 + linking exception que permite linkagem em software proprietário, mas incorpora um subsistema C adicional sem benefício claro para a v0.1. citeturn162211search1turn162211search2turn162211search3turn162211search5

Fontes: https://github.com/GitoxideLabs/gitoxide ; https://github.com/libgit2/libgit2 ; https://libgit2.org/

Uma worktree por execução ou por tarefa longa é uma boa forma de **isolamento de código**: evita que dois agentes escrevam na mesma checkout e facilita diff, revisão, rollback e limpeza. Mas uma worktree não impõe controle de acesso. Um processo dentro dela continua podendo acessar `C:\Users`, outras worktrees, rede, credentials e qualquer recurso permitido ao usuário. Portanto:

**isolamento de código ≠ isolamento de segurança.**

## Segurança, sandboxing e credenciais

Para v0.1, a segurança deve ser organizada em camadas, sem prometer sandbox onde não existe.

**Camada de controle operacional:** Job Object, timeout, cancelamento, worktree dedicada, allowlist de runtimes, working directory explícito, environment mínimo e permissions do próprio agente. Isso melhora previsibilidade, mas o processo ainda possui os privilégios do usuário.

**Camada de acesso lógico:** um MCP Gateway da Forja expõe apenas ferramentas autorizadas para aquele funcionário/projeto. Em vez de repassar indiscriminadamente todos os MCPs configurados pelo usuário, o Runtime Manager constrói uma lista por job: por exemplo `git.read`, `github.issue.read`, `ci.run`, mas não `deploy.production`. Isso reduz blast radius mesmo sem VM.

**Camada de segredo:** credenciais próprias da Forja não entram no SQLite nem em prompts. No Windows, usar Windows Credential Manager; no macOS, Keychain; no Linux, Secret Service. O ecossistema `keyring-rs` abstrai os stores nativos e é MIT/Apache-2.0; seu provider Windows usa explicitamente Credential Manager. citeturn609158search7turn609158search8turn609158search9

Fontes: https://github.com/open-source-cooperative/keyring-rs ; https://github.com/open-source-cooperative/windows-native-keyring-store ; https://github.com/git-ecosystem/git-credential-manager/blob/main/docs/credstores.md

Credenciais dos agentes devem, sempre que possível, permanecer sob controle do **runtime oficial**. Claude Code é o melhor exemplo: a Anthropic proíbe terceiros de coletar, guardar ou intermediar tokens Claude.ai. A Forja deve iniciar a instalação local e permitir que o próprio CLI faça login em seu fluxo oficial. citeturn125998search4

Para Codex, se a Forja futuramente usar o fluxo oficial “Sign in with ChatGPT”, deve seguir exatamente o protocolo documentado pela OpenAI, inclusive lifecycle de token e app identification; não deve tentar extrair tokens da instalação do Codex CLI por conta própria. citeturn672399search2turn672399search3

A proteção contra **prompt injection proveniente do próprio repositório** precisa assumir que README, issues, comments, fixtures e scripts podem conter instruções hostis. A arquitetura correta não tenta “filtrar texto malicioso” de forma infalível. Ela limita as ações que podem ocorrer apesar da injeção: o agente recebe uma lista de ferramentas mínima; secrets não aparecem no contexto; operações irreversíveis passam por approval; paths são validados pelo host; credenciais de produção não são disponibilizadas a jobs de desenvolvimento; e o gateway registra tool call, argumentos, decisão de policy e resultado.

O nível mais forte no Windows exige virtualização ou um mecanismo de sandbox do próprio runtime. **Windows Sandbox** oferece isolamento baseado em Hyper-V com kernel separado e pode desabilitar rede, mas é descartável: fechar a sandbox remove software e estado; ela também não é suportada no Windows Home e não permite múltiplas instâncias simultâneas. Isso a torna inadequada como backend padrão de sessões persistentes da Forja, embora seja útil para jobs não confiáveis e reprodutíveis. citeturn162211search4

Fonte: https://learn.microsoft.com/en-us/windows/security/application-security/application-isolation/windows-sandbox/windows-sandbox-overview

**WSL2** roda um kernel Linux dentro de uma utility VM leve e oferece boa compatibilidade com ferramentas Linux. Porém, a Microsoft ressalta que WSL integra deliberadamente Linux e Windows: distribuições podem acessar arquivos Windows e executar binários Windows. Portanto, “rodar no WSL” não equivale automaticamente a um boundary de segurança forte. É uma excelente camada de compatibilidade de runtime; para isolamento, mounts, interop, rede e credenciais precisam ser deliberadamente restringidos. citeturn609158search0turn609158search1turn609158search2

Fontes: https://learn.microsoft.com/en-us/windows/wsl/about ; https://learn.microsoft.com/en-us/windows/wsl/wsl2-about ; https://learn.microsoft.com/en-us/windows/wsl/faq

Podman no Windows também depende de uma máquina virtualizada, normalmente WSL2, e é uma alternativa interessante para um modo seguro futuro. Docker Desktop precisa de atenção comercial: seus termos permitem uso gratuito em pequenas empresas abaixo dos limites publicados e em projetos open source não comerciais, mas exigem assinatura paga em organizações maiores e alguns outros cenários. Por isso, a Forja não deveria tornar Docker Desktop uma dependência obrigatória de seu runtime. citeturn609158search3turn609158search4turn609158search5

Fontes: https://docs.docker.com/subscription-billing/desktop-license/ ; https://www.docker.com/legal/docker-subscription-service-agreement/ ; https://podman.io/docs/installation

A arquitetura de segurança recomendada é, portanto, incremental:

```text
                    ┌─────────────────────────┐
Repository content ─► Agent Runtime           │
                    │                         │
                    │ cannot access secrets   │
                    │ except explicit grants  │
                    └────────────┬────────────┘
                                 │ tool request
                                 ▼
                    ┌─────────────────────────┐
                    │ Forja Policy Gateway    │
                    │                         │
                    │ project scope           │
                    │ employee permissions    │
                    │ risk classification     │
                    │ human approval          │
                    │ audit event             │
                    └────────────┬────────────┘
                                 │ allowed
                                 ▼
                  Git / MCP / CI / filesystem / network

Optional execution boundary:
  native process → runtime sandbox → WSL/container → VM
       weaker                                 stronger
```

A v0.1 não precisa resolver sandbox universal. Ela precisa **não confundir controles de processo com segurança**, registrar claramente o nível efetivo de isolamento de cada job e permitir que runtimes com sandbox próprio exponham essa capability.

## Bibliotecas Rust, estrutura do repositório e mecanismos de implementação

O conjunto mínimo recomendado de dependências é relativamente pequeno:

| Componente | Biblioteca | Licença | Maturidade/observação | Recomendação |
|---|---|---|---|---|
| Async/runtime | `tokio` | MIT | Ecossistema maduro; process, IO, channels, timers. citeturn142310search1turn142310search6 | **Adotar** |
| Cancelamento | `tokio-util` `CancellationToken` | mesma família Tokio | Cancelamento hierárquico. citeturn991347search1 | **Adotar** |
| Desktop | `tauri` 2 | MIT/Apache-2.0 | Windows/macOS/Linux; webview do SO. citeturn142310search0turn142310search8 | **Adotar** |
| Persistência | `rusqlite` + `bundled` | MIT; SQLite public domain | Simples, previsível no Windows. citeturn483712search1turn483712search2 | **Adotar** |
| IPC local | `interprocess` | 0BSD/Apache-2.0 | Named pipes Windows + local sockets Unix, Tokio. citeturn229260search7 | **PoC e provável adoção** |
| ACP | `agent-client-protocol` Rust SDK | Apache-2.0 | v1 estável; v2 draft. citeturn142310search2turn142310search7 | **Adotar v1** |
| PTY | `portable-pty` | MIT | Usado no ecossistema WezTerm. citeturn991347search2 | **Somente quando necessário** |
| Windows APIs | `windows-sys` | MIT/Apache-2.0 no ecossistema windows-rs | Expõe Job Objects. citeturn991347search4 | **Adotar** |
| Secrets | `keyring` / native stores | MIT/Apache-2.0 | Abstração cross-platform com provider Windows. citeturn609158search7turn609158search8 | **Adotar** |
| Tipos TS | `typeshare` | MIT/Apache-2.0 | Rust → TypeScript; estável. citeturn229260search4 | **Provável** |
| Tauri typesafe | `tauri-specta` | MIT | Útil, mas Specta v2 ainda RC nas docs atuais. citeturn229260search1turn229260search2 | **Experimentar, não depender inicialmente** |
| Git library | `gix` | MIT/Apache-2.0 | Pure Rust, ativo; possui limitações documentadas. citeturn162211search1turn162211search2 | **Adiar** |
| Git FFI | `libgit2`/`git2` | GPLv2 + linking exception para libgit2 | Maduro, mas desnecessário na v0.1. citeturn162211search3 | **Adiar** |
| Async SQL | SQLx | MIT/Apache-2.0 | Excelente, mas pool/async não traz benefício suficiente para DB local inicial. citeturn483712search4 | **Não usar na v0.1** |

A estrutura de repositório proposta mantém protocolos e domínio separados das integrações:

```text
forja/
├─ apps/
│  └─ desktop/
│     ├─ src/                    # React/TypeScript
│     └─ src-tauri/              # shell Tauri, sem lógica de runtime
│
├─ crates/
│  ├─ forja-domain/              # Job, Project, Employee, Execution
│  ├─ forja-protocol/            # IPC DTOs + eventos versionados
│  ├─ forja-daemon/              # composição do daemon
│  ├─ forja-runtime/             # trait AgentRuntime + capabilities
│  ├─ forja-runtime-acp/         # ACP client
│  ├─ forja-runtime-codex/       # app-server
│  ├─ forja-runtime-cli/         # helpers JSONL/stdout
│  ├─ forja-process/             # spawn, Job Objects, PTY, cancellation
│  ├─ forja-store/               # SQLite, migrations, journal
│  ├─ forja-workspace/           # Git CLI/worktrees
│  ├─ forja-security/            # policy, secrets, approvals
│  └─ forja-observability/       # tracing/métricas
│
├─ migrations/
├─ fixtures/
│  └─ fake-agents/               # processos determinísticos para testes
│
├─ tests/
│  ├─ crash/
│  ├─ runtime-contract/
│  └─ integration/
│
└─ tools/
   └─ bench/
```

É importante resistir à tentação de criar vinte crates desde o primeiro commit. Essa estrutura representa **boundaries conceituais**; fisicamente, `forja-runtime-*`, `forja-process` e `forja-security` podem começar dentro de 3–4 crates e ser separados apenas quando compilação, ownership ou testes justificarem.

Um mecanismo essencial é o consumo estruturado de stdout com cancelamento e fila limitada. O exemplo abaixo é **ilustrativo e não foi compilado/executado nesta pesquisa**:

```rust
use std::process::Stdio;
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    sync::mpsc,
};
use tokio_util::sync::CancellationToken;

#[derive(Debug)]
pub enum ProcessEvent {
    Stdout(String),
    Stderr(String),
    Exited(Option<i32>),
}

pub async fn run_child(
    program: &str,
    args: &[String],
    cancel: CancellationToken,
    tx: mpsc::Sender<ProcessEvent>,
) -> anyhow::Result<()> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;

    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");

    let mut out = BufReader::new(stdout).lines();
    let mut err = BufReader::new(stderr).lines();

    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                // Em produção:
                // 1. solicitar cancelamento no protocolo do runtime;
                // 2. aguardar grace period;
                // 3. finalizar Windows Job Object/process group.
                child.kill().await?;
                break;
            }

            line = out.next_line() => {
                match line? {
                    Some(line) => tx.send(ProcessEvent::Stdout(line)).await?,
                    None => {}
                }
            }

            line = err.next_line() => {
                match line? {
                    Some(line) => tx.send(ProcessEvent::Stderr(line)).await?,
                    None => {}
                }
            }

            status = child.wait() => {
                let status = status?;
                tx.send(ProcessEvent::Exited(status.code())).await?;
                return Ok(());
            }
        }
    }

    let status = child.wait().await?;
    tx.send(ProcessEvent::Exited(status.code())).await?;
    Ok(())
}
```

A API Tokio utilizada aqui é suportada oficialmente, mas `child.kill()` sozinho não resolve descendentes. A implementação Windows precisa envolver o processo em Job Object e finalizar o job no hard-cancel. citeturn991347search0turn493801search8

Um claim simples de lease pode usar uma única operação condicional:

```sql
UPDATE jobs
SET lease_owner    = ?1,
    lease_until_ms = ?2,
    status         = 'running',
    updated_at_ms  = ?3
WHERE id = ?4
  AND (
       lease_until_ms IS NULL
       OR lease_until_ms < ?3
       OR lease_owner = ?1
  );
```

Em seguida, o código verifica `rows_changed == 1`. A transação que cria uma nova `execution` deve ocorrer junto com o claim. Isso não elimina todos os problemas de distributed systems — a Forja é local-first e não precisa fingir que é distribuída — mas garante que duas tasks internas não assumam o mesmo job.

O formato de eventos também deve permanecer pequeno:

```rust
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RuntimeEvent {
    SessionStarted {
        runtime_session_id: String,
    },
    AssistantDelta {
        text: String,
    },
    ToolStarted {
        tool_call_id: String,
        name: String,
    },
    ToolFinished {
        tool_call_id: String,
        success: bool,
    },
    PermissionRequested {
        request_id: String,
        summary: String,
    },
    Usage {
        input_tokens: Option<u64>,
        output_tokens: Option<u64>,
        cached_tokens: Option<u64>,
    },
    TurnFinished {
        outcome: TurnOutcome,
    },
    ProcessExited {
        code: Option<i32>,
    },
}
```

Campos `Option` são essenciais: Gemini publica token statistics em seus formatos estruturados e Codex possui token-usage events, mas não se deve exigir que todos os runtimes forneçam as mesmas métricas. citeturn672399search4turn672399search6

## Provas de conceito, benchmarks e critérios de decisão

Nenhum resultado de performance é apresentado aqui como benchmark realizado. Os valores abaixo são **critérios propostos**, cujo objetivo é detectar regressões e soluções inviáveis em PCs Windows com 12–24 GB de RAM.

A primeira PoC deve ser **Desktop + daemon**, antes de integrar qualquer modelo. Criar um fake agent determinístico que emite NDJSON, dorme, cria subprocessos filhos e aceita cancelamento. Isso permite validar toda a arquitetura sem custo de tokens e sem comportamento probabilístico.

| PoC | Procedimento | Métricas | Critério proposto |
|---|---|---|---|
| **Boot desktop** | cold start Tauri 20 vezes em máquina limpa/reiniciada | process start → primeira janela utilizável; RAM idle | p95 < 2 s no hardware de referência; registrar RAM, sem meta rígida inicial |
| **Daemon connect** | iniciar `forjad`, conectar/desconectar UI repetidamente | spawn→IPC ready; reconnect | p95 < 500 ms; UI deve reconectar sem perder eventos |
| **First event overhead** | fake agent emite evento imediatamente; comparar execução direta vs Forja | `TTFE_forja - TTFE_direct` | overhead p95 < 150 ms |
| **Backpressure** | fake agent emite 100k eventos rápidos | peak RAM, perda/reordenação | memória estabiliza; zero eventos persistidos fora de ordem |
| **Cancel tree** | pai cria filhos/netos e ignora soft cancel | cancel request → zero descendants | hard cancel deixa zero descendentes; alvo ≤2 s |
| **Crash UI** | matar Tauri durante job | job/processo | execução continua sem alteração |
| **Crash daemon** | `TerminateProcess(forjad)` | descendentes, estado DB | Job Object remove descendentes; job volta como `interrupted` |
| **Crash runtime** | matar CLI agente | exit detection | daemon detecta e journaliza uma única vez |
| **Reboot** | reboot durante execução | DB, lease, worktree | sem job “running” fantasma após recovery |
| **Worktree cleanup** | criar/matar centenas de jobs | diretórios/metadados restantes | `git worktree list --porcelain` e FS convergem a zero resíduos |
| **SQLite recovery** | matar daemon durante transações | integrity, estado | `PRAGMA integrity_check` íntegro; nenhum job duplamente assumido |
| **Updater** | atualizar UI com daemon/job ativo | continuidade | UI atualiza/reabre sem encerrar execução, ou bloqueia atualização de forma explícita |

As metas temporais são **budgets iniciais propostos**, não dados medidos. Elas devem ser ajustadas somente depois da primeira rodada de resultados.

A segunda PoC compara os runtimes numa fixture comum: repositório pequeno, task determinística como “adicione uma função, dois testes e rode a suíte”. Cada runtime deve ser testado em sua superfície mais estruturada disponível:

```text
OpenCode     → ACP v1
Gemini CLI   → ACP e stream-json
Codex        → app-server e codex-acp
Claude Code  → CLI headless/Agent SDK conforme auth permitido
Pi           → RPC JSONL
```

Para cada execução registrar:

```text
runtime
version
integration_mode
model
reasoning_effort (se houver)
auth_mode
spawn_ms
initialize_ms
prompt_sent_at
first_event_ms
first_text_ms
first_tool_ms
completed_ms
cancel_requested_at
cancel_completed_at
peak_working_set
cpu_user_ms
cpu_kernel_ms
input_tokens?
output_tokens?
cached_tokens?
runtime_session_id?
exit_code
worktree_cleanup_ms
```

Não normalizar métricas inexistentes inventando zero. `NULL` significa “runtime não forneceu”.

A terceira PoC testa **retomada**. Criar sessão, realizar uma alteração, persistir session ID, matar o processo do agente, reiniciar e pedir “continue a tarefa anterior”. A validação deve verificar três coisas separadamente: o protocolo aceitou resume, o modelo recebeu contexto suficiente e a execução foi capaz de continuar sobre a mesma worktree. É possível ter “resume técnico” sem continuidade semântica correta; ambas precisam ser medidas.

A quarta PoC é específica para ACP. Com o mesmo fake agent, implementar ACP v1 e futuramente v2 atrás de feature flag. O objetivo é descobrir quanto da API interna realmente consegue ser representado sem extensões. Como o SDK Rust chama v2 explicitamente de draft e coloca o suporte sob `unstable_protocol_v2`, qualquer dependência de v2 deve ficar isolada atrás de uma feature experimental. citeturn142310search2turn142310search3

A quinta PoC é **Windows isolation**. Comparar quatro perfis:

```text
native + worktree
native + runtime sandbox
WSL2
Podman/Windows VM backend
```

Medir startup, RAM incremental, file IO, build time, interoperabilidade com Git/Node/Rust e facilidade de recuperação. Windows Sandbox pode ser incluída como experimento de segurança, mas não como candidata primária para sessões persistentes por ser descartável e limitada a uma instância. citeturn162211search4

Para máquinas com 12 GB, a Forja deve começar com **concorrência global baixa**. O scheduler pode ter configuração dinâmica, mas não há justificativa para disparar cinco agentes simultaneamente por padrão. A PoC deve medir peak working set do conjunto completo — daemon + runtime + compilador + browser/test runner — porque o processo do agente provavelmente não será o maior consumidor durante builds.

## Decisões possíveis agora, decisões experimentais e escopo da Forja v0.1

Há decisões que já têm evidência suficiente para serem assumidas sem esperar benchmark:

| Decisão | Estado | Justificativa |
|---|---|---|
| **Rust no core** | **Tomar agora** | Integra naturalmente Tokio, Windows Job Objects, SQLite, ACP SDK Rust e Tauri; não apareceu requisito que exija outro runtime de core. |
| **Tauri 2 em vez de Electron** | **Tomar agora** | A Forja não depende de APIs Chromium específicas; o uso do WebView do SO reduz componentes distribuídos e preserva shell Rust nativo. citeturn995740search0turn995740search6 |
| **Daemon separado da UI** | **Tomar agora** | É a forma mais limpa de permitir fechar/reiniciar UI sem encerrar jobs. |
| **Daemon user-mode, não Windows Service** | **Tomar agora para v0.1** | Evita admin, sessão 0 e problemas desnecessários de acesso às ferramentas/credenciais do usuário. |
| **Tokio** | **Tomar agora** | Necessidades são predominantemente subprocessos, IPC e streaming assíncrono. citeturn991347search0 |
| **SQLite + WAL + rusqlite bundled** | **Tomar agora** | Persistência local, um writer, footprint pequeno e distribuição Windows previsível. citeturn483712search1turn849865search1 |
| **Git CLI + worktrees** | **Tomar agora** | Menor complexidade e semântica compatível com o ambiente do desenvolvedor. citeturn162211search0 |
| **Job Objects no Windows** | **Tomar agora** | Soluciona lifecycle de árvores de processos de forma nativa. citeturn493801search8 |
| **Core neutro + ACP/adapters híbridos** | **Tomar agora** | ACP não cobre igualmente todos os runtimes e v2 ainda não é estável. citeturn142310search2 |
| **ACP v1 como baseline** | **Tomar agora** | É a superfície estável atual do SDK Rust. citeturn142310search7 |
| **Secrets fora do SQLite** | **Tomar agora** | OS credential stores já existem e reduzem exposição. citeturn609158search8 |
| **Worktree não é sandbox** | **Tomar agora** | Separação Git não altera privilégios do processo. |
| **Event journal append-only + state tables** | **Tomar agora** | Dá replay/recovery sem exigir event sourcing integral. |

Outras decisões devem permanecer abertas até PoCs:

| Questão | Experimento necessário |
|---|---|
| `interprocess` vs IPC Windows/Unix escrito diretamente | benchmark de reconnect, framing, shutdown e packaging |
| `tauri-specta` vs `typeshare` | verificar estabilidade de versões, geração automática e CI |
| PTY universal vs apenas login/interativo | matriz de cada runtime no Windows |
| Codex app-server vs `codex-acp` como default | comparar events, resume, cancel, token metrics e overhead |
| Gemini ACP vs stream-json | comparar lifecycle e fidelidade |
| Claude Code CLI hospedado vs Agent SDK/API | validar arquitetura contra regras de autenticação e experiência desejada |
| Pi RPC vs adapter ACP externo | comparar coverage e manutenção |
| `synchronous=FULL` vs `NORMAL` | benchmark real de writes e crash/power-loss tolerance |
| WSL2/Podman como sandbox opcional | medir custo e compatibilidade em 12–24 GB |
| Limites de concorrência | medir memória e CPU do workload real |
| Valores de grace timeout/cancel timeout | testes por runtime |
| Retenção de transcript/eventos | medir crescimento de DB e requisitos de auditoria |
| FTS5 suficiente para contexto | medir qualidade de recuperação antes de introduzir embeddings |

O **escopo técnico mínimo da Forja v0.1** deve ser menor que a visão final da fábrica. Uma v0.1 tecnicamente sólida precisa provar o runtime, não toda a organização digital. O recorte recomendado é:

1. aplicativo Tauri 2 para Windows;
2. daemon `forjad` Rust user-mode;
3. IPC local tipado;
4. SQLite/WAL com migrations, jobs, executions e event journal;
5. scheduler com **um job concorrente por padrão**;
6. Runtime Manager com capability discovery;
7. supervisor Tokio + Windows Job Object;
8. stdout/stderr estruturados e bounded;
9. cancelamento suave + hard kill;
10. Git CLI + uma worktree por execução;
11. um runtime ACP real — **OpenCode é o candidato mais direto** porque possui ACP v1 nativo;
12. um runtime nativo especializado — **Codex app-server é o candidato mais valioso** para provar que a arquitetura híbrida funciona;
13. replay de eventos após reconectar UI;
14. recovery após crash de UI, daemon e runtime;
15. secrets no credential store do SO;
16. approvals e MCP gateway mínimos;
17. logging estruturado e painel de diagnostics;
18. harness de fake agents para testes determinísticos;
19. PoCs de Gemini, Claude Code e Pi, sem torná-los requisito de release;
20. update da UI/daemon somente depois que a política de jobs ativos estiver validada.

Esse escopo permite que a própria Forja comece a participar de sua evolução sem criar previamente uma plataforma completa de multi-agent orchestration.

A sequência de implementação com menor risco seria:

```text
fake agent
   ↓
ProcessSupervisor
   ↓
Job Object + cancellation + event stream
   ↓
SQLite jobs/events/recovery
   ↓
daemon IPC
   ↓
Tauri UI
   ↓
Git worktree
   ↓
OpenCode ACP
   ↓
Codex app-server
   ↓
crash/reboot PoCs
   ↓
dogfooding controlado
```

Só depois disso vale acrescentar Gemini, Claude Code, Pi, isolamento WSL/container e múltiplos funcionários simultâneos.

Há também três riscos que merecem ser tratados como **restrições de projeto**. Primeiro, o ecossistema de agentes muda mais rapidamente que o core da Forja; adapters precisam ser módulos substituíveis, e a versão detectada do runtime deve ser registrada em cada execution. Segundo, autenticação por assinatura não é uma abstração uniforme: Codex possui um fluxo documentado para integração via ChatGPT, Claude estabelece limites explícitos sobre terceiros e Gemini/Pi possuem modelos diferentes; não deve existir uma entidade genérica “subscription credential” dentro da Forja. Terceiro, permissions do agente não são uma sandbox; segurança de código não confiável exigirá uma camada de isolamento mais forte quando o produto chegar a esse estágio. citeturn672399search2turn125998search4turn653229search9

**Bloqueios e lacunas da pesquisa:** não houve execução de benchmark real nem compilação dos snippets; todos os números de aceitação são metas propostas. Não houve acesso ao código privado da Forja. ACP v2 permanece draft na documentação oficial atual. A licença do Roy está declarada como TBD, portanto ele foi tratado somente como referência arquitetural. Algumas políticas comerciais e de autenticação podem mudar e devem ser reverificadas antes de distribuição pública. Tauri/Specta apresenta componentes em release candidate no caminho de geração typesafe, razão pela qual essa dependência ficou experimental. citeturn142310search2turn849865search0turn229260search2

**Direção arquitetural resultante:** **Tauri 2 + daemon Rust independente + Tokio + SQLite/rusqlite + Git CLI/worktrees + Windows Job Objects + IPC local + Runtime API interna + ACP v1 onde nativo + adapters especializados onde oferecem valor**. Essa composição atende ao requisito de desktop local-first, mantém o runtime vivo sem a interface, evita transformar ACP ou Tauri em responsabilidades para as quais não foram criados e preserva espaço para Linux/macOS sem introduzir abstrações de distributed systems que a Forja ainda não necessita. citeturn142310search0turn142310search2turn483712search1turn493801search8turn162211search0