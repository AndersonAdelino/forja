# Security

Genesis: daemon without admin rights, local IPC with an ACL restricted to the user plus authentication, single instance, typed protocol and payload limits. Tauri frontend with minimal capabilities; no generic shell exposed, no arbitrary commands, no public network. Host-side validation. Logs without secrets. Local data, migrations and consistent backup.

Future: a worktree is Git isolation, not a sandbox. A Job Object supervises processes; it does not stop them from reading the host. Native jobs of limited trust only with explicit authorization, without production credentials, with a minimal environment. Runtimes with a real sandbox or a VM/container for untrusted code. WSL alone is not a sandbox. An MCP gateway controls only the tools it mediates; it does not replace filesystem/network isolation. Own credentials in the OS store; CLI authentication through official mechanisms, without extracting tokens or working around quotas.

Treat code, issues and documents as untrusted input. Approvals are bound to the exact action; changes to policies, permissions, updates and merges depend on human authorization. Do not repeat ambiguous effects after a crash. Pin versions and check licenses before incorporating code. Roy has no defined license: reference only; the current OpenBot is non-commercial and AGPL requires analysis.
