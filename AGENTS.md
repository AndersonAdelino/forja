# Instruções para agentes de engenharia

Leia README, docs/PRINCIPLES.md, docs/ARCHITECTURE.md, docs/PERFORMANCE.md, docs/SECURITY.md e a issue atual. Consulte demais documentos sob demanda. Não carregue relatórios completos automaticamente.

- Trabalhe apenas no escopo da issue e da versão atual (Genesis). Não implemente funcionalidades futuras sem autorização.
- Prefira código determinístico, dependências mínimas e commits pequenos. Não reestruture por preferência estética.
- Execute testes pertinentes, registre comandos, resultados e limitações. Não invente evidência. Não enfraqueça assertions para passar.
- Preserve dados, credenciais e permissões. Não leia arquivos pessoais, extraia tokens, publique segredos ou contorne limites de provedores.
- Não faça merge, deploy, publicação, alteração de políticas de segurança ou ampliação de privilégios sem autorização humana.
- Mantenha mudanças reversíveis; use branch própria e PR. Não execute comandos destrutivos no workspace do usuário.
- Windows é prioritário. Não presuma compatibilidade Linux/macOS sem testes.
- Meça desempenho em release, separando debug; não declare metas atingidas sem medições.
- Relate bloqueios rapidamente com evidência e próximo passo. Não crie loops infinitos de revisão.
- Não avance para Heartbeat até aceite de Genesis.
