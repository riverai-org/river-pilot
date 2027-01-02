<#
.SYNOPSIS
Builds Windows x86_64 River Pilot desktop installers (NSIS .exe, WiX .msi),
portable bundle (.zip), and updater archive (.tar.gz).
#>
[CmdletBinding()]
param(
    [string]$OutDir = "release-windows",
    [ValidateSet("release", "main")]
    [string]$Channel = $(if ($env:RIVER_PILOT_CHANNEL) { $env:RIVER_PILOT_CHANNEL } else { "release" }),
    [string]$ProductName = "River Pilot",
    [string]$ArtifactPrefix = "River-Pilot",
    [string]$BundleId = "ai.river.pilot",
    [string]$ExeName = "river-pilot.exe",
    [string]$DaemonBinName = "river-pilot-daemon",
    [string]$InstallerBinName = "river-pilot-installer",
    [string]$TauriDirRel = "apps\desktop\src-tauri",
    [string]$CargoManifestRel = "Cargo.toml",
    [string]$CargoTargetDirRel = "target",
    [string]$IconPrefix = "icons",
    [string]$FrontendExtensionRel = "",
    [string]$FrontendOutDir = "",
    # Also leaves the compiled programs here, for package-windows-app.ps1 to sign
    # and package in another job.
    [string]$PayloadOutDir = "",
    [switch]$SkipFrontendBuild
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

. (Join-Path $PSScriptRoot "windows-tauri-config.ps1")

$utf8NoBom = New-Object System.Text.UTF8Encoding($false)
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
Push-Location $repoRoot

function Write-Utf8NoBom {
    param(
        [string]$Path,
        [string]$Content
    )
    [System.IO.File]::WriteAllText($Path, $Content, $utf8NoBom)
}

try {
    $daemonExeName = "$DaemonBinName.exe"
    $installerExeName = "$InstallerBinName.exe"
    $tauriDir = Join-Path $repoRoot $TauriDirRel
    $cargoManifest = Join-Path $repoRoot $CargoManifestRel
    $cargoMetaJson = & cargo metadata --manifest-path $cargoManifest --no-deps --format-version 1
    if ($LASTEXITCODE -ne 0) { throw "cargo metadata failed for $cargoManifest" }
    $cargoMeta = ($cargoMetaJson -join "`n") | ConvertFrom-Json
    $cargoTargetDir = if (-not [string]::IsNullOrWhiteSpace($cargoMeta.target_directory)) {
        $cargoMeta.target_directory
    }
    else {
        Join-Path $repoRoot $CargoTargetDirRel
    }

    $python = Get-Command python -ErrorAction SilentlyContinue
    if ($null -eq $python) { $python = Get-Command python3 -ErrorAction SilentlyContinue }
    if ($null -eq $python) { throw "python is required for Windows release builds (build metadata and third-party notices)" }

    # Resolve build metadata from env or scripts/build-metadata.py.
    $buildTimestamp = $env:RIVER_PILOT_BUILD_TIMESTAMP
    if ([string]::IsNullOrWhiteSpace($env:RIVER_PILOT_BUILD_ID) -or
        [string]::IsNullOrWhiteSpace($env:RIVER_PILOT_VERSION) -or
        [string]::IsNullOrWhiteSpace($env:RIVER_PILOT_BUNDLE_VERSION) -or
        [string]::IsNullOrWhiteSpace($env:RIVER_PILOT_COMMIT_SHA)) {
        $metaJson = & $python.Source (Join-Path $repoRoot "scripts\build-metadata.py") --repo $repoRoot --channel $Channel
        if ($LASTEXITCODE -ne 0) { throw "scripts/build-metadata.py failed" }
        $meta = $metaJson | ConvertFrom-Json
        $buildId = $meta.build_id
        $version = $meta.version
        $bundleVersion = $meta.bundle_version
        $commitSha = $meta.commit_sha
        if ([string]::IsNullOrWhiteSpace($buildTimestamp) -and $null -ne $meta.PSObject.Properties["build_timestamp"]) {
            $buildTimestamp = [string]$meta.build_timestamp
        }
    }
    else {
        $buildId = $env:RIVER_PILOT_BUILD_ID
        $version = $env:RIVER_PILOT_VERSION
        $bundleVersion = $env:RIVER_PILOT_BUNDLE_VERSION
        $commitSha = $env:RIVER_PILOT_COMMIT_SHA
        $expectedVersion = if ($Channel -eq "main") { "0.0.0+$buildId.main" } else { "0.0.0+$buildId" }
        if ($version -ne $expectedVersion) {
            throw "RIVER_PILOT_VERSION ($version) does not match channel '$Channel' and build_id '$buildId' (expected $expectedVersion)"
        }
    }

    # MSI ProductVersion requires major<=255, minor<=255, patch<=65535.
    # Derive deterministic YY.MM.<minute-of-month> (max patch = 30*1440+1439 = 44639 <= 65535)
    # while keeping Tauri's top-level `version` as `0.0.0+<build_id>` so the app
    # recognizes itself as a signed release (no dev Debug menu; updater enabled).
    $prevEap = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        $commitUnix = ((& git -C $repoRoot log -1 --format=%ct HEAD 2>$null) | Out-String).Trim()
        $gitExit = $LASTEXITCODE
    }
    finally {
        $ErrorActionPreference = $prevEap
    }
    if ([string]::IsNullOrWhiteSpace($buildTimestamp) -and $gitExit -eq 0 -and $commitUnix -match '^[1-9]\d*$') {
        $buildTimestamp = $commitUnix
    }
    if (-not [string]::IsNullOrWhiteSpace($buildTimestamp) -and $buildTimestamp -notmatch '^[1-9]\d*$') {
        throw "Invalid RIVER_PILOT_BUILD_TIMESTAMP: $buildTimestamp"
    }
    if ($gitExit -eq 0 -and $commitUnix -match '^\d+$') {
        $dt = [DateTimeOffset]::FromUnixTimeSeconds([int64]$commitUnix).UtcDateTime
        $wixMajor = $dt.Year % 100
        $wixMinor = $dt.Month
        $wixPatch = (($dt.Day - 1) * 1440) + ($dt.Hour * 60) + $dt.Minute
        $wixVersion = "$wixMajor.$wixMinor.$wixPatch"
    }
    elseif ($buildId -match '^(\d{2})(\d{2})(\d{2})-') {
        $wixVersion = "$([int]$matches[1]).$([int]$matches[2]).$([int]$matches[3])"
    }
    else {
        $wixVersion = "0.0.1"
    }

    Write-Host "Building $ProductName for Windows x86_64 -- build $buildId ($version, WiX ProductVersion $wixVersion)"

    $outPath = if ([System.IO.Path]::IsPathRooted($OutDir)) { $OutDir } else { Join-Path $repoRoot $OutDir }
    New-Item -ItemType Directory -Force -Path $outPath | Out-Null

    if (-not $SkipFrontendBuild) {
        Push-Location (Join-Path $repoRoot "apps\desktop")
        try {
            $hasCustomFrontend = -not [string]::IsNullOrWhiteSpace($FrontendExtensionRel)
            # pnpm from PATH, or else the version package.json pins, through
            # npx: Node 25 and later ship no corepack.
            $pnpm = Get-Command pnpm -ErrorAction SilentlyContinue
            if ($null -ne $pnpm) {
                $pnpmCommand = @($pnpm.Source)
            }
            else {
                $pkgMgr = ((node -p '(require("./package.json").packageManager || "pnpm@10").replace(/\+.*/, "")') | Out-String).Trim()
                if ($LASTEXITCODE -ne 0 -or [string]::IsNullOrWhiteSpace($pkgMgr)) { throw "resolving packageManager failed" }
                $pnpmCommand = @("npx", "--yes", $pkgMgr)
            }
            $pnpmExe = $pnpmCommand[0]
            $pnpmArgs = @($pnpmCommand | Select-Object -Skip 1)
            & $pnpmExe @pnpmArgs install --frozen-lockfile
            if ($LASTEXITCODE -ne 0) { throw "pnpm install --frozen-lockfile failed" }
            if ($hasCustomFrontend) {
                $env:RIVER_PILOT_FRONTEND_EXTENSION = (Join-Path $repoRoot $FrontendExtensionRel)
                & $pnpmExe @pnpmArgs exec vite build --outDir $FrontendOutDir
            }
            else {
                & $pnpmExe @pnpmArgs run build
            }
            if ($LASTEXITCODE -ne 0) { throw "pnpm frontend build failed" }
        }
        finally {
            Remove-Item Env:RIVER_PILOT_FRONTEND_EXTENSION -ErrorAction SilentlyContinue
            Pop-Location
        }
    }

    # Stage per-invocation artifacts INSIDE $cargoTargetDir (on the same drive as
    # $tauriDir) so staged paths never cross drive letters on GitHub Actions
    # Windows runners (`C:\` temp vs `D:\` workspace).
    $stageDir = Join-Path $cargoTargetDir ("river-pilot-win-stage-{0}" -f ([guid]::NewGuid().ToString("N")))
    $resourcesDir = Join-Path $stageDir "resources"
    New-Item -ItemType Directory -Force -Path $resourcesDir | Out-Null

    $prevNoticesEnv = $env:RIVER_PILOT_THIRD_PARTY_NOTICES
    $prevRustflags = $env:RUSTFLAGS
    $prevEncodedRustflags = $env:CARGO_ENCODED_RUSTFLAGS
    try {
        # Statically link the MSVC runtime across desktop, daemon, and installer
        # release binaries (both OSS and Internal) so NSIS, MSI, portable zip,
        # and updater tar.gz builds run on clean Windows machines without a
        # preinstalled Visual C++ Redistributable.
        if (-not [string]::IsNullOrEmpty($env:CARGO_ENCODED_RUSTFLAGS)) {
            if ($env:CARGO_ENCODED_RUSTFLAGS -notmatch 'target-feature=[^\x1f]*\+crt-static') {
                $sep = [char]0x1f
                $env:CARGO_ENCODED_RUSTFLAGS = "$($env:CARGO_ENCODED_RUSTFLAGS)${sep}-C${sep}target-feature=+crt-static"
            }
        }
        elseif ([string]::IsNullOrWhiteSpace($env:RUSTFLAGS)) {
            $env:RUSTFLAGS = "-C target-feature=+crt-static"
        }
        elseif ($env:RUSTFLAGS -notmatch 'target-feature=\S*\+crt-static') {
            $env:RUSTFLAGS = "$($env:RUSTFLAGS) -C target-feature=+crt-static"
        }

        # Generate THIRD-PARTY-NOTICES.txt BEFORE cargo build so crates/installer/build.rs
        # embeds it. Keep RIVER_PILOT_THIRD_PARTY_NOTICES at a stable path inside
        # $cargoTargetDir and only update it when content changes so dual-channel
        # builds (main + release in one job) do not invalidate installer -> core ->
        # daemon -> desktop on the second channel.
        $noticesScript = Join-Path $repoRoot "scripts\third-party-notices.py"
        if (-not (Test-Path -LiteralPath $noticesScript)) {
            throw "Missing required third-party notices generator: $noticesScript"
        }
        $generatedNotices = Join-Path $stageDir "THIRD-PARTY-NOTICES.generated.txt"
        & $python.Source $noticesScript $generatedNotices
        if ($LASTEXITCODE -ne 0) { throw "scripts/third-party-notices.py failed" }
        if (-not (Test-Path -LiteralPath $generatedNotices) -or (Get-Item -LiteralPath $generatedNotices).Length -eq 0) {
            throw "scripts/third-party-notices.py produced an empty notices file"
        }
        $noticesPath = Join-Path $resourcesDir "THIRD-PARTY-NOTICES.txt"
        Copy-Item -LiteralPath $generatedNotices -Destination $noticesPath -Force
        $stableNoticesPath = Join-Path $cargoTargetDir "river-pilot-third-party-notices.txt"
        $needsNoticesWrite = $true
        $stableExists = Test-Path -LiteralPath $stableNoticesPath -PathType Leaf
        if ($stableExists) {
            $newHash = (Get-FileHash -LiteralPath $generatedNotices -Algorithm SHA256).Hash
            $oldHash = (Get-FileHash -LiteralPath $stableNoticesPath -Algorithm SHA256).Hash
            if ($newHash -eq $oldHash) { $needsNoticesWrite = $false }
        }
        if ($needsNoticesWrite) {
            $tmpNotices = Join-Path $stageDir "THIRD-PARTY-NOTICES.replace.txt"
            Copy-Item -LiteralPath $generatedNotices -Destination $tmpNotices -Force
            if ($stableExists) {
                [System.IO.File]::Replace($tmpNotices, $stableNoticesPath, [NullString]::Value, $true)
            }
            else {
                Move-Item -LiteralPath $tmpNotices -Destination $stableNoticesPath -Force
            }
        }
        $env:RIVER_PILOT_THIRD_PARTY_NOTICES = $stableNoticesPath

        # Resolve workspace package names from $cargoMeta so Cargo scopes
        # feature unification strictly to {daemon, installer, desktop} (matching
        # `tauri build` exactly) instead of unifying every member of the virtual
        # workspace. Build only the companion binaries in step 1 so we skip a
        # throwaway LTO link of the desktop binary before TAURI_CONFIG is set.
        $desktopBinName = [System.IO.Path]::GetFileNameWithoutExtension($ExeName)
        $findPkgForBin = {
            param([string]$binName)
            foreach ($pkg in $cargoMeta.packages) {
                foreach ($target in $pkg.targets) {
                    if (($target.kind -contains "bin") -and ($target.name -eq $binName)) {
                        return $pkg
                    }
                }
            }
            throw "Could not find Cargo package defining binary '$binName' in $cargoManifest"
        }
        $daemonPkgMeta = & $findPkgForBin $DaemonBinName
        $installerPkgMeta = & $findPkgForBin $InstallerBinName
        $desktopPkgMeta = & $findPkgForBin $desktopBinName
        $selectedPkgs = @($daemonPkgMeta.name, $installerPkgMeta.name, $desktopPkgMeta.name) | Select-Object -Unique
        $cargoArgs = @("build", "--manifest-path", $cargoManifest, "--release", "--locked")
        foreach ($pkgName in $selectedPkgs) {
            $cargoArgs += @("-p", $pkgName)
        }
        $cargoArgs += @("--bin", $DaemonBinName, "--bin", $InstallerBinName, "--features", "tauri/custom-protocol")
        & cargo @cargoArgs
        if ($LASTEXITCODE -ne 0) { throw "building $DaemonBinName and $InstallerBinName failed" }

        # Detect wrapper desktop crates that depend on another local path crate
        # whose build.rs also invokes `tauri_build` (reading TAURI_CONFIG).
        # Pre-compile those library dependencies in full parallel before
        # TAURI_CONFIG is set, then serialize step 2 (`-j 1`) so both build
        # scripts never race `tauri-build::copy_resources` on Windows.
        $workspaceTauriLibDeps = @()
        foreach ($dep in $desktopPkgMeta.dependencies) {
            $depKindProp = $dep.PSObject.Properties["kind"]
            if ($null -ne $depKindProp -and $depKindProp.Value -eq "dev") { continue }
            $depPathProp = $dep.PSObject.Properties["path"]
            if ($null -ne $depPathProp -and -not [string]::IsNullOrWhiteSpace([string]$depPathProp.Value)) {
                $depBuildRs = Join-Path ([string]$depPathProp.Value) "build.rs"
                if ((Test-Path -LiteralPath $depBuildRs -PathType Leaf) -and
                    (Select-String -LiteralPath $depBuildRs -Pattern "tauri_build" -Quiet)) {
                    $workspaceTauriLibDeps += $dep.name
                }
            }
        }
        $workspaceTauriLibDeps = @($workspaceTauriLibDeps | Select-Object -Unique)
        foreach ($depLibName in $workspaceTauriLibDeps) {
            cargo build --manifest-path $cargoManifest --release --locked -p $desktopPkgMeta.name -p $depLibName --lib --features tauri/custom-protocol
            if ($LASTEXITCODE -ne 0) { throw "pre-building Tauri library dependency $depLibName failed" }
        }

        $daemonExe = Join-Path $cargoTargetDir "release\$daemonExeName"
        $installerExe = Join-Path $cargoTargetDir "release\$installerExeName"
        foreach ($bin in @($daemonExe, $installerExe)) {
            if (-not (Test-Path -LiteralPath $bin)) {
                throw "Expected binary missing: $bin"
            }
        }

        $stagedDaemon = Join-Path $resourcesDir $daemonExeName
        $stagedInstaller = Join-Path $resourcesDir $installerExeName
        Copy-Item -LiteralPath $daemonExe -Destination $stagedDaemon
        Copy-Item -LiteralPath $installerExe -Destination $stagedInstaller

        # Write BOM-less bundle.json with the exact keys `crates/installer/src/bundle.rs` reads.
        $bundleJsonPath = Join-Path $resourcesDir "bundle.json"
        $bundleJsonObj = [ordered]@{
            CFBundleIdentifier         = $BundleId
            CFBundleName               = $ProductName
            CFBundleShortVersionString = "0.0.0"
            CFBundleVersion            = $bundleVersion
            RiverPilotBuildID          = $buildId
            RiverPilotVersion          = $version
            RiverPilotCapabilities     = @("bg_verify_sweep", "migration_recovery", "river_pilot_events")
            channel                    = $Channel
            commit_sha                 = $commitSha
        }
        if (-not [string]::IsNullOrWhiteSpace($buildTimestamp)) {
            $bundleJsonObj["RiverPilotBuildTimestamp"] = "$buildTimestamp"
        }
        $bundleJsonText = $bundleJsonObj | ConvertTo-Json -Depth 4
        Write-Utf8NoBom -Path $bundleJsonPath -Content $bundleJsonText

        Write-Utf8NoBom -Path (Join-Path $resourcesDir "packaging.json") -Content (@{ wix_version = $wixVersion } | ConvertTo-Json)

        # Compile the desktop with absolute resource and icon paths (on the
        # workspace drive) so wrapper desktop crates depending on `river-pilot`
        # resolve TAURI_CONFIG identically from both crates.
        $overrideConfig = Join-Path $stageDir "tauri.windows.override.json"
        Write-WindowsTauriConfig -Path $overrideConfig -Version $version `
            -IconDir (Resolve-Path -LiteralPath (Join-Path $tauriDir $IconPrefix)).Path `
            -ResourcesDir $resourcesDir -CompanionExeNames @($daemonExeName, $installerExeName)

        Push-Location $tauriDir
        try {
            $tauriCli = Join-Path $repoRoot "apps\desktop\node_modules\.bin\tauri.cmd"
            if (-not (Test-Path -LiteralPath $tauriCli)) {
                throw "Tauri CLI not found at $tauriCli; run pnpm install in apps/desktop first"
            }
            # Serialize leaf build scripts (`-j 1`) only when a wrapper desktop
            # crate depends on another workspace Tauri library crate so both
            # build.rs scripts do not race `tauri-build::copy_resources` on
            # Windows; dependencies were already pre-built in parallel above.
            $tauriArgs = @("build", "--no-bundle", "--config", $overrideConfig, "--", "--locked")
            if ($workspaceTauriLibDeps.Count -gt 0) {
                $tauriArgs += @("-j", "1")
            }
            & $tauriCli @tauriArgs
            if ($LASTEXITCODE -ne 0) { throw "tauri build failed" }
        }
        finally {
            Pop-Location
        }

        $desktopExe = Join-Path $cargoTargetDir "release\$ExeName"
        if (-not (Test-Path -LiteralPath $desktopExe)) {
            throw "Expected desktop binary missing: $desktopExe"
        }

        Copy-Item -LiteralPath $desktopExe -Destination (Join-Path $resourcesDir $ExeName)

        if (-not [string]::IsNullOrWhiteSpace($PayloadOutDir)) {
            New-Item -ItemType Directory -Force -Path $PayloadOutDir | Out-Null
            Copy-Item -Path (Join-Path $resourcesDir "*") -Destination $PayloadOutDir -Force
        }

        & (Join-Path $PSScriptRoot "package-windows-app.ps1") -PayloadDir $resourcesDir -OutDir $outPath `
            -ProductName $ProductName -ArtifactPrefix $ArtifactPrefix -ExeName $ExeName `
            -DaemonBinName $DaemonBinName -InstallerBinName $InstallerBinName `
            -TauriDirRel $TauriDirRel -CargoManifestRel $CargoManifestRel -IconPrefix $IconPrefix
    }
    finally {
        if ($null -eq $prevNoticesEnv) {
            Remove-Item Env:RIVER_PILOT_THIRD_PARTY_NOTICES -ErrorAction SilentlyContinue
        }
        else {
            $env:RIVER_PILOT_THIRD_PARTY_NOTICES = $prevNoticesEnv
        }
        if ($null -eq $prevRustflags) {
            Remove-Item Env:RUSTFLAGS -ErrorAction SilentlyContinue
        }
        else {
            $env:RUSTFLAGS = $prevRustflags
        }
        if ($null -eq $prevEncodedRustflags) {
            Remove-Item Env:CARGO_ENCODED_RUSTFLAGS -ErrorAction SilentlyContinue
        }
        else {
            $env:CARGO_ENCODED_RUSTFLAGS = $prevEncodedRustflags
        }
        if (Test-Path -LiteralPath $stageDir) {
            Remove-Item -LiteralPath $stageDir -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
}
finally {
    Pop-Location
}
