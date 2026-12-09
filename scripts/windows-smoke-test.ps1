<#
.SYNOPSIS
End-to-end Windows smoke test verifying desktop launch-check, desktop-driven
`daemon start/status/stop` (supervise path), standalone daemon Named Pipe
start/status/stop, side-by-side isolated profiles, and release artifacts.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$ArtifactsDir,
    [string]$ProductName = "River Pilot",
    [string]$ArtifactPrefix = "River-Pilot",
    [string]$DesktopExeName = "river-pilot.exe",
    [string]$DaemonExeName = "river-pilot-daemon.exe",
    [string]$InstallerExeName = "river-pilot-installer.exe"
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$artifactsPath = (Resolve-Path -LiteralPath $ArtifactsDir).Path
$setupExe = Join-Path $artifactsPath "$ArtifactPrefix-windows-x86_64-setup.exe"
$msi = Join-Path $artifactsPath "$ArtifactPrefix-windows-x86_64.msi"
$zip = Join-Path $artifactsPath "$ArtifactPrefix-windows-x86_64.zip"
$tarGz = Join-Path $artifactsPath "$ArtifactPrefix-windows-x86_64.tar.gz"

foreach ($required in @($setupExe, $msi, $zip, $tarGz)) {
    if (-not (Test-Path -LiteralPath $required)) {
        throw "Missing expected Windows release artifact: $required"
    }
    if ((Get-Item -LiteralPath $required).Length -eq 0) {
        throw "Windows release artifact is empty: $required"
    }
}

$scratch = Join-Path ([System.IO.Path]::GetTempPath()) ("river-pilot-win-smoke-{0}" -f ([guid]::NewGuid().ToString("N")))
New-Item -ItemType Directory -Force -Path $scratch | Out-Null

$homeA = Join-Path $scratch "profile-a"
$homeB = Join-Path $scratch "profile-b"
$homeDesktop = Join-Path $scratch "profile-desktop"
$extractDir = Join-Path $scratch "extracted"

function Quote-Win32Arg {
    param([string]$Value)
    if ($Value.Length -gt 0 -and $Value -notmatch '[\s"]') {
        return $Value
    }
    $sb = New-Object System.Text.StringBuilder
    [void]$sb.Append('"')
    $bs = 0
    foreach ($ch in $Value.ToCharArray()) {
        if ($ch -eq '\') {
            $bs++
        }
        elseif ($ch -eq '"') {
            [void]$sb.Append('\', $bs * 2 + 1)
            [void]$sb.Append('"')
            $bs = 0
        }
        else {
            if ($bs -gt 0) {
                [void]$sb.Append('\', $bs)
                $bs = 0
            }
            [void]$sb.Append($ch)
        }
    }
    if ($bs -gt 0) {
        [void]$sb.Append('\', $bs * 2)
    }
    [void]$sb.Append('"')
    return $sb.ToString()
}

function Get-JsonProp {
    param(
        [object]$Object,
        [string]$Name
    )
    if ($null -eq $Object) { return $null }
    $prop = $Object.PSObject.Properties[$Name]
    if ($null -eq $prop) { return $null }
    return $prop.Value
}

function Invoke-WithProfile {
    param(
        [string]$ProfileHome,
        [string]$Exe,
        [string[]]$Arguments
    )
    # Capture stdout and stderr separately via System.Diagnostics.Process so
    # tracing INFO lines written to stderr never contaminate JSON on stdout or
    # raise terminating NativeCommandError under Windows PowerShell 5.1.
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $Exe
    $psi.Arguments = (($Arguments | ForEach-Object { Quote-Win32Arg $_ }) -join ' ')
    $psi.UseShellExecute = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.StandardOutputEncoding = [System.Text.Encoding]::UTF8
    $psi.StandardErrorEncoding = [System.Text.Encoding]::UTF8
    $psi.EnvironmentVariables["RIVER_PILOT_HOME"] = $ProfileHome

    $proc = New-Object System.Diagnostics.Process
    $proc.StartInfo = $psi
    [void]$proc.Start()
    $stdoutTask = $proc.StandardOutput.ReadToEndAsync()
    $stderrTask = $proc.StandardError.ReadToEndAsync()
    $proc.WaitForExit()
    $stdout = $stdoutTask.GetAwaiter().GetResult().Trim()
    $stderr = $stderrTask.GetAwaiter().GetResult().Trim()
    $code = $proc.ExitCode
    $proc.Dispose()
    return @{
        ExitCode = $code
        Stdout   = $stdout
        Stderr   = $stderr
        Summary  = "exit=$code stdout=[$stdout] stderr=[$stderr]"
    }
}

$desktopExe = $null
$daemonExe = $null
try {
    Write-Host "1. Extracting portable bundle $zip..."
    Expand-Archive -LiteralPath $zip -DestinationPath $extractDir -Force
    $bundleDir = Join-Path $extractDir $ProductName
    $desktopExe = Join-Path $bundleDir $DesktopExeName
    $daemonExe = Join-Path $bundleDir $DaemonExeName
    $installerExe = Join-Path $bundleDir $InstallerExeName
    $bundleJsonPath = Join-Path $bundleDir "bundle.json"

    foreach ($file in @($desktopExe, $daemonExe, $installerExe, (Join-Path $bundleDir "THIRD-PARTY-NOTICES.txt"), $bundleJsonPath)) {
        if (-not (Test-Path -LiteralPath $file)) {
            throw "Missing file inside Windows portable bundle: $file"
        }
    }

    # Verify bundle.json has no UTF-8 BOM and carries RiverPilotBuildID + RiverPilotVersion.
    $bundleBytes = [System.IO.File]::ReadAllBytes($bundleJsonPath)
    if ($bundleBytes.Length -ge 3 -and $bundleBytes[0] -eq 0xEF -and $bundleBytes[1] -eq 0xBB -and $bundleBytes[2] -eq 0xBF) {
        throw "bundle.json unexpectedly begins with a UTF-8 BOM"
    }
    $bundleMeta = ([System.Text.Encoding]::UTF8.GetString($bundleBytes)) | ConvertFrom-Json
    if ([string]::IsNullOrWhiteSpace((Get-JsonProp $bundleMeta "RiverPilotBuildID")) -or
        [string]::IsNullOrWhiteSpace((Get-JsonProp $bundleMeta "RiverPilotVersion")) -or
        ([string](Get-JsonProp $bundleMeta "RiverPilotBuildTimestamp") -notmatch '^[1-9]\d*$')) {
        throw "bundle.json missing RiverPilotBuildID, RiverPilotVersion, or valid RiverPilotBuildTimestamp: $([System.Text.Encoding]::UTF8.GetString($bundleBytes))"
    }

    Write-Host "1b. Verifying updater archive $tarGz matches installer bundle layout contract..."
    $tarExtractDir = Join-Path $scratch "extracted-updater"
    New-Item -ItemType Directory -Force -Path $tarExtractDir | Out-Null
    $sysTar = Join-Path $env:SystemRoot "System32\tar.exe"
    if (-not (Test-Path -LiteralPath $sysTar)) {
        throw "Windows built-in tar.exe not found at $sysTar"
    }
    & $sysTar -xzf $tarGz -C $tarExtractDir
    if ($LASTEXITCODE -ne 0) {
        throw "Extracting updater archive $tarGz failed with exit code $LASTEXITCODE"
    }
    $tarBundleDir = Join-Path $tarExtractDir $ProductName
    foreach ($file in @(
        (Join-Path $tarBundleDir $DesktopExeName),
        (Join-Path $tarBundleDir $DaemonExeName),
        (Join-Path $tarBundleDir $InstallerExeName),
        (Join-Path $tarBundleDir "THIRD-PARTY-NOTICES.txt"),
        (Join-Path $tarBundleDir "bundle.json")
    )) {
        if (-not (Test-Path -LiteralPath $file)) {
            throw "Updater archive $tarGz missing required installed-layout entry: $file"
        }
    }
    $tarBundleMeta = ([System.Text.Encoding]::UTF8.GetString([System.IO.File]::ReadAllBytes((Join-Path $tarBundleDir "bundle.json")))) | ConvertFrom-Json
    if ((Get-JsonProp $tarBundleMeta "CFBundleName") -ne $ProductName -or
        (Get-JsonProp $tarBundleMeta "RiverPilotBuildID") -ne (Get-JsonProp $bundleMeta "RiverPilotBuildID") -or
        (Get-JsonProp $tarBundleMeta "RiverPilotBuildTimestamp") -ne (Get-JsonProp $bundleMeta "RiverPilotBuildTimestamp")) {
        throw "Updater archive bundle.json metadata mismatch"
    }

    Write-Host "2. Verifying desktop --river-pilot-launch-check..."
    $check = Invoke-WithProfile -ProfileHome $homeA -Exe $desktopExe -Arguments @("--river-pilot-launch-check")
    if ($check.ExitCode -ne 0) {
        throw "desktop --river-pilot-launch-check failed: $($check.Summary)"
    }

    Write-Host "3. Verifying desktop-driven 'river-pilot.exe daemon start/status/stop' (supervise path)..."
    $dStart = Invoke-WithProfile -ProfileHome $homeDesktop -Exe $desktopExe -Arguments @("daemon", "start")
    if ($dStart.ExitCode -ne 0) { throw "desktop daemon start failed: $($dStart.Summary)" }
    $dStartJson = $dStart.Stdout | ConvertFrom-Json
    if (-not (Get-JsonProp $dStartJson "running")) { throw "desktop daemon not running after start: $($dStart.Summary)" }

    $dStatusRes = Invoke-WithProfile -ProfileHome $homeDesktop -Exe $desktopExe -Arguments @("daemon", "status")
    if ($dStatusRes.ExitCode -ne 0) { throw "desktop daemon status failed: $($dStatusRes.Summary)" }
    $dStatus = $dStatusRes.Stdout | ConvertFrom-Json
    if (-not (Get-JsonProp $dStatus "running") -or -not (Get-JsonProp $dStatus "pid")) {
        throw "desktop daemon status missing running/pid: $($dStatusRes.Summary)"
    }

    $dStop = Invoke-WithProfile -ProfileHome $homeDesktop -Exe $desktopExe -Arguments @("daemon", "stop")
    if ($dStop.ExitCode -ne 0) { throw "desktop daemon stop failed: $($dStop.Summary)" }

    $dAfterRes = Invoke-WithProfile -ProfileHome $homeDesktop -Exe $desktopExe -Arguments @("daemon", "status")
    if ($dAfterRes.ExitCode -ne 0) { throw "desktop daemon post-stop status failed: $($dAfterRes.Summary)" }
    $dAfter = $dAfterRes.Stdout | ConvertFrom-Json
    if (Get-JsonProp $dAfter "running") { throw "desktop daemon still running after stop: $($dAfterRes.Summary)" }

    Write-Host "4. Verifying standalone daemon dirs & version..."
    $ver = Invoke-WithProfile -ProfileHome $homeA -Exe $daemonExe -Arguments @("--version")
    if ($ver.ExitCode -ne 0) { throw "daemon --version failed: $($ver.Summary)" }
    $dirsA = Invoke-WithProfile -ProfileHome $homeA -Exe $daemonExe -Arguments @("dirs")
    if ($dirsA.ExitCode -ne 0) { throw "daemon dirs failed: $($dirsA.Summary)" }
    $dirsJson = $dirsA.Stdout | ConvertFrom-Json
    if (-not (Get-JsonProp $dirsJson "root") -or -not (Get-JsonProp $dirsJson "socket")) {
        throw "daemon dirs JSON incomplete: $($dirsA.Summary)"
    }

    Write-Host "5. Starting side-by-side isolated daemons A and B over Windows Named Pipes..."
    $startA = Invoke-WithProfile -ProfileHome $homeA -Exe $daemonExe -Arguments @("start")
    if ($startA.ExitCode -ne 0) { throw "daemon A start failed: $($startA.Summary)" }
    $startAJson = $startA.Stdout | ConvertFrom-Json
    if (-not (Get-JsonProp $startAJson "running")) { throw "daemon A not running: $($startA.Summary)" }
    $statusARes = Invoke-WithProfile -ProfileHome $homeA -Exe $daemonExe -Arguments @("status")
    if ($statusARes.ExitCode -ne 0) { throw "daemon A status failed: $($statusARes.Summary)" }
    $statusA = $statusARes.Stdout | ConvertFrom-Json
    $pidA = Get-JsonProp $statusA "pid"
    if (-not (Get-JsonProp $statusA "running") -or -not $pidA) {
        throw "daemon A status missing running/pid: $($statusARes.Summary)"
    }

    $startB = Invoke-WithProfile -ProfileHome $homeB -Exe $daemonExe -Arguments @("start")
    if ($startB.ExitCode -ne 0) { throw "daemon B start failed: $($startB.Summary)" }
    $startBJson = $startB.Stdout | ConvertFrom-Json
    if (-not (Get-JsonProp $startBJson "running")) { throw "daemon B not running: $($startB.Summary)" }
    $statusBRes = Invoke-WithProfile -ProfileHome $homeB -Exe $daemonExe -Arguments @("status")
    if ($statusBRes.ExitCode -ne 0) { throw "daemon B status failed: $($statusBRes.Summary)" }
    $statusB = $statusBRes.Stdout | ConvertFrom-Json
    $pidB = Get-JsonProp $statusB "pid"
    if (-not (Get-JsonProp $statusB "running") -or -not $pidB) {
        throw "daemon B status missing running/pid: $($statusBRes.Summary)"
    }

    if ($pidA -eq $pidB) {
        throw "Side-by-side isolation broken: daemon A and daemon B share pid $pidA"
    }
    Write-Host "   Daemon A running (pid $pidA), Daemon B running (pid $pidB)."

    Write-Host "6. Stopping daemon A gracefully via Win32 Stop Event and verifying daemon B stays up..."
    $stopA = Invoke-WithProfile -ProfileHome $homeA -Exe $daemonExe -Arguments @("stop")
    if ($stopA.ExitCode -ne 0) { throw "daemon A stop failed: $($stopA.Summary)" }

    $afterARes = Invoke-WithProfile -ProfileHome $homeA -Exe $daemonExe -Arguments @("status")
    if ($afterARes.ExitCode -ne 0) { throw "daemon A post-stop status failed: $($afterARes.Summary)" }
    $afterA = $afterARes.Stdout | ConvertFrom-Json
    if (Get-JsonProp $afterA "running") { throw "daemon A still running after stop: $($afterARes.Summary)" }

    $afterBRes = Invoke-WithProfile -ProfileHome $homeB -Exe $daemonExe -Arguments @("status")
    if ($afterBRes.ExitCode -ne 0) { throw "daemon B status check failed: $($afterBRes.Summary)" }
    $afterB = $afterBRes.Stdout | ConvertFrom-Json
    if (-not (Get-JsonProp $afterB "running") -or (Get-JsonProp $afterB "pid") -ne $pidB) {
        throw "daemon B was disturbed when daemon A stopped: $($afterBRes.Summary)"
    }

    Write-Host "7. Stopping daemon B gracefully..."
    $stopB = Invoke-WithProfile -ProfileHome $homeB -Exe $daemonExe -Arguments @("stop")
    if ($stopB.ExitCode -ne 0) { throw "daemon B stop failed: $($stopB.Summary)" }
    $finalBRes = Invoke-WithProfile -ProfileHome $homeB -Exe $daemonExe -Arguments @("status")
    if ($finalBRes.ExitCode -ne 0) { throw "daemon B post-stop status failed: $($finalBRes.Summary)" }
    $finalB = $finalBRes.Stdout | ConvertFrom-Json
    if (Get-JsonProp $finalB "running") { throw "daemon B still running after stop: $($finalBRes.Summary)" }

    Write-Host "Windows smoke test PASSED!"
}
finally {
    if ($null -ne $desktopExe -and (Test-Path -LiteralPath $desktopExe)) {
        try { $null = Invoke-WithProfile -ProfileHome $homeDesktop -Exe $desktopExe -Arguments @("daemon", "stop") } catch {}
    }
    if ($null -ne $daemonExe -and (Test-Path -LiteralPath $daemonExe)) {
        try { $null = Invoke-WithProfile -ProfileHome $homeA -Exe $daemonExe -Arguments @("stop") } catch {}
        try { $null = Invoke-WithProfile -ProfileHome $homeB -Exe $daemonExe -Arguments @("stop") } catch {}
    }
    if (Test-Path -LiteralPath $scratch) {
        Remove-Item -LiteralPath $scratch -Recurse -Force -ErrorAction SilentlyContinue
    }
}
