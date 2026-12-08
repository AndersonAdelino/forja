$ErrorActionPreference = "Stop"
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$hostLine = (& rustc -vV | Where-Object { $_ -like "host:*" })
if (-not $hostLine) {
    throw "Could not determine the Rust host target"
}
$targetTriple = $hostLine.Substring(5).Trim()
if ($targetTriple -ne "x86_64-pc-windows-msvc") {
    throw "Genesis currently supports only x86_64-pc-windows-msvc, not $targetTriple"
}

& cargo build --package forja-daemon --release
if ($LASTEXITCODE -ne 0) {
    throw "Daemon release build failed with exit code $LASTEXITCODE"
}

$source = Join-Path $repoRoot "target\release\forjad.exe"
$destinationDirectory = Join-Path $repoRoot "apps\desktop\src-tauri\binaries"
$destination = Join-Path $destinationDirectory "forjad-$targetTriple.exe"
New-Item -ItemType Directory -Path $destinationDirectory -Force | Out-Null
Copy-Item -LiteralPath $source -Destination $destination -Force
Get-Item $destination | Select-Object FullName, Length | ConvertTo-Json
