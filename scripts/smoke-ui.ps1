param(
    [string]$ForjaExe = (Join-Path $PSScriptRoot "..\target\release\forja.exe"),
    [string]$ForjadExe = (Join-Path $PSScriptRoot "..\target\release\forjad.exe")
)

$ErrorActionPreference = "Stop"
$dataDirectory = Join-Path $env:TEMP "forja-ui-smoke-$([guid]::NewGuid().ToString('N'))"
$uiProcesses = @()
$daemonPid = $null

function Wait-WindowOnline {
    param([System.Diagnostics.Process]$Process)
    $deadline = [DateTime]::UtcNow.AddSeconds(15)
    while ($true) {
        $Process.Refresh()
        if ($Process.HasExited) {
            throw "Desktop exited before Online with code $($Process.ExitCode)"
        }
        if ($Process.MainWindowTitle -like "*Online*") {
            return
        }
        if ([DateTime]::UtcNow -ge $deadline) {
            throw "Timed out waiting for the desktop Online state"
        }
        Start-Sleep -Milliseconds 25
    }
}

function Wait-DaemonStartup {
    param([string]$LogPath, [int]$ExpectedCount)
    $deadline = [DateTime]::UtcNow.AddSeconds(15)
    while ($true) {
        if (Test-Path $LogPath) {
            $matches = [regex]::Matches((Get-Content $LogPath -Raw), "daemon started; version=0\.0\.1; pid=(\d+)")
            if ($matches.Count -ge $ExpectedCount) {
                return $matches[$ExpectedCount - 1]
            }
        }
        if ([DateTime]::UtcNow -ge $deadline) {
            throw "Daemon startup $ExpectedCount was not found in the log"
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

function Stop-Daemon {
    param([int]$ProcessId)
    & $ForjadExe stop | Out-Null
    $process = Get-Process -Id $ProcessId -ErrorAction SilentlyContinue
    if ($null -ne $process) {
        $null = $process.WaitForExit(5000)
    }
    if ($null -ne (Get-Process -Id $ProcessId -ErrorAction SilentlyContinue)) {
        throw "Daemon $ProcessId did not stop after the explicit stop command"
    }
}

New-Item -ItemType Directory -Path $dataDirectory | Out-Null
$env:FORJA_DATA_DIR = $dataDirectory
$env:FORJA_DAEMON_PATH = (Resolve-Path $ForjadExe).Path
$forjaPath = (Resolve-Path $ForjaExe).Path

try {
    $logPath = Join-Path $dataDirectory "forjad.log"
    $firstUi = Start-Process -FilePath $forjaPath -PassThru
    $uiProcesses += $firstUi
    Wait-WindowOnline -Process $firstUi
    $firstStartup = Wait-DaemonStartup -LogPath $logPath -ExpectedCount 1
    $daemonPid = [int]$firstStartup.Groups[1].Value
    $null = Get-Process -Id $daemonPid -ErrorAction Stop

    Close-Ui -Process $firstUi
    $daemonAfterClose = Get-Process -Id $daemonPid -ErrorAction Stop

    $secondUi = Start-Process -FilePath $forjaPath -PassThru
    $uiProcesses += $secondUi
    Wait-WindowOnline -Process $secondUi
    $daemonAfterReopen = Get-Process -Id $daemonPid -ErrorAction Stop
    $startupCount = ([regex]::Matches((Get-Content $logPath -Raw), "daemon started")).Count
    if ($startupCount -ne 1) {
        throw "Expected one daemon startup after reopen, found $startupCount"
    }

    Stop-Daemon -ProcessId $daemonPid
    Close-Ui -Process $secondUi

    $thirdUi = Start-Process -FilePath $forjaPath -PassThru
    $uiProcesses += $thirdUi
    Wait-WindowOnline -Process $thirdUi
    $secondStartup = Wait-DaemonStartup -LogPath $logPath -ExpectedCount 2
    $recoveredDaemonPid = [int]$secondStartup.Groups[1].Value
    if ($recoveredDaemonPid -eq $daemonPid) {
        throw "Daemon recovery did not create a new process"
    }
    $null = Get-Process -Id $recoveredDaemonPid -ErrorAction Stop
    Close-Ui -Process $thirdUi
    Stop-Daemon -ProcessId $recoveredDaemonPid
    $daemonPid = $recoveredDaemonPid

    [pscustomobject]@{
        result = "passed"
        daemonPid = $daemonAfterClose.Id
        daemonSurvivedFirstClose = ($daemonAfterClose.Id -ne $null)
        sameDaemonAfterReopen = ($daemonAfterReopen.Id -eq $daemonAfterClose.Id)
        recoveredDaemonPid = $recoveredDaemonPid
        daemonRecoveredAfterStop = ($recoveredDaemonPid -ne $daemonAfterClose.Id)
        daemonStartupCount = 2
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
