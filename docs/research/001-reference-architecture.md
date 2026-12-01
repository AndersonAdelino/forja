# Pesquisa técnica aprofundada — Forja

## Escopo, método e identificação dos projetos

Esta pesquisa foi verificada em **1º de dezembro de 2026**. O repositório da Forja foi tratado exatamente como descrito no contexto fornecido: privado, sem implementação pública disponível para inspeção; portanto, nenhuma conclusão abaixo presume código já existente. O objetivo foi reconstruir mecanismos internos dos projetos de referência a partir de repositórios, documentação arquitetural, arquivos de implementação e, quando útil, issues que expõem falhas reais dos modelos de concorrência, persistência ou segurança. Marketing foi usado apenas quando não havia fonte mais próxima do código.

A distinção entre categorias é importante porque projetos visualmente semelhantes resolvem problemas arquiteturalmente diferentes. **Paperclip** é essencialmente um control plane organizacional; **Sloop** é um scheduler determinístico de trabalho de engenharia; **Roy** é um supervisor de sessões ACP; **OpenHands** é uma plataforma de execução de agentes e sandboxes; **Tutti** é uma camada de operações de SDLC; **ACP** é um protocolo; **Tucano**, **agentes.chat**, **OpenBot** e **Orca** são produtos/workspaces com diferentes graus de especialização. Misturá-los em uma matriz de “features” esconderia precisamente as decisões que mais interessam à Forja.

| Projeto | Identificação e situação verificada | Natureza | Licença / status relevante | Confiança de identificação |
|---|---|---|---|---|
| Paperclip | `paperclipai/paperclip`; repositório público, monorepo, milhares de commits, atualmente descrito como control plane para organizações de agentes. citeturn578225view0turn571582search1 | Control plane de agentes | MIT. citeturn578225view0 | Muito alta |
| Sloop | `hamish-mackie/sloop`; daemon Rust para tickets, flows, worktrees e agentes de coding. citeturn578225view1turn850718search2 | Scheduler/orquestrador de coding agents | Apache-2.0. citeturn578225view1 | Muito alta |
| Roy | `strelov1/roy`; daemon Rust sobre ACP com journal, sessões persistentes e interfaces Unix socket/WebSocket/MCP. citeturn578225view2turn850718search0 | Runtime/supervisor de sessões | Licença ainda marcada como TBD no README consultado. citeturn578225view2 | Muito alta |
| OpenHands | `OpenHands/OpenHands` hoje é principalmente Agent Canvas; execução canônica migrou para `OpenHands/software-agent-sdk`; automações estão em `OpenHands/automation`. citeturn571582search4turn767007search0turn767007search3 | SDK + agent server + sandbox + UI + automação | MIT no repositório OpenHands consultado. citeturn571582search4 | Muito alta |
| Tutti | `nutthouse/tutti`; CLI Rust de “agent ops” para SDLC, worktrees, gates, audit trail e dashboard. citeturn578225view3 | Operations layer para coding agents | MIT. citeturn371141search0 | Muito alta |
| ACP | organização verificada `agentclientprotocol`; especificação e SDKs oficiais, inclusive Rust. citeturn371141search1turn371141search3 | Protocolo | Apache-2.0 nos principais repositórios oficiais. citeturn371141search2 | Muito alta |
| Orca | **`stablyai/orca` é o melhor encaixe para o “gerenciamento de agentes de desenvolvimento” citado**: IDE desktop, bots, worktrees, agentes paralelos e automações. Há outros Orcas plausíveis, especialmente `orca-cli/orca`, portanto o nome é genuinamente ambíguo. citeturn910350search0turn910350search8 | IDE/orquestrador desktop | MIT para `stablyai/orca`. citeturn578225view4 | Alta, não absoluta |
| Tucano | `eduwxyz/tucano`, repositório apontado pelo próprio `tucano.sh`; Electron, local-first, agentes, MCP, memória e aprovações. citeturn605834view0turn777520view0 | Workspace multiagente local | Apache-2.0. citeturn777520view0 | Muito alta |
| agentes.chat | `agentes-chat/agentes-chat`; mesmo código para self-host e cloud. citeturn605834view2 | Workspace geral humano+agentes | AGPL-3.0-only + termos adicionais de atribuição; licença comercial alternativa. citeturn605834view2 | Muito alta |
| OpenBot | o repositório pertinente é **`nightly-labs/openbot`**, ligado a `openbot.run`; workspace desktop local-first para agentes persistentes. citeturn578225view5turn260196search0 | Workspace desktop de agentes | Hoje source-available sob PolyForm Noncommercial 1.0.0; versões até 0.1.11 eram Apache-2.0. citeturn260196search2 | Muito alta |

A ambiguidade de **Orca** merece tratamento explícito. `stablyai/orca` é um IDE de agentes de desenvolvimento em desktop, com worktrees, review, bots, triggers e execução remota, sendo portanto o candidato mais provável. `orca-cli/orca`, porém, também corresponde literalmente a “orchestration layer for AI coding agents”: é um binário Go, usa SQLite, worktrees, DAG de runs e MCP. Para a Forja, ambos são relevantes, mas por motivos diferentes: o primeiro como referência de produto/desktop; o segundo como referência de kernel de coordenação. citeturn910350search9turn910350search3

## Anatomia interna dos projetos prioritários

**Paperclip.** A arquitetura mais importante do Paperclip é a separação entre **control plane** e **execution adapters**. A documentação define explicitamente que o control plane mantém registro de agentes, organograma, tarefas, objetivos, orçamento e heartbeats, enquanto os agentes executam externamente e “telefonam de volta” por adapters. Isso reduz acoplamento com Claude Code, Codex, agentes HTTP ou CLIs específicos e é diretamente relevante para a exigência da Forja de múltiplos runtimes. citeturn571582search1

O repositório é Node.js/TypeScript com UI React; o ambiente local sobe UI e API juntos e cria PostgreSQL embutido automaticamente. O spec de implementação descreve `server/` como REST API e serviços de orquestração e `packages/db/` como schema Drizzle, migrations e clientes PostgreSQL. O resultado é uma arquitetura de servidor relacional relativamente rica, adequada ao domínio multiempresa do Paperclip, mas muito maior do que a Forja precisaria em uma primeira versão local. citeturn578225view0turn740757search2

O domínio é particularmente interessante: empresas, agentes, organograma, issues, projetos, goals, budgets, approvals, heartbeat runs, secrets e activity/events são entidades persistentes, não apenas estruturas dentro do prompt. Issues possuem checkout atômico com execution locks, relações de bloqueio, comentários e work products; budgets têm limiares e hard stops baseados em gasto registrado. Esse é provavelmente o exemplo público mais próximo do conceito de “empresa + funcionários digitais” da Forja. citeturn571582search0

Há, porém, uma lição negativa importante: a riqueza do domínio aumenta a superfície de consistência. Issues públicas recentes documentam problemas de heartbeat que podiam continuar invocando adapters para trabalho `in_progress` sem verificar liveness, além de um caso em que uma transação de wakeup acessava o pool global durante a própria transação, gerando exaustão do pool sob concorrência. Outros bugs envolveram foreign keys no deletion graph de company/agent. Essas ocorrências não invalidam o projeto; elas ilustram que **scheduler, locks, ownership e lifecycle precisam ser tratados como um único subsistema invariável**, e não como lógica espalhada entre rotas e serviços. citeturn740757search4turn740757search5turn740757search12turn740757search13

Para a Forja, eu adotaria a ideia de Paperclip de **organização como dado de primeira classe**, mas não sua amplitude inicial. O mínimo deveria ser `Company → Project → Employee → Assignment/WorkItem → Run`, com budget, permissions e reporting line anexos, evitando criar dezenas de entidades antes de o ciclo de desenvolvimento autônomo estar funcionando. Essa é uma recomendação de síntese, não uma afirmação sobre Paperclip.

**Sloop.** Sloop é a referência mais alinhada aos princípios “determinismo acima de IA” e “zero overengineering”. Seu modelo de domínio declarado é pequeno: **flow = comportamento, ticket = trabalho, project = escopo**. Cada ticket recebe worktree e agente próprios. O daemon Rust limita paralelismo e horários, e o critério de sucesso não é a declaração textual do agente, mas evidência que o próprio kernel observa. citeturn578225view1turn850718search2

O ponto arquitetural mais valioso é a tripla de cada estágio: `action`, `result_check`, `fail_action`. Um agente pode executar `build`, mas o próprio agente não decide se o build foi bem-sucedido: um `builtin: commits` verifica se apareceu um commit. Um estágio de teste executa argv diretamente e decide pelo exit code. O merge é uma operação do kernel. Falha pode encerrar, continuar como advisory ou retornar a um estágio anterior por número limitado de tentativas. Isso transforma o LLM em **executor não confiável**, enquanto a state machine permanece determinística. citeturn850718search2

Tickets são Markdown versionável em `.agents/sloop/tickets/`; projetos também são arquivos; runtime state fica em SQLite local, escrito somente pelo daemon. O projeto oferece `reindex` para reconstruir o que é derivável de arquivos commitados e Git. Dependências `blocked_by` são validadas, incluindo detecção de ciclos. Runs mantêm `output.ndjson`, e o branch padrão por ticket segue `sloop/<id>`. citeturn850718search2

Essa combinação sugere uma regra central para a Forja: **não armazenar como estado autoritativo aquilo que pode ser novamente derivado de Git, arquivos de projeto ou eventos duráveis**. Estado derivável pode ser cache/projeção; decisões humanas, execuções, approvals, custos e resultados que não podem ser reconstruídos devem ser duráveis.

**Roy.** Roy é a melhor referência examinada para o limite entre a Forja e harnesses ACP. Seu core é deliberadamente estreito. `SessionEngine` é um actor por sessão; cada evento é enviado para um journal JSONL persistente e para um broadcast channel limitado. `SessionManager` mantém o registry de sessões vivas. `Daemon` publica o registry via Unix socket/WebSocket. `Transport` é uma abstração estreita cuja implementação ACP usa o SDK oficial. citeturn850718search0turn850718search1

A persistência é híbrida: o transcript operacional fica em `<session_id>.jsonl`; um “boot kit” mínimo fica em SQLite. Depois de reiniciar o daemon, uma sessão pode ser listada como archived, reproduzida ou ressuscitada. Quando o agente suporta continuidade, o ACP `sessionId` volta para `Transport::open`, preservando também o cursor do lado do harness. citeturn578225view2turn850718search0

Essa arquitetura é forte para a Forja porque evita o erro de transformar cada fragmento de streaming em dezenas de tabelas normalizadas. O journal sequencial é a fonte cronológica; SQLite contém índices/metadados necessários à recuperação. Além disso, Roy força limites de dependência: documentação interna recente registra que crates periféricos só conhecem o protocolo exportado e não podem referenciar `SessionManager`, `SessionEngine`, `Journal` ou `Transport`, uma separação compiler-enforced. citeturn850718search1

O projeto também mostra um risco concreto: a própria documentação do README consultado avisa que o listener WebSocket, quando habilitado diretamente, não possui autenticação e deve ficar em loopback ou atrás de uma camada autenticada. É exatamente o tipo de detalhe que a Forja deve resolver no contrato do core, não adicionar depois. citeturn578225view2

**OpenHands.** A arquitetura atual não deve ser inferida apenas de `OpenHands/OpenHands`. A separação vigente é: Agent Canvas no repositório principal; agente, ferramentas, conversations, workspaces, eventos e Agent Server em `software-agent-sdk`; scheduling/webhooks/run history em `automation`. Essa separação de responsabilidades é madura e útil como referência para um projeto que pode crescer, embora provavelmente excessiva para o bootstrap inicial da Forja. citeturn571582search4turn767007search0

O mecanismo de Conversation é event-oriented: `ConversationState` contém estado serializável e `EventLog` é append-only. Serviços auxiliares, como persistência, stuck detection, visualização e secret registry, observam o event log sem alterar estado diretamente. A mesma API escolhe `LocalConversation` ou `RemoteConversation` conforme o workspace; local roda in-process, remoto usa HTTP/WebSocket e container. citeturn767007search2

No Agent Server, uma conversation possui diretório com metadata e `events.jsonl`; no modo Docker, uma conversation pode receber um container isolado sob demanda. Requests e WebSockets adquirem leases de atividade; containers ociosos podem ser suspensos e recriados depois com histórico e workspace preservados. Essa distinção entre **conversation durability** e **runtime liveness** é particularmente boa: matar computação não significa apagar trabalho. citeturn767007search1

A automação é separada do executor. O scheduler procura automações vencidas e cria runs `PENDING`; o dispatcher, separado, pega esses runs e os executa. Isso evita que o relógio cron também seja responsável por processos longos. citeturn767007search8turn767007search3

Na segurança, OpenHands recomenda sandbox Docker para execução local não confiável. O workspace Docker proporciona isolamento e reprodutibilidade, enquanto mounts `rw` obviamente transferem capacidade de modificação para o agente. Essa clareza de boundary é mais útil à Forja do que tentar vender “sandbox” como propriedade binária. citeturn767007search6

**Tutti.** Tutti aproxima operações de agentes de Terraform/CI: `tutti.toml` declara roles, runtimes, workflows, hooks, gates e policies. O ciclo arquitetural oficial é **intake → execution → review → gate → record**, e o produto inclui tanto uma rota que controla CLIs existentes por `tmux` quanto uma rota API-direct com model provider, built-in tools, policy gate, SQLite event log e cost tracking. citeturn578225view3turn371141search0

Há uma decisão especialmente compatível com a Forja: a topologia da equipe é **configuration as code**. Roles podem resolver para runtimes; cada agente recebe worktree; workflows podem combinar prompts e comandos determinísticos; o dashboard é uma projeção do estado e recebe updates por SSE. citeturn578225view3

Tutti implementa claim leases para issues, políticas de comandos, registros JSONL de decisões, health probes de autenticação/provider, retries/backoff e rotação de perfis. A documentação também diferencia claramente funcionalidade construída de planejada, o que ajuda a não confundir intenção com comportamento atual. citeturn371141search0

Para a Forja, a ideia central a preservar é **“org code” sem transformar organograma em workflow visual**: a empresa define quem pode fazer o quê, mas o trabalho flui por estados e eventos verificáveis.

**ACP.** ACP não é um orquestrador. É um contrato JSON-RPC entre clientes e coding agents. O repositório oficial fornece schemas versionados e SDKs, incluindo Rust; v1 e o draft v2 expõem métodos dos dois lados e notifications. O ecossistema inclui adapters para Claude e Codex e um TCK que exercita initialize, lifecycle de sessão, prompt turns, cancellation, erros e higiene do transporte. citeturn371141search1turn371141search3turn371141search7turn371141search16

A conclusão arquitetural é que a Forja não deveria criar um protocolo proprietário para tudo que ACP já cobre. A fronteira correta seria algo semelhante a `RuntimeAdapter`: ACP como implementação preferencial quando disponível; adapters específicos somente para harnesses que não implementam ACP ou expõem capacidades críticas fora dele. O estado organizacional da Forja, porém, **não pertence ao ACP**: employee identity, project assignment, budget, permissions, gates e run provenance são conceitos do control plane.

**Orca.** `stablyai/orca` combina uma superfície de IDE com worktrees, agentes paralelos, bots acionáveis por GitHub/Linear/Slack, schedules/triggers, review de diff e execução local/remota. Memória de bots é mantida explicitamente em Markdown (`SOUL.md`, `MEMORY.md`), o que privilegia transparência e edição humana. citeturn578225view4

O design sugere separar **persona/memória declarativa** do transcript bruto. Para a Forja, isso significa que a identidade persistente de um Tech Lead não deveria ser simplesmente “a conversation que nunca termina”; instruções, memória consolidada e run sessions devem ter lifecycles independentes.

Como referência de kernel, `orca-cli/orca` é ainda mais interessante: um único binário Go guarda estado de runs em SQLite, cria worktrees isolados e expõe MCP para que agentes consultem ou conduzam a DAG de execução. Ele deixa coding para agentes externos e concentra isolamento, estado e review handoff. citeturn910350search3turn910350search8

**Tucano.** Tucano é provavelmente a referência desktop local-first mais próxima das restrições operacionais da Forja. É Electron/TypeScript; a UI React conversa via `MessagePort` com um **utility process** que possui SQLite, harnesses, runs, connectors, memory e routines. O trabalho do agente não acontece no renderer. Cada turn lança um harness isolado da configuração pessoal do usuário e monta contexto com workspace, instruções, memória, skills e conversa recente. citeturn777520view0

O mecanismo de permissões merece atenção especial. O harness não recebe livremente os MCPs do usuário; sua única fonte de ferramentas é um gateway MCP local. Cada turn recebe uma URL secreta que expõe apenas as tools autorizadas para aquele agente; chamadas sensíveis param no gateway, viram approval e, se aceitas, executam **a chamada exata aprovada**. citeturn777520view0

Tucano também separa ferramentas em níveis de acesso por agente, dá limite mensal e teto por resposta e oferece Docker Linux isolado como “computador” opcional. Credenciais de connectors são cifradas com chave guardada no Keychain/keyring/Windows protection. citeturn777520view0turn605834view0

O aspecto mais compatível com “otimização extrema de tokens” é que o contexto é reconstruído por turn, em vez de assumir uma sessão eterna de harness. Isso permite ao control plane selecionar memória e histórico relevante de maneira explícita. O trade-off é perder parte do cache/context state nativo de alguns harnesses; para a Forja, isso merece benchmark, não decisão apriorística.

**agentes.chat.** É propositalmente mais genérico do que a Forja, mas sua governança é relevante. Cada agente possui role, instructions, model, tools com access levels, memory, budget e responsável humano; agentes podem consultar uns aos outros; routines reagem a schedule ou eventos; merges, deploys e rollbacks exigem aprovação. citeturn605834view1

O stack publicado é Bun/Hono/Drizzle/PostgreSQL no servidor, React/Vite/TanStack na web, Expo mobile e Tauri desktop. O self-host padrão usa app + Postgres/pgvector; o projeto também possui um modo single-program com database embutido para equipes pequenas. citeturn605834view2

Como referência para a Forja, o ponto forte é o modelo de **responsible human + one-shot approval + audit log**. O ponto fraco como base direta é licença: AGPL-3.0-only com condição de atribuição no About e opção comercial. Se código da Forja incorporar código AGPL de maneira que forme obra derivada distribuída ou oferecida em rede nas condições cobertas pela licença, isso pode impor obrigações incompatíveis com uma fase privada; a decisão concreta exigiria análise jurídica, não apenas técnica. citeturn605834view2

**OpenBot.** A arquitetura atual é Electron main + SolidJS renderer, com CLIs locais e um **SQLite command log/read projections**. `src/main` controla lifecycle, segurança da janela e IPC; `src/backend` concentra adapters, persistência, scheduler de mensagens, transfers e browser; preload publica apenas uma API tipada para o renderer. O `openbot.db` é descrito como event log canônico e contém projeções de agents, conversations, provider bindings, queues, reactions e attachments. citeturn260196search0

A fila de mensagens é FIFO, persistente e crash-safe; agentes têm workspaces persistentes e sessões independentes por provider. Um ID de conversation local permanece estável mesmo quando o agent troca de provider; IDs de sessão nativos permanecem detalhes privados usados para resume. Essa é uma excelente separação entre **identidade lógica da Forja** e **identidade efêmera do runtime**. citeturn260196search2

Entretanto, sua postura de segurança atual é inadequada como modelo para a Forja: agentes rodam com `danger-full-access` e `approvalPolicy: never`, podendo manipular arquivos, comandos, rede e browser depois do consentimento inicial. O projeto documenta isso como decisão explícita, não como sandbox. Advisories publicados no fim de novembro de 2026 também mostram por que boundaries entre browser, IPC, tokens e host precisam ser reduzidos. citeturn260196search2turn260196search3

Finalmente, OpenBot não deve ser chamado hoje de “open source” no sentido OSI sem qualificação: o código atual está sob PolyForm Noncommercial 1.0.0; uso comercial requer licença separada. Versões antigas até 0.1.11 continuam Apache-2.0. citeturn260196search2

## Padrões que convergem entre os projetos

O padrão mais forte observado não é “multiagente”; é a existência de um **kernel determinístico que possui o estado e trata o agente como executor parcialmente não confiável**. Sloop verifica commits e exit codes em vez de aceitar autodeclarações. Paperclip faz checkout/locks e contabiliza custos no control plane. Tutti coloca gates e policies fora do prompt. OpenHands mantém conversation/event state fora do LLM. Roy mantém journal e sessão no daemon. Tucano controla tools em um gateway. citeturn850718search2turn571582search0turn578225view3turn767007search2turn850718search0turn777520view0

Isso leva a uma conclusão forte para a Forja: **o LLM não deveria ser a autoridade sobre estado organizacional, conclusão de tarefas, autorização, budget, merge, testes, retry count ou ownership**. Ele pode propor transições; o core valida pré-condições e executa transições.

Uma segunda convergência é **event log + projeções**. Roy usa JSONL + metadata SQLite; OpenHands usa event log por conversation; OpenBot descreve SQLite command log e read projections; Tutti grava ledgers/events e Sloop separa estado autoritativo de arquivos/Git de runtime state local. citeturn850718search0turn767007search1turn260196search0turn578225view3turn850718search2

Para a Forja, eu não recomendaria event sourcing “puro” como dogma. Uma alternativa menor é **transactional state + immutable event journal**: a mesma transação SQLite altera a tabela atual e insere um evento. As read models podem nascer de queries normais; só criar projeções específicas quando o volume ou a UI justificar. Isso preserva rastreabilidade sem obrigar replay completo de todos os aggregates.

Uma terceira convergência é **isolamento por unidade de trabalho**. Sloop, Tutti e Orca usam worktrees; OpenHands usa workspaces/containers; Tucano oferece container Linux por agente; OpenBot persiste workspaces separados, embora não imponha isolamento de host equivalente. citeturn850718search2turn578225view3turn578225view4turn767007search1turn777520view0turn260196search2

Para Forja, o melhor default parece ser **worktree por run ativo, não worktree eterna por funcionário**. “Funcionário dedicado por projeto” é uma propriedade organizacional; não precisa significar checkout dedicado permanente. Worktrees efêmeras ou reutilizáveis por projeto evitam crescimento de disco e stale state. Projetos de terceiros já documentaram problemas reais de worktrees órfãs e a necessidade de leases/cleanup, reforçando que lifecycle deve ser explícito. citeturn740757search46turn740757search26

Uma quarta convergência é a separação entre **logical agent** e **runtime session**. Um funcionário pode sobreviver a restart, troca de modelo, compactação e nova sessão. Roy preserva sessão lógica e resume ACP; OpenBot mantém conversation lógica separada de IDs de provider; Tucano reconstrói contexto por turn; OpenHands persiste conversation independentemente do container. citeturn578225view2turn260196search2turn777520view0turn767007search1

Portanto, o modelo de domínio da Forja deveria evitar `Employee == Session`. Uma decomposição melhor é:

| Conceito | Responsabilidade recomendada |
|---|---|
| Employee | identidade, cargo, competências, política, memória durável e lotação |
| RuntimeProfile | harness/model/default reasoning/capabilities |
| WorkItem | intenção de trabalho, dependências e acceptance criteria |
| Run | uma tentativa concreta de executar WorkItem |
| RuntimeSession | handle do harness, ACP session ID, provider-native cursor |
| WorkspaceLease | ownership temporário de worktree/sandbox |
| Approval | autorização humana para uma ação imutável/hashada |
| Artifact | diff, commit, test report, screenshot, log, PR |
| Event | fato imutável produzido pelo core |

Essa tabela é uma síntese proposta para a Forja, inspirada nos boundaries observados acima, não um schema copiado de nenhum projeto.

## Referências adicionais e lições por subsistema

Além dos prioritários, duas referências encontradas merecem acompanhar o desenho do core. `orca-cli/orca` demonstra como um **single binary + SQLite + worktrees + MCP** pode oferecer orquestração sem virar plataforma distribuída. Já `okikorg/orca-harness` demonstra outro extremo útil: um kernel Rust de execução pequeno em que memória, MCP, policy, retries e sessions entram como extensões, mantendo o loop central mínimo. citeturn910350search3turn910350search1

Para gestão de worktrees, `worktree-pool` é conceitualmente relevante porque modela lifecycle, mutex, leases e recusa de trabalho duplicado, além de preservar checkouts “quentes” para evitar reinstalações repetidas. A ideia de **pooling somente depois de medir o custo real de checkout/bootstrap** combina melhor com zero-overengineering do que adotar pool desde a v1. citeturn740757search26

Em workflows duráveis, OpenHands oferece uma lição simples: scheduler e dispatcher separados. Para a Forja local, isso não exige Kafka, Redis nem Temporal. Uma tabela `jobs` em SQLite com `due_at`, `lease_owner`, `lease_until`, `attempt`, `idempotency_key` e `status`, junto com um loop de polling/wakeup, já consegue reproduzir a propriedade essencial: **o relógio cria/torna trabalho elegível; workers executam; restart não perde o trabalho**. O desenho segue o princípio observado no scheduler/dispatcher do OpenHands, reduzido para processo único. citeturn767007search8turn767007search3

A pesquisa também indica uma posição pragmática sobre **MCP versus ACP**. MCP é apropriado para ferramentas/capabilities; ACP é apropriado para controlar coding agents. Tucano usa um gateway MCP como enforcement point para tools; Roy usa ACP como transport para harnesses; misturar os dois contratos em uma abstração única reduziria clareza. citeturn777520view0turn850718search0

Uma fronteira recomendada seria:

```text
Forja Core
   |
   +-- RuntimeAdapter
   |      +-- ACP
   |      +-- Claude/Codex CLI adapter, se necessário
   |
   +-- ToolBroker
   |      +-- MCP
   |      +-- built-ins determinísticos
   |
   +-- WorkspaceProvider
          +-- Git worktree
          +-- Docker/Podman sandbox
          +-- host trusted mode
```

A ideia é nossa síntese arquitetural; ACP e MCP permanecem protocolos independentes na implementação.

## Arquitetura candidata mínima para a Forja

A hipótese mais compatível com os princípios fornecidos é um **desktop shell fino sobre um daemon/core local único**, com SQLite como authority, journal append-only, executor de jobs, adapters de runtime e workspace manager. Não há evidência nesta fase de que microservices, broker externo, Postgres local, Kubernetes ou workflow engine distribuído tragam valor suficiente.

```text
┌──────────────────────────────────────────────────────┐
│ Desktop UI                                           │
│ empresa · projetos · funcionários · trabalho · audit │
└───────────────────────┬──────────────────────────────┘
                        │ typed IPC / local RPC
┌───────────────────────▼──────────────────────────────┐
│ FORJA CORE                                           │
│                                                      │
│ Domain         Scheduler       Policy/Gates          │
│ Company        durable jobs    permissions           │
│ Project        leases          approvals             │
│ Employee       retries         budgets               │
│ WorkItem       timers          acceptance checks     │
│ Run                                                  │
│                                                      │
│ Event journal + current state + artifact registry    │
└──────┬────────────────┬───────────────────┬───────────┘
       │                │                   │
┌──────▼───────┐ ┌──────▼────────┐ ┌────────▼─────────┐
│ Runtime      │ │ Workspace     │ │ Tool Broker      │
│ adapters     │ │ manager       │ │                  │
│ ACP          │ │ worktrees     │ │ MCP              │
│ CLI fallback │ │ sandbox       │ │ built-ins        │
└──────┬───────┘ └───────────────┘ └──────────────────┘
       │
 Claude Code / Codex / OpenCode / outros
```

**Rust é uma escolha defensável para o core, mas não precisa dominar o produto.** Sloop e Roy demonstram que Rust encaixa muito bem em daemons locais, process supervision, streams, sockets, SQLite e controle rigoroso de ownership. Tutti também valida Rust para CLI/orchestration. Ao mesmo tempo, Tucano e OpenBot demonstram que Electron/TypeScript acelera drasticamente desktop e integrações. citeturn578225view1turn850718search0turn578225view3turn777520view0turn260196search0

Minha hipótese preferida para testar seria **Rust core + Tauri/TypeScript UI**, mas com uma restrição importante: não criar uma arquitetura IPC sofisticada antes de existir necessidade. Um binário Rust pode expor comandos tipados ou um socket local; UI deveria ser substituível. Se Tauri trouxer fricção com PTY, streaming, browser embedding ou integração com harnesses, Electron não deve ser rejeitado por dogma. O determinismo importante está no core, não no framework de janela.

No banco, SQLite é a escolha natural para a primeira geração local-first. Sloop, Roy, Tucano e OpenBot usam SQLite em partes centrais do estado local; a vantagem para a Forja é uma única unidade transacional, backup simples e nenhuma dependência operacional. citeturn850718search2turn578225view2turn777520view0turn260196search0

O esquema inicial pode permanecer pequeno:

```text
companies
projects
employees
employee_project_assignments
work_items
work_item_dependencies
runs
runtime_sessions
workspace_leases
approvals
artifacts
events
cost_usage
jobs
```

`events` deve carregar algo como `seq`, `event_id`, `aggregate_type`, `aggregate_id`, `run_id`, `kind`, `occurred_at`, `payload`, `causation_id`, `correlation_id`. Não é necessário tornar cada tabela uma projeção reconstruída por replay; inserir evento e estado atual na mesma transação já fornece trilha causal.

O executor deveria adotar **at-least-once com handlers idempotentes**, não tentar exatamente-once. Para cada efeito externo, guardar `idempotency_key` e, quando possível, o identificador do efeito criado. Um run pode ter lease renovável. Se o processo morre, lease expira e um reconciler classifica o estado antes de refazer qualquer ação. A classificação deveria preferir evidência: processo existe? worktree existe? commit apareceu? CI concluiu? PR já foi criado? Esta recomendação é coerente com o estilo de Sloop e com os problemas de lifecycle observados em schedulers mais complexos. citeturn850718search2turn740757search4turn740757search5

O **happy path mínimo** de desenvolvimento autônomo deveria ser determinístico:

```text
WorkItem created
→ dependency check
→ assign Employee
→ acquire workspace lease
→ create/reuse worktree
→ open RuntimeSession
→ agent executes
→ core observes terminal result
→ deterministic validation
    git diff?
    forbidden paths?
    tests?
    lint?
    security gate?
→ reviewer agent apenas se política exigir
→ human approval apenas se risco exigir
→ land/merge
→ cleanup/release
→ Run completed
```

A etapa “agent says done” não aparece como gate.

Para hierarquia organizacional sem burocracia, **reporting line deve influenciar routing e escalation, não criar cerimônia obrigatória**. Um Full Stack Developer não precisa enviar tudo ao Tech Lead. Policy pode dizer que certos work items, áreas ou risco exigem review do Tech Lead/AppSec; o restante flui diretamente. Isso preserva a semântica de empresa sem replicar disfunções humanas.

Memória também deveria ter camadas diferentes. Uma proposta mínima seria `EmployeeProfile` versionado, `ProjectMemory` curada e `RunContext` efêmero. Não começaria com vector database. Busca FTS/SQLite + referências explícitas a arquivos e decisões provavelmente deve ser o baseline; embeddings só devem entrar se experimentos provarem ganho relevante em recall por token.

Segurança merece ser construída antes da autonomia. O padrão mais robusto observado é o de Tucano: harness com menos capabilities próprias possível, ferramentas mediadas por um broker, credenciais não colocadas no prompt e approvals vinculadas à operação exata. OpenBot fornece o contraexemplo explícito de full host access e mostra a superfície de risco correspondente. citeturn777520view0turn260196search3

Portanto, a ordem de modos recomendada é `read-only → workspace-write → privileged-with-approval`; “full host/yolo” pode existir como opt-in explícito, mas nunca como fundamento do sistema.

## Roadmap, dogfooding, experimentos e decisões de licença

O roadmap deve provar uma propriedade arquitetural por etapa, e não acumular features. **Primeiro**, construir somente core local, SQLite, um project, um employee developer, um runtime adapter, worktree, run state machine, logs e um gate de teste. O critério de sucesso é o processo morrer no meio de uma execução e, ao reiniciar, a Forja conseguir explicar exatamente o estado e continuar ou falhar com segurança. Isso testa a propriedade mais importante antes de UI rica.

**Depois**, adicionar múltiplos employees dedicados ao mesmo projeto, mas sem comunicação livre entre todos. O Tech Lead cria/decompõe WorkItems; developers executam; QA verifica por comandos determinísticos e, apenas onde necessário, por LLM. O experimento deve medir se a decomposição reduz tempo total ou apenas aumenta tokens e coordenação.

**Em seguida**, introduzir ACP como adapter formal, mantendo um adapter direto de CLI como controle. O benchmark deve executar o mesmo corpus de tarefas e registrar cold-start, time-to-first-event, total wall time, tokens, capacidade de resume, cancel latency, lost-context rate e divergências de capabilities. ACP só vira default se os dados justificarem.

**Depois**, incorporar policy broker e sandbox. O teste de segurança não deve ser “o agente se comportou”; deve ser uma suíte adversarial que tenta ler fora do workspace, exfiltrar segredo, executar comando bloqueado, escapar via symlink, reutilizar approval, usar credencial de outro employee e manter processo após cancelamento. Tucano e OpenHands fornecem referências práticas para gateway de tools e sandbox boundaries. citeturn777520view0turn767007search6

**Somente então** vale introduzir COO, Product Manager e workflows organizacionais mais altos. Antes disso, esses cargos correm o risco de serem apenas prompts caros sobre uma base que ainda não executa software com confiabilidade.

Para dogfooding, a própria Forja pode começar como projeto gerenciado dentro dela, mas os gates humanos devem cair gradualmente. Uma progressão segura seria: agentes apenas investigam; depois produzem patches sem merge; depois abrem branches/PRs; depois podem mergear mudanças de baixo risco quando testes e policies passam; por fim podem executar releases limitados. A remoção de cada gate precisa ser resultado de dados acumulados, não de confiança subjetiva.

Os experimentos devem gerar pelo menos quatro famílias de métricas. **Tempo:** queue latency, runtime startup, model latency, test time e wall time até merge. **Custo:** tokens novos, cache read/write, custo monetário e tokens desperdiçados em retries/coordenação. **Confiabilidade:** taxa de sucesso por primeiro run, recovery após kill, duplicação de efeitos, orphan worktrees/processes e retries. **Segurança:** tentativas bloqueadas, approvals, scopes usados e violations detectadas. Tutti, Paperclip, Tucano e OpenBot já demonstram que usage/cost, run telemetry e policy decisions podem ser tratadas como dados operacionais de primeira classe. citeturn371141search0turn571582search0turn777520view0turn260196search0

Em licenciamento, as referências mais fáceis de estudar e eventualmente incorporar são as permissivas: Paperclip e Orca sob MIT; Sloop, Tucano e ACP sob Apache-2.0; OpenHands também oferece código central sob MIT nas fontes consultadas. citeturn578225view0turn578225view4turn578225view1turn777520view0turn371141search2turn571582search4

Duas exceções exigem cuidado. **agentes.chat é AGPL-3.0-only**, com licença comercial alternativa e requisitos específicos de atribuição; deve ser tratado principalmente como referência arquitetural enquanto a estratégia de abertura da Forja não estiver definida. citeturn605834view2 **OpenBot atual é PolyForm Noncommercial**, portanto é source-available, não uma base adequada para incorporar código em produto comercial sem licença apropriada; apenas releases antigas até 0.1.11 permanecem Apache-2.0. citeturn260196search2 Roy, na versão examinada, ainda declara a licença como TBD, portanto copiar código dele seria prematuro mesmo que a arquitetura seja altamente relevante. citeturn578225view2

A principal conclusão da pesquisa é que a Forja não precisa inventar uma nova teoria de agentes. Ela precisa combinar, de forma muito menor, cinco ideias já validadas separadamente: **domínio organizacional persistente do Paperclip; kernel determinístico e evidence-based do Sloop; boundary de runtime do Roy/ACP; event/workspace durability do OpenHands; e enforcement de ferramentas do Tucano**. citeturn571582search1turn850718search2turn850718search0turn767007search1turn777520view0

A hipótese arquitetural mais promissora é, portanto, uma **aplicação desktop local-first com core único em Rust, SQLite, scheduler durável, journal de eventos, employees persistentes separados de sessions, worktrees por run, ACP como primeiro adapter de coding harness, MCP como boundary de ferramentas, approvals imutáveis e verificações determinísticas como autoridade sobre o que significa “feito”**. Essa arquitetura preserva os princípios fornecidos para a Forja sem importar a complexidade organizacional do Paperclip, a infraestrutura de deployment do OpenHands ou a superfície generalista de agentes.chat/Tucano antes de elas serem necessárias.