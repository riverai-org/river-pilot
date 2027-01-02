<#
.SYNOPSIS
Packages compiled River Pilot Windows programs into the NSIS .exe and WiX .msi
installers, the portable .zip and the updater .tar.gz.

.DESCRIPTION
Compiles nothing, so the release job that may sign runs no Cargo or npm build
script. The payload is what `build-windows-app.ps1 -PayloadOutDir` leaves: the
three programs, THIRD-PARTY-NOTICES.txt, bundle.json and packaging.json.

With -Sign, it signs each program before packing it, and both installers after
(sign-windows-artifacts.ps1). Without, everything stays unsigned.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$PayloadDir,
    [Parameter(Mandatory = $true)]
    [string]$OutDir,
    [switch]$Sign,
    [string]$ProductName = "River Pilot",
    [string]$ArtifactPrefix = "River-Pilot",
    [string]$ExeName = "river-pilot.exe",
    [string]$DaemonBinName = "river-pilot-daemon",
    [string]$InstallerBinName = "river-pilot-installer",
    [string]$TauriDirRel = "apps\desktop\src-tauri",
    [string]$CargoManifestRel = "Cargo.toml",
    [string]$IconPrefix = "icons"
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

. (Join-Path $PSScriptRoot "windows-tauri-config.ps1")

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$payload = (Resolve-Path -LiteralPath $PayloadDir).Path
$outPath = if ([System.IO.Path]::IsPathRooted($OutDir)) { $OutDir } else { Join-Path $repoRoot $OutDir }
$tauriDir = Join-Path $repoRoot $TauriDirRel
$companions = @("$DaemonBinName.exe", "$InstallerBinName.exe")

foreach ($name in @($ExeName, "THIRD-PARTY-NOTICES.txt", "bundle.json", "packaging.json") + $companions) {
    if (-not (Test-Path -LiteralPath (Join-Path $payload $name) -PathType Leaf)) {
        throw "Windows payload $payload is missing $name"
    }
}
$version = (Get-Content -Raw -LiteralPath (Join-Path $payload "bundle.json") | ConvertFrom-Json).RiverPilotVersion
$wixVersion = (Get-Content -Raw -LiteralPath (Join-Path $payload "packaging.json") | ConvertFrom-Json).wix_version

$signScript = Join-Path $PSScriptRoot "sign-windows-artifacts.ps1"

$cargoMetaJson = & cargo metadata --manifest-path (Join-Path $repoRoot $CargoManifestRel) --no-deps --format-version 1
if ($LASTEXITCODE -ne 0) { throw "cargo metadata failed for $CargoManifestRel" }
$releaseDir = Join-Path (($cargoMetaJson -join "`n") | ConvertFrom-Json).target_directory "release"
New-Item -ItemType Directory -Force -Path $releaseDir, $outPath | Out-Null

# Stage on the drive Tauri works on: its bundlers cannot cross the `C:\` temp
# and `D:\` workspace of GitHub's Windows runners.
$stageDir = Join-Path $releaseDir ("river-pilot-win-package-{0}" -f ([guid]::NewGuid().ToString("N")))
$portableRoot = Join-Path $stageDir "portable"
$portableBundle = Join-Path $portableRoot $ProductName
New-Item -ItemType Directory -Force -Path $portableBundle | Out-Null

try {
    # The installable bundle directory `crates/installer/src/bundle.rs` reads,
    # and the source of both installers' resources.
    foreach ($name in @($ExeName, "THIRD-PARTY-NOTICES.txt", "bundle.json") + $companions) {
        Copy-Item -LiteralPath (Join-Path $payload $name) -Destination $portableBundle
    }
    $iconDir = (Resolve-Path -LiteralPath (Join-Path $tauriDir $IconPrefix)).Path
    $appIcon = Join-Path $iconDir "icon.ico"
    # Pictures and words from scripts/windows-installer (render.sh, hooks.nsh).
    $artDir = Join-Path $PSScriptRoot "windows-installer"
    # WiX takes a bitmap here; the repository holds the smaller PNG.
    $msiDialog = Join-Path $stageDir "msi-dialog.bmp"
    Add-Type -AssemblyName System.Drawing
    $picture = [System.Drawing.Image]::FromFile((Join-Path $artDir "msi-dialog.png"))
    try { $picture.Save($msiDialog, [System.Drawing.Imaging.ImageFormat]::Bmp) }
    finally { $picture.Dispose() }
    $windowsBundle = [ordered]@{
        wix  = [ordered]@{
            version         = $wixVersion
            bannerPath      = (Join-Path $artDir "msi-banner.bmp")
            dialogImagePath = $msiDialog
        }
        nsis = [ordered]@{
            installerIcon   = $appIcon
            uninstallerIcon = $appIcon
            headerImage     = (Join-Path $artDir "header.bmp")
            sidebarImage    = (Join-Path $artDir "sidebar.bmp")
            installerHooks  = (Join-Path $artDir "hooks.nsh")
        }
    }
    if ($Sign) {
        & $signScript -Paths @((@($ExeName) + $companions) | ForEach-Object { Join-Path $portableBundle $_ })
        # Tauri signs what only it makes: the desktop program it marks for each
        # installer, the installers' plugins, the uninstaller and the installers.
        $windowsBundle["signCommand"] = [ordered]@{
            cmd  = (Get-Process -Id $PID).Path
            args = @("-NoProfile", "-ExecutionPolicy", "Bypass", "-File", $signScript, "-Paths", "%1")
        }
    }

    # Tauri bundles the program at Cargo's own output path.
    $cargoExe = Join-Path $releaseDir $ExeName
    Copy-Item -LiteralPath (Join-Path $payload $ExeName) -Destination $cargoExe -Force

    $nsisDir = Join-Path $releaseDir "bundle\nsis"
    $msiDir = Join-Path $releaseDir "bundle\msi"
    foreach ($dir in @($nsisDir, $msiDir)) {
        if (Test-Path -LiteralPath $dir) { Remove-Item -LiteralPath $dir -Recurse -Force }
    }

    $overrideConfig = Join-Path $stageDir "tauri.windows.package.json"
    Write-WindowsTauriConfig -Path $overrideConfig -Version $version `
        -IconDir $iconDir `
        -ResourcesDir $portableBundle -CompanionExeNames $companions -Windows $windowsBundle
    $tauriCli = Join-Path $repoRoot "apps\desktop\node_modules\.bin\tauri.cmd"
    if (-not (Test-Path -LiteralPath $tauriCli)) {
        throw "Tauri CLI not found at $tauriCli; run pnpm install in apps/desktop first"
    }
    Push-Location $tauriDir
    try {
        & $tauriCli bundle --bundles "nsis,msi" --config $overrideConfig
        if ($LASTEXITCODE -ne 0) { throw "tauri bundle --bundles nsis,msi failed" }
    }
    finally {
        Pop-Location
    }

    $setups = @(Get-ChildItem -Path $nsisDir -Filter "*-setup.exe")
    $msis = @(Get-ChildItem -Path $msiDir -Filter "*.msi")
    if ($setups.Count -ne 1) { throw "Expected one NSIS installer in $nsisDir, found $($setups.Count)" }
    if ($msis.Count -ne 1) { throw "Expected one MSI installer in $msiDir, found $($msis.Count)" }
    Copy-Item -LiteralPath $setups[0].FullName -Destination (Join-Path $outPath "$ArtifactPrefix-windows-x86_64-setup.exe") -Force
    Copy-Item -LiteralPath $msis[0].FullName -Destination (Join-Path $outPath "$ArtifactPrefix-windows-x86_64.msi") -Force

    $outZip = Join-Path $outPath "$ArtifactPrefix-windows-x86_64.zip"
    $outTarGz = Join-Path $outPath "$ArtifactPrefix-windows-x86_64.tar.gz"
    foreach ($stale in @($outZip, $outTarGz)) {
        if (Test-Path -LiteralPath $stale) { Remove-Item -LiteralPath $stale -Force }
    }
    Compress-Archive -LiteralPath $portableBundle -DestinationPath $outZip -CompressionLevel Optimal
    # Use Windows' built-in bsdtar (System32\tar.exe) so drive letters (`D:\...`)
    # are never misinterpreted as remote hosts by Git for Windows' GNU tar.
    $sysTar = Join-Path $env:SystemRoot "System32\tar.exe"
    if (-not (Test-Path -LiteralPath $sysTar)) {
        throw "Windows built-in tar.exe not found at $sysTar"
    }
    & $sysTar -czf $outTarGz -C $portableRoot $ProductName
    if ($LASTEXITCODE -ne 0) { throw "creating $outTarGz failed" }

    Write-Host "Packaged $ProductName $version ($(if ($Sign) { 'signed' } else { 'unsigned' })) in ${outPath}:"
    Get-ChildItem -LiteralPath $outPath | Format-Table Name, Length -AutoSize
}
finally {
    if (Test-Path -LiteralPath $stageDir) {
        Remove-Item -LiteralPath $stageDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
