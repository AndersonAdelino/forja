# Segurança

Genesis: daemon sem admin, IPC local com ACL restrita ao usuário e autenticação, instância única, protocolo tipado e limites de payload. Frontend Tauri com capabilities mínimas; nada de shell genérico exposto, comandos arbitrários ou rede pública. Validação host-side. Logs sem segredos. Dados locais, migrations e backup consistente.

Futuro: worktree é isolamento Git, não sandbox. Job Object supervisiona processos, não impede leitura do host. Jobs nativos de confiança limitada só com autorização explícita, sem credenciais de produção, environment mínimo. Runtimes com sandbox real ou VM/container para código não confiável. WSL sozinho não é sandbox. Gateway MCP controla apenas ferramentas mediadas; não substitui isolamento de filesystem/network. Credenciais próprias no store do SO; autenticação de CLIs por mecanismos oficiais, sem extrair tokens ou contornar quotas.

Tratar código, issues e documentos como entrada não confiável. Approvals vinculadas à ação exata; alterações em políticas, permissões, updates e merge dependem de autorização humana. Não repetir efeitos ambíguos após crash. Fixar versões, verificar licenças antes de incorporar código. Roy sem licença definida: referência apenas; OpenBot atual não comercial e AGPL exigem análise.
