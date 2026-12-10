param(
    [string]$InstallerPath = (Join-Path $PSScriptRoot "..\target\release\bundle\nsis\Forja_0.0.6_x64-setup.exe")
)

$ErrorActionPreference = "Stop"
$installer = (Resolve-Path $InstallerPath).Path
$installDirectory = Join-Path $env:TEMP "forja-install-smoke-$([guid]::NewGuid().ToString('N'))"
$dataDirectory = Join-Path $env:TEMP "forja-install-data-$([guid]::NewGuid().ToString('N'))"
$uiProcesses = @()
$daemonPid = $null
$installedForjad = $null

function Wait-WindowOnline {
    param([System.Diagnostics.Process]$Process)
    $deadline = [DateTime]::UtcNow.AddSeconds(15)
    while ($true) {
        $Process.Refresh()
        if ($Process.HasExited) {
            throw "Installed desktop exited before Online with code $($Process.ExitCode)"
        }
        if ($Process.MainWindowTitle -like "*Online*") {
            return
        }
        if ([DateTime]::UtcNow -ge $deadline) {
            throw "Timed out waiting for the installed desktop Online state"
        }
        Start-Sleep -Milliseconds 25
    }
}

function Close-Ui {
    param([System.Diagnostics.Process]$Process)
    if ($null -eq $Process) {
        return
    }
    $Process.Refresh()
    if ($Process.HasExited) {
        return
    }
    $null = $Process.CloseMainWindow()
    if (-not $Process.WaitForExit(5000)) {
        Stop-Process -Id $Process.Id -Force
        $Process.WaitForExit()
    }
}

function Get-DaemonPid {
    param([string]$DataDirectory)
    $logPath = Join-Path $DataDirectory "forjad.log"
    $deadline = [DateTime]::UtcNow.AddSeconds(10)
    while ($true) {
        if (Test-Path $logPath) {
            $match = [regex]::Match((Get-Content $logPath -Raw), "daemon started; version=[\d.]+; pid=(\d+)")
            if ($match.Success) {
                return [int]$match.Groups[1].Value
            }
        }
        if ([DateTime]::UtcNow -ge $deadline) {
            throw "Installed daemon startup was not recorded"
        }
        Start-Sleep -Milliseconds 50
    }
}

New-Item -ItemType Directory -Path $installDirectory | Out-Null
New-Item -ItemType Directory -Path $dataDirectory | Out-Null
$env:FORJA_DATA_DIR = $dataDirectory
Remove-Item Env:FORJA_DAEMON_PATH -ErrorAction SilentlyContinue

try {
    $webViewRoot = Join-Path ${env:ProgramFiles(x86)} "Microsoft\EdgeWebView\Application"
    $webViewVersion = Get-ChildItem $webViewRoot -Directory -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match '^\d+\.\d+\.\d+\.\d+$' } |
        Sort-Object { [version]$_.Name } -Descending |
        Select-Object -First 1 -ExpandProperty Name
    if (-not $webViewVersion) {
        throw "WebView2 was not found"
    }

    $installerItem = Get-Item $installer
    $installerHash = (Get-FileHash $installer -Algorithm SHA256).Hash.ToLowerInvariant()
    $installProcess = Start-Process -FilePath $installer -ArgumentList "/S", "/D=$installDirectory" -Wait -PassThru
    if ($installProcess.ExitCode -ne 0) {
        throw "Installer failed with exit code $($installProcess.ExitCode)"
    }

    $installedForja = Join-Path $installDirectory "forja.exe"
    $installedForjad = Join-Path $installDirectory "forjad.exe"
    $uninstaller = Join-Path $installDirectory "uninstall.exe"
    $installedAgent = Join-Path $installDirectory "fake-agent.exe"
    foreach ($requiredFile in @($installedForja, $installedForjad, $installedAgent, $uninstaller)) {
        if (-not (Test-Path $requiredFile)) {
            throw "Required installed file is missing: $requiredFile"
        }
    }

    $firstUi = Start-Process -FilePath $installedForja -PassThru
    $uiProcesses += $firstUi
    Wait-WindowOnline -Process $firstUi
    $daemonPid = Get-DaemonPid -DataDirectory $dataDirectory
    Close-Ui -Process $firstUi
    $null = Get-Process -Id $daemonPid -ErrorAction Stop

    $secondUi = Start-Process -FilePath $installedForja -PassThru
    $uiProcesses += $secondUi
    Wait-WindowOnline -Process $secondUi
    $sameDaemon = (Get-Process -Id $daemonPid -ErrorAction Stop).Id -eq $daemonPid
    Close-Ui -Process $secondUi

    $diagnostics = (& $installedForjad diagnostics | ConvertFrom-Json)
    if ($LASTEXITCODE -ne 0) {
        throw "Installed forjad diagnostics failed with exit code $LASTEXITCODE"
    }
    $log = Get-Content (Join-Path $dataDirectory "forjad.log") -Raw
    $startupCount = ([regex]::Matches($log, "daemon started")).Count
    if ($startupCount -ne 1) {
        throw "Expected one installed daemon startup, found $startupCount"
    }

    $uninstallProcess = Start-Process -FilePath $uninstaller -ArgumentList "/S" -Wait -PassThru
    if ($uninstallProcess.ExitCode -ne 0) {
        throw "Uninstaller failed with exit code $($uninstallProcess.ExitCode)"
    }
    $uninstallDeadline = [DateTime]::UtcNow.AddSeconds(15)
    while ((Test-Path $installedForjad) -and [DateTime]::UtcNow -lt $uninstallDeadline) {
        Start-Sleep -Milliseconds 100
    }
    if ((Test-Path $installedForja) -or (Test-Path $installedForjad) -or (Test-Path $installedAgent)) {
        throw "Installed binaries remained after uninstall: $((Get-ChildItem $installDirectory -Recurse -File).Name -join ', ')"
    }

    $preservedFiles = @("forja.db", "ipc-token", "forjad.log") | ForEach-Object {
        Join-Path $dataDirectory $_
    }
    $dataPreserved = (@($preservedFiles | Where-Object { -not (Test-Path $_) }).Count -eq 0)
    if (-not $dataPreserved) {
        throw "Uninstall did not preserve the application data"
    }

    [pscustomobject]@{
        result = "passed"
        installer = $installer
        installer_bytes = $installerItem.Length
        sha256 = $installerHash
        install_mode = "currentUser"
        webview2 = $webViewVersion
        daemon_survived_ui_close = $true
        same_daemon_after_reopen = $sameDaemon
        daemon_startup_count = $startupCount
        ipc_latency_ms = $diagnostics.ipc_latency_ms
        daemon_private_bytes = $diagnostics.metrics.privateBytes
        data_preserved_on_uninstall = $dataPreserved
        delete_app_data_option_exercised = $false
    } | ConvertTo-Json
}
finally {
    foreach ($process in $uiProcesses) {
        Close-Ui -Process $process
    }
    if ($null -ne $installedForjad -and (Test-Path $installedForjad)) {
        & $installedForjad stop 2>$null | Out-Null
    }
    if ($null -ne $daemonPid) {
        $daemonProcess = Get-Process -Id $daemonPid -ErrorAction SilentlyContinue
        if ($null -ne $daemonProcess) {
            $null = $daemonProcess.WaitForExit(5000)
            if (-not $daemonProcess.HasExited) {
                Stop-Process -Id $daemonPid -Force -ErrorAction SilentlyContinue
            }
        }
    }
    $uninstaller = Join-Path $installDirectory "uninstall.exe"
    if (Test-Path $uninstaller) {
        Start-Process -FilePath $uninstaller -ArgumentList "/S" -Wait -ErrorAction SilentlyContinue
    }
    Remove-Item -LiteralPath $installDirectory -Recurse -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $dataDirectory -Recurse -Force -ErrorAction SilentlyContinue
}
