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

$targetRoot = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $repoRoot "target" }
$destinationDirectory = Join-Path $repoRoot "apps\desktop\src-tauri\binaries"
New-Item -ItemType Directory -Path $destinationDirectory -Force | Out-Null
# fake-agent is the only runtime in Heartbeat; the daemon looks for it beside forjad.exe.
foreach ($name in "forjad", "fake-agent") {
    $source = Join-Path $targetRoot "release\$name.exe"
    $destination = Join-Path $destinationDirectory "$name-$targetTriple.exe"
    Copy-Item -LiteralPath $source -Destination $destination -Force
    Get-Item $destination | Select-Object FullName, Length | ConvertTo-Json
}
