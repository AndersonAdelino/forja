# Instalador Genesis v0.0.1

## Artefato validado

| Item | Valor |
|---|---|
| Formato | NSIS x64, instalação `currentUser` |
| Arquivo | `target/release/bundle/nsis/Forja_0.0.1_x64-setup.exe` |
| Tamanho | 2.862.823 bytes |
| SHA-256 | `7c539fbd0cca2dbf8cd79ec405980bedd83e47779543d35ae4905af95d0d0135` |
| Daemon | `forjad.exe` incluído como sidecar ao lado de `forja.exe` |
| WebView2 validado | 158.0.4370.45 |
| Assinatura | Ausente; artefato local não publicado |

O modo WebView2 é `downloadBootstrapper` silencioso. Uma máquina sem runtime compatível precisará de rede durante a instalação.

## Smoke test executado

Comando:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts/smoke-installer.ps1
```

Resultados observados:

- instalador e desinstalador retornaram código zero;
- `forja.exe`, `forjad.exe` e `uninstall.exe` foram instalados;
- a janela instalada chegou ao estado `Online` duas vezes;
- o daemon sobreviveu ao fechamento da primeira UI e permaneceu no mesmo PID na reabertura;
- o journal registrou exatamente um startup;
- `forjad diagnostics` respondeu por IPC autenticado em 4 ms, com 1.355.776 bytes de commit privado na amostra;
- a desinstalação removeu os binários e preservou `forja.db`, `ipc-token` e `forjad.log`.

## Política de dados

O diretório padrão é `%LOCALAPPDATA%\com.groupia.forja`.

- A desinstalação comum **preserva** banco, token, journal e logs.
- O hook NSIS para o daemon antes de atualizar ou desinstalar, evitando deixar trabalho duplicado ou o executável bloqueado.
- A opção explícita `uninstall.exe /DELETEAPPDATA` remove os dados padrão pelo comportamento do NSIS/Tauri. Ela é destrutiva e **não foi exercitada** no smoke test, para não arriscar dados reais do usuário.
- `FORJA_DATA_DIR` existe para testes isolados. A opção `/DELETEAPPDATA` segue o diretório padrão do NSIS, não esse override de teste.

## Rebuild

```powershell
pnpm --dir apps/desktop tauri build
Get-FileHash target/release/bundle/nsis/Forja_0.0.1_x64-setup.exe -Algorithm SHA256
```

`build:sidecar` compila o daemon release e copia `forjad-x86_64-pc-windows-msvc.exe` para a área de sidecars. O binário copiado é artefato de build e não é versionado.
