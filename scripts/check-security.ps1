# Deterministic dependency, license and secret checks. Run before any release.
# Requires cargo-deny, pnpm and gitleaks on PATH. Secrets: all commits plus the whole working
# tree (new, staged and modified files), excluding build output (see .gitleaks.toml).
$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")

$checks = [ordered]@{
    "cargo deny"       = { cargo deny check }
    "pnpm audit"       = { pnpm --dir apps/desktop audit }
    "gitleaks history" = { gitleaks git --no-banner --redact . }
    "gitleaks worktree" = { gitleaks dir --no-banner --redact . }
}

foreach ($name in $checks.Keys) {
    Write-Host "== $name"
    & $checks[$name]
    if ($LASTEXITCODE -ne 0) {
        throw "$name failed with exit code $LASTEXITCODE"
    }
}
Write-Host "All security checks passed."
