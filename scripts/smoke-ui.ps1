param(
    [string]$ForjaExe = (Join-Path $PSScriptRoot "..\target\release\forja.exe"),
    [string]$ForjadExe = (Join-Path $PSScriptRoot "..\target\release\forjad.exe")
)

$ErrorActionPreference = "Stop"
$dataDirectory = Join-Path $env:TEMP "forja-ui-smoke-$([guid]::NewGuid().ToString('N'))"
$uiProcesses = @()
$daemonPid = $null

function Wait-ForFile {
    param([string]$Path, [int]$TimeoutMilliseconds = 15000)
    $deadline = [DateTime]::UtcNow.AddMilliseconds($TimeoutMilliseconds)
    while (-not (Test-Path $Path)) {
        if ([DateTime]::UtcNow -ge $deadline) {
            throw "Timed out waiting for $Path"
        }
        Start-Sleep -Milliseconds 100
    }
}

function Close-Ui {
    param([System.Diagnostics.Process]$Process)
    if ($null -eq $Process -or $Process.HasExited) {
        return
    }
    $null = $Process.CloseMainWindow()
    if (-not $Process.WaitForExit(5000)) {
        Stop-Process -Id $Process.Id -Force
        $Process.WaitForExit()
    }
}

New-Item -ItemType Directory -Path $dataDirectory | Out-Null
$env:FORJA_DATA_DIR = $dataDirectory
$env:FORJA_DAEMON_PATH = (Resolve-Path $ForjadExe).Path
$forjaPath = (Resolve-Path $ForjaExe).Path

try {
    $firstUi = Start-Process -FilePath $forjaPath -PassThru
    $uiProcesses += $firstUi
    $logPath = Join-Path $dataDirectory "forjad.log"
    Wait-ForFile -Path $logPath
    $startupDeadline = [DateTime]::UtcNow.AddSeconds(15)
    while ($true) {
        $firstLog = Get-Content $logPath -Raw
        $startupMatch = [regex]::Match($firstLog, "daemon started; version=0\.0\.1; pid=(\d+)")
        if ($startupMatch.Success) {
            break
        }
        if ([DateTime]::UtcNow -ge $startupDeadline) {
            throw "Daemon startup record was not found in the log"
        }
        Start-Sleep -Milliseconds 100
    }
    $daemonPid = [int]$startupMatch.Groups[1].Value
    $null = Get-Process -Id $daemonPid -ErrorAction Stop

    Close-Ui -Process $firstUi
    $daemonAfterClose = Get-Process -Id $daemonPid -ErrorAction Stop

    $secondUi = Start-Process -FilePath $forjaPath -PassThru
    $uiProcesses += $secondUi
    Start-Sleep -Seconds 2
    if ($secondUi.HasExited) {
        throw "Second desktop process exited prematurely with code $($secondUi.ExitCode)"
    }
    $daemonAfterReopen = Get-Process -Id $daemonPid -ErrorAction Stop
    $secondLog = Get-Content $logPath -Raw
    $startupCount = ([regex]::Matches($secondLog, "daemon started")).Count
    if ($startupCount -ne 1) {
        throw "Expected one daemon startup, found $startupCount"
    }

    Close-Ui -Process $secondUi
    & $ForjadExe stop | Out-Null
    $daemonProcess = Get-Process -Id $daemonPid -ErrorAction SilentlyContinue
    if ($null -ne $daemonProcess) {
        $null = $daemonProcess.WaitForExit(5000)
    }
    if ($null -ne (Get-Process -Id $daemonPid -ErrorAction SilentlyContinue)) {
        throw "Daemon did not stop after the explicit stop command"
    }

    [pscustomobject]@{
        result = "passed"
        daemonPid = $daemonPid
        daemonSurvivedFirstClose = ($daemonAfterClose.Id -eq $daemonPid)
        sameDaemonAfterReopen = ($daemonAfterReopen.Id -eq $daemonPid)
        daemonStartupCount = $startupCount
        desktopReopened = $true
    } | ConvertTo-Json
}
finally {
    foreach ($process in $uiProcesses) {
        if ($null -ne $process -and -not $process.HasExited) {
            Close-Ui -Process $process
        }
    }
    & $ForjadExe stop 2>$null | Out-Null
    if ($null -ne $daemonPid) {
        $daemonProcess = Get-Process -Id $daemonPid -ErrorAction SilentlyContinue
        if ($null -ne $daemonProcess) {
            $null = $daemonProcess.WaitForExit(5000)
        }
    }
    Remove-Item -LiteralPath $dataDirectory -Recurse -Force -ErrorAction SilentlyContinue
}
