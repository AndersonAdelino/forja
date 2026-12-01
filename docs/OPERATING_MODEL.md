# Modelo operacional (visão, não escopo Genesis)

Company → Ecosystem (opcional) → Project → Employee → WorkItem → Run. Role Pack versionado define competências, skills, workflows, permissões e avaliações. Employee não é sessão, modelo nem worktree. Identidade persistente, memória de projeto curada, contexto de run efêmero. Sem criação livre de cargos no produto.

COO no nível empresa; PM, Tech Lead, Full Stack e QA dedicados por projeto por padrão; DevOps/SRE e AppSec podem ser compartilhados. Transferências explícitas. Um trabalho ativo por funcionário por padrão. Globalmente um job ativo inicialmente; medir antes de aumentar.

Fluxos por risco: baixo → dev + checks determinísticos; médio → validação direcionada; alto → QA/AppSec/tech lead quando exigidos, checks paralelos e aprovação humana. Gate de evidência, nunca afirmação textual. Playwright Test Agents para criar/manter testes, não obrigatório em todo PR. Nenhum deploy autônomo na fase inicial.
