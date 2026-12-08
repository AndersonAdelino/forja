param(
    [ValidateRange(2, 100)]
    [int]$Iterations = 20,
    [string]$ForjaExe = (Join-Path $PSScriptRoot "..\target\release\forja.exe"),
    [string]$ForjadExe = (Join-Path $PSScriptRoot "..\target\release\forjad.exe"),
    [string]$OutputPath = (Join-Path $PSScriptRoot "..\artifacts\genesis-benchmark.json")
)

$ErrorActionPreference = "Stop"
$forjaPath = (Resolve-Path $ForjaExe).Path
$forjadPath = (Resolve-Path $ForjadExe).Path
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$uiProcesses = @()
$daemonPids = @()
$tempDirectories = @()

function New-DataDirectory {
    param([string]$Label)
    $path = Join-Path $env:TEMP "forja-benchmark-$Label-$([guid]::NewGuid().ToString('N'))"
    New-Item -ItemType Directory -Path $path | Out-Null
    $script:tempDirectories += $path
    return $path
}

function Get-DaemonPid {
    param([string]$DataDirectory)
    $logPath = Join-Path $DataDirectory "forjad.log"
    $deadline = [DateTime]::UtcNow.AddSeconds(10)
    while ($true) {
        if (Test-Path $logPath) {
            $match = [regex]::Match((Get-Content $logPath -Raw), "daemon started; version=0\.0\.1; pid=(\d+)")
            if ($match.Success) {
                return [int]$match.Groups[1].Value
            }
        }
        if ([DateTime]::UtcNow -ge $deadline) {
            throw "Daemon startup was not recorded in $logPath"
        }
        Start-Sleep -Milliseconds 50
    }
}

function Wait-WindowOnline {
    param(
        [System.Diagnostics.Process]$Process,
        [System.Diagnostics.Stopwatch]$Stopwatch
    )
    $deadline = [DateTime]::UtcNow.AddSeconds(15)
    while ($true) {
        $Process.Refresh()
        if ($Process.HasExited) {
            throw "Desktop exited before becoming usable with code $($Process.ExitCode)"
        }
        if ($Process.MainWindowTitle -like "*Online*") {
            return [math]::Round($Stopwatch.Elapsed.TotalMilliseconds, 2)
        }
        if ([DateTime]::UtcNow -ge $deadline) {
            throw "Timed out waiting for the desktop Online state"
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

function Stop-Daemon {
    param([int]$ProcessId)
    & $forjadPath stop | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "forjad stop failed with exit code $LASTEXITCODE"
    }
    $process = Get-Process -Id $ProcessId -ErrorAction SilentlyContinue
    if ($null -ne $process) {
        $null = $process.WaitForExit(5000)
    }
    if ($null -ne (Get-Process -Id $ProcessId -ErrorAction SilentlyContinue)) {
        throw "Daemon $ProcessId did not stop cleanly"
    }
}

function Get-TreeIds {
    param([int]$RootId, [int]$ExcludeId = 0)
    $all = Get-CimInstance Win32_Process | Select-Object ProcessId, ParentProcessId
    $ids = @($RootId)
    do {
        $added = $false
        foreach ($process in $all) {
            if (($ids -contains $process.ParentProcessId) -and ($ids -notcontains $process.ProcessId)) {
                $ids += [int]$process.ProcessId
                $added = $true
            }
        }
    } while ($added)
    return @($ids | Where-Object { $_ -ne $ExcludeId })
}

function Get-ProcessTotals {
    param([int[]]$Ids)
    $processes = @(Get-Process -Id $Ids -ErrorAction SilentlyContinue)
    [pscustomobject]@{
        process_count = $processes.Count
        private_bytes = [uint64](($processes | Measure-Object PrivateMemorySize64 -Sum).Sum)
        working_set_bytes = [uint64](($processes | Measure-Object WorkingSet64 -Sum).Sum)
        processor_seconds = [double](($processes | ForEach-Object { $_.TotalProcessorTime.TotalSeconds } | Measure-Object -Sum).Sum)
    }
}

function Get-Percentile {
    param([double[]]$Values, [double]$Percentile)
    $sorted = @($Values | Sort-Object)
    $index = [math]::Ceiling($sorted.Count * $Percentile) - 1
    return [math]::Round($sorted[$index], 2)
}

function Get-NumberSummary {
    param([double[]]$Values)
    [pscustomobject]@{
        samples = $Values
        p50 = Get-Percentile -Values $Values -Percentile 0.50
        p95 = Get-Percentile -Values $Values -Percentile 0.95
        max = [math]::Round(($Values | Measure-Object -Maximum).Maximum, 2)
    }
}

try {
    $coldStarts = @()
    for ($iteration = 1; $iteration -le $Iterations; $iteration++) {
        $dataDirectory = New-DataDirectory -Label "cold-$iteration"
        $env:FORJA_DATA_DIR = $dataDirectory
        $env:FORJA_DAEMON_PATH = $forjadPath
        $stopwatch = [System.Diagnostics.Stopwatch]::StartNew()
        $ui = Start-Process -FilePath $forjaPath -PassThru
        $uiProcesses += $ui
        $milliseconds = Wait-WindowOnline -Process $ui -Stopwatch $stopwatch
        $coldStarts += $milliseconds
        $daemonPid = Get-DaemonPid -DataDirectory $dataDirectory
        $daemonPids += $daemonPid
        Close-Ui -Process $ui
        Stop-Daemon -ProcessId $daemonPid
        Remove-Item -LiteralPath $dataDirectory -Recurse -Force
        $tempDirectories = @($tempDirectories | Where-Object { $_ -ne $dataDirectory })
    }

    $finalData = New-DataDirectory -Label "idle"
    $env:FORJA_DATA_DIR = $finalData
    $env:FORJA_DAEMON_PATH = $forjadPath
    $finalStopwatch = [System.Diagnostics.Stopwatch]::StartNew()
    $finalUi = Start-Process -FilePath $forjaPath -PassThru
    $uiProcesses += $finalUi
    $null = Wait-WindowOnline -Process $finalUi -Stopwatch $finalStopwatch
    $daemonPid = Get-DaemonPid -DataDirectory $finalData
    $daemonPids += $daemonPid
    Start-Sleep -Seconds 2

    $daemonStartCpu = (Get-Process -Id $daemonPid).TotalProcessorTime.TotalSeconds
    $desktopStartCpu = (Get-ProcessTotals -Ids (Get-TreeIds -RootId $finalUi.Id -ExcludeId $daemonPid)).processor_seconds
    $cpuStopwatch = [System.Diagnostics.Stopwatch]::StartNew()
    $daemonPrivateSamples = @()
    $daemonWorkingSetSamples = @()
    $desktopPrivateSamples = @()
    $desktopWorkingSetSamples = @()
    $desktopProcessCounts = @()

    for ($sample = 0; $sample -lt 10; $sample++) {
        $daemonProcess = Get-Process -Id $daemonPid
        $daemonPrivateSamples += [double]$daemonProcess.PrivateMemorySize64
        $daemonWorkingSetSamples += [double]$daemonProcess.WorkingSet64
        $desktopTotals = Get-ProcessTotals -Ids (Get-TreeIds -RootId $finalUi.Id -ExcludeId $daemonPid)
        $desktopPrivateSamples += [double]$desktopTotals.private_bytes
        $desktopWorkingSetSamples += [double]$desktopTotals.working_set_bytes
        $desktopProcessCounts += $desktopTotals.process_count
        Start-Sleep -Milliseconds 500
    }

    $daemonEndCpu = (Get-Process -Id $daemonPid).TotalProcessorTime.TotalSeconds
    $desktopEndCpu = (Get-ProcessTotals -Ids (Get-TreeIds -RootId $finalUi.Id -ExcludeId $daemonPid)).processor_seconds
    $elapsedCpuSeconds = $cpuStopwatch.Elapsed.TotalSeconds
    $logicalProcessors = [int](Get-CimInstance Win32_ComputerSystem).NumberOfLogicalProcessors
    $daemonCpuPercent = (($daemonEndCpu - $daemonStartCpu) / $elapsedCpuSeconds / $logicalProcessors) * 100
    $desktopCpuPercent = (($desktopEndCpu - $desktopStartCpu) / $elapsedCpuSeconds / $logicalProcessors) * 100

    $ipcLatencies = @()
    $lastDiagnostics = $null
    for ($iteration = 0; $iteration -lt $Iterations; $iteration++) {
        $raw = & $forjadPath diagnostics
        if ($LASTEXITCODE -ne 0) {
            throw "forjad diagnostics failed with exit code $LASTEXITCODE"
        }
        $lastDiagnostics = $raw | ConvertFrom-Json
        $ipcLatencies += [double]$lastDiagnostics.ipc_latency_ms
    }

    $processor = Get-CimInstance Win32_Processor | Select-Object -First 1
    $computer = Get-CimInstance Win32_ComputerSystem
    $operatingSystem = Get-CimInstance Win32_OperatingSystem
    $webViewRoot = Join-Path ${env:ProgramFiles(x86)} "Microsoft\EdgeWebView\Application"
    $webViewVersion = Get-ChildItem $webViewRoot -Directory -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match '^\d+\.\d+\.\d+\.\d+$' } |
        Sort-Object { [version]$_.Name } -Descending |
        Select-Object -First 1 -ExpandProperty Name
    $commit = (& git -C $repoRoot rev-parse HEAD).Trim()
    $workingTreeDirty = -not [string]::IsNullOrWhiteSpace((& git -C $repoRoot status --porcelain) -join "`n")
    $rustVersion = (& rustc --version).Trim()

    $coldSummary = Get-NumberSummary -Values $coldStarts
    $ipcSummary = Get-NumberSummary -Values $ipcLatencies
    $daemonPrivateSummary = Get-NumberSummary -Values $daemonPrivateSamples
    $desktopPrivateSummary = Get-NumberSummary -Values $desktopPrivateSamples
    $daemonWorkingSetSummary = Get-NumberSummary -Values $daemonWorkingSetSamples
    $desktopWorkingSetSummary = Get-NumberSummary -Values $desktopWorkingSetSamples
    $daemonBudget = 30MB
    $desktopBudget = 250MB

    $report = [ordered]@{
        schema_version = 1
        generated_at = [DateTime]::UtcNow.ToString("o")
        result = "passed"
        build = [ordered]@{
            profile = "release"
            commit = $commit
            working_tree_dirty = $workingTreeDirty
            rust = $rustVersion
            forja_exe = $forjaPath
            forjad_exe = $forjadPath
        }
        hardware = [ordered]@{
            processor = $processor.Name
            logical_processors = $logicalProcessors
            memory_bytes = [uint64]$computer.TotalPhysicalMemory
            os = "$($operatingSystem.Caption) $($operatingSystem.Version) build $($operatingSystem.BuildNumber)"
            webview2 = $webViewVersion
        }
        methodology = [ordered]@{
            cold_start = "Start-Process to native window title Online after the first diagnostics render; new data directory and daemon per iteration; WebView OS cache remains warm."
            ipc = "Internal elapsed time in forjad diagnostics: named-pipe connect, authenticated handshake, GetDiagnostics and one-event Replay. CLI process startup is excluded."
            memory = "PrivateMemorySize64 (private commit) and WorkingSet64 from Get-Process; 10 samples over at least 5 seconds after 2 seconds idle warmup. Desktop tree excludes forjad and includes associated WebView2 descendants."
            cpu = "TotalProcessorTime delta divided by wall time and logical processor count during memory sampling. UI additionally reports daemon CPU since startup through GetProcessTimes."
            percentile = "Nearest-rank p50/p95 over the raw samples included in this report."
        }
        cold_start_ms = $coldSummary
        ipc_latency_ms = $ipcSummary
        daemon_idle = [ordered]@{
            private_bytes = $daemonPrivateSummary
            working_set_bytes = $daemonWorkingSetSummary
            cpu_percent = [math]::Round($daemonCpuPercent, 4)
        }
        desktop_tree_idle = [ordered]@{
            private_bytes = $desktopPrivateSummary
            working_set_bytes = $desktopWorkingSetSummary
            cpu_percent = [math]::Round($desktopCpuPercent, 4)
            process_count_samples = $desktopProcessCounts
            combined_with_daemon_max_private_bytes = [uint64]($desktopPrivateSummary.max + $daemonPrivateSummary.max)
        }
        daemon_diagnostics_sample = $lastDiagnostics
        budgets = [ordered]@{
            daemon_max_private_bytes = $daemonBudget
            desktop_tree_max_private_bytes = $desktopBudget
            cold_start_p95_max_ms = 2000
            ipc_p95_max_ms = 500
            daemon_private_within_budget = ($daemonPrivateSummary.max -le $daemonBudget)
            desktop_private_within_budget = ($desktopPrivateSummary.max -le $desktopBudget)
            cold_start_within_budget = ($coldSummary.p95 -lt 2000)
            ipc_within_budget = ($ipcSummary.p95 -lt 500)
        }
        limitations = @(
            "Single Windows machine; results are observations, not universal guarantees.",
            "WebView2 and operating-system caches are warm between process-cold iterations.",
            "No agents, builds or user workloads exist in Genesis; only idle daemon and diagnostics UI are measured.",
            "CPU idle is an interval average and can hide short spikes. Working set and private commit are reported separately."
        )
    }

    $outputDirectory = Split-Path -Parent $OutputPath
    New-Item -ItemType Directory -Path $outputDirectory -Force | Out-Null
    $report | ConvertTo-Json -Depth 10 | Set-Content -Path $OutputPath -Encoding UTF8

    [pscustomobject]@{
        result = "passed"
        output = (Resolve-Path $OutputPath).Path
        iterations = $Iterations
        cold_start_p50_ms = $coldSummary.p50
        cold_start_p95_ms = $coldSummary.p95
        ipc_p50_ms = $ipcSummary.p50
        ipc_p95_ms = $ipcSummary.p95
        daemon_max_private_mib = [math]::Round($daemonPrivateSummary.max / 1MB, 2)
        desktop_max_private_mib = [math]::Round($desktopPrivateSummary.max / 1MB, 2)
        daemon_cpu_percent = [math]::Round($daemonCpuPercent, 4)
        desktop_cpu_percent = [math]::Round($desktopCpuPercent, 4)
    } | ConvertTo-Json
}
finally {
    foreach ($process in $uiProcesses) {
        Close-Ui -Process $process
    }
    foreach ($processId in ($daemonPids | Select-Object -Unique)) {
        $process = Get-Process -Id $processId -ErrorAction SilentlyContinue
        if ($null -ne $process -and $process.Path -eq $forjadPath) {
            Stop-Process -Id $processId -Force -ErrorAction SilentlyContinue
        }
    }
    foreach ($directory in $tempDirectories) {
        Remove-Item -LiteralPath $directory -Recurse -Force -ErrorAction SilentlyContinue
    }
}
