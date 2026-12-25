#requires -Version 7.4
# Run after cargo build -p peakmail. Isolate both settings and generated mail.
param([ValidateRange(1000, 1000000)][int]$Messages = 100000)
$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path "$PSScriptRoot/../target/debug/peakmail.exe").Path
$dir = (New-Item -ItemType Directory -Path (Join-Path $env:TEMP ([guid]::NewGuid()))).FullName
$log = Join-Path $dir 'scroll.log'
$native = Join-Path $dir 'native.log'
$environment = @{
    PEAKMAIL_STRESS_SCROLL = '1'
    PEAKMAIL_SCROLL_CLIP = $null
    NSH_FPS = 'hidden'
    RUST_LOG = 'warn,nsh::fps=info'
    APPDATA = $dir
    LOCALAPPDATA = $dir
    XDG_CONFIG_HOME = $dir
    XDG_DATA_HOME = $dir
}
Write-Output "Demo database, logs and CPU/memory samples in $dir"
$app = Start-Process -FilePath $exe -PassThru -WorkingDirectory $dir -Environment $environment `
    -ArgumentList '--demo', $Messages, '--db', 'demo.db' `
    -RedirectStandardOutput $log -RedirectStandardError $native
$timer = [Diagnostics.Stopwatch]::StartNew()
$lastTime = $lastCPU = 0
$phase = 'startup'
$next = @{
    loaded = 'smooth'
    smooth = 'scroll'
    scroll = 'jump'
    jump = 'redraw'
    redraw = 'cursor'
    cursor = 'select-all'
    'select-all' = 'marked'
    marked = 'marked-redraw'
    'marked-redraw' = 'sort'
    sort = 'search'
    search = 'done'
}
# A sample straddling a phase boundary belongs to the phase it started in.
$data = while (!$app.WaitForExit(200)) {
    $app.Refresh()
    if ($app.HasExited) { break }
    $elapsed = $timer.Elapsed.TotalSeconds
    $cpu = $app.TotalProcessorTime.TotalSeconds
    [pscustomobject]@{
        Phase = $phase
        Seconds = [Math]::Round($elapsed, 3)
        CPU = [Math]::Round(100 * ($cpu - $lastCPU) / ($elapsed - $lastTime) / [Environment]::ProcessorCount, 2)
        WorkingSetMiB = [Math]::Round($app.WorkingSet64 / 1MB, 1)
        PrivateMiB = [Math]::Round($app.PrivateMemorySize64 / 1MB, 1)
    }
    $lastTime = $elapsed
    $lastCPU = $cpu
    $last = Select-String -Path $log -Pattern '^scroll-stress ([\w-]+)' | Select-Object -Last 1
    if ($last -and $next.ContainsKey($last.Matches[0].Groups[1].Value)) {
        $phase = $next[$last.Matches[0].Groups[1].Value]
    }
}
$data | Export-Csv -Path (Join-Path $dir 'samples.csv')
$data | Group-Object Phase | ForEach-Object {
    $cpu = $_.Group | Measure-Object CPU -Average -Maximum
    [pscustomobject]@{
        Phase = $_.Name
        Samples = $_.Count
        MeanCpuPct = [Math]::Round($cpu.Average, 2)
        PeakCpuPct = $cpu.Maximum
        PeakWorkingSetMiB = ($_.Group | Measure-Object WorkingSetMiB -Maximum).Maximum
        PeakPrivateMiB = ($_.Group | Measure-Object PrivateMiB -Maximum).Maximum
    }
} | Format-Table
Get-Content $log
if ($app.ExitCode -ne 0 -or !(Select-String -Path $log -Pattern '^scroll-stress OK')) {
    Get-Content $native -Tail 12
    throw "Scroll test failed. See $dir"
}
