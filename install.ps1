<#
.SYNOPSIS
Installs or updates River Pilot on Windows x86_64 from verified GitHub Releases.

.DESCRIPTION
Downloads the latest River Pilot release (or -Channel main) directly over HTTPS
from GitHub (no `gh` CLI required on public releases; falls back to `GH_TOKEN`,
`GITHUB_TOKEN`, or authenticated `gh` only if anonymous HTTPS access is refused),
verifies its SHA-256 digest against SHA256SUMS and its minisign signature
against the pinned updater public key (with the installed `minisign`, or else a
pinned copy of the official one that it deletes afterwards), installs
River Pilot into %LOCALAPPDATA%\River Pilot (or extracts the portable zip),
and adds the install folder to the current user's PATH.

.EXAMPLE
irm https://raw.githubusercontent.com/riverai-org/river-pilot/main/install.ps1 | iex

.EXAMPLE
.\install.ps1 -Channel main
#>
[CmdletBinding()]
param(
    [ValidateSet("release", "main")]
    [string]$Channel = $(if ($env:RIVER_PILOT_CHANNEL) { $env:RIVER_PILOT_CHANNEL } else { "release" }),
    [ValidateSet("installer", "portable")]
    [string]$Mode = "installer",
    [string]$InstallDir = $(Join-Path $env:LOCALAPPDATA "River Pilot"),
    [switch]$NoAddToPath
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

# Ensure Windows PowerShell 5.1 negotiates TLS 1.2+ with GitHub.
try {
    $proto = [Net.ServicePointManager]::SecurityProtocol
    if ($proto -notmatch 'Tls12') {
        [Net.ServicePointManager]::SecurityProtocol = $proto -bor [Net.SecurityProtocolType]::Tls12
    }
}
catch {
    # PowerShell 7 / modern .NET manages TLS automatically.
}

$repo = "riverai-org/river-pilot"
# Pinned minisign updater public key (matches crates/installer/src/updater.pub).
$updater_key = "RWQp1UzuNaAnYeBo23T8SUzHb+ZD+Vn9psuSU1U+CT1YXr+/IBmA0hLr"
# The official minisign for Windows, used when none is installed.
$minisignUrl = "https://github.com/jedisct1/minisign/releases/download/0.12/minisign-0.12-win64.zip"
$minisignSha256 = "37b600344e20c19314b2e82813db2bfdcc408b77b876f7727889dbd46d539479"
$expectedBundleId = "ai.river.pilot"
$httpTimeoutSec = 300

if ($updater_key -like "*PLACEHOLDER*") {
    throw "River Pilot install: this install.ps1 has no release updater key yet; see docs/releasing.md."
}

if ([System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture -notin @([System.Runtime.InteropServices.Architecture]::X64, [System.Runtime.InteropServices.Architecture]::Arm64)) {
    throw "River Pilot for Windows requires 64-bit Windows (x86_64, or ARM64 via Prism emulation)."
}

if ([string]::IsNullOrWhiteSpace($InstallDir)) {
    throw "InstallDir cannot be empty or whitespace."
}
if ($InstallDir -match '["\r\n;\x00-\x1F]') {
    throw "InstallDir cannot contain quotes, semicolons, or control characters: $InstallDir"
}
if ($InstallDir.Trim() -ne $InstallDir) {
    throw "InstallDir cannot have leading or trailing whitespace: '$InstallDir'"
}
if (-not [System.IO.Path]::IsPathRooted($InstallDir)) {
    throw "InstallDir must be an absolute path: $InstallDir"
}
$InstallDir = [System.IO.Path]::GetFullPath($InstallDir)
$rootPath = [System.IO.Path]::GetPathRoot($InstallDir)
if ($InstallDir -ne $rootPath) {
    $InstallDir = $InstallDir.TrimEnd('\', '/')
}

$channelTag = if ($Channel -eq "main") { "river-pilot/main" } else { "river-pilot/latest" }
$assetName = if ($Mode -eq "portable") { "River-Pilot-windows-x86_64.zip" } else { "River-Pilot-windows-x86_64-setup.exe" }

$running = @(Get-Process -Name "river-pilot", "river-pilot-daemon" -ErrorAction SilentlyContinue)
if ($running.Count -gt 0) {
    throw "Quit River Pilot (and stop river-pilot-daemon) before installing. The running app was not changed."
}

# Probe optional `gh` safely under Windows PowerShell 5.1, where native stderr
# otherwise becomes a terminating NativeCommandError under $ErrorActionPreference = "Stop".
$gh = Get-Command gh -ErrorAction SilentlyContinue
$useGh = $false
if ($null -ne $gh) {
    $prevEap = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    try {
        & $gh.Source auth status 2>$null | Out-Null
        if ($LASTEXITCODE -eq 0) {
            $useGh = $true
        }
    }
    catch {
        $useGh = $false
    }
    finally {
        $ErrorActionPreference = $prevEap
    }
}

function Get-EnvToken {
    if (-not [string]::IsNullOrWhiteSpace($env:GH_TOKEN)) { return $env:GH_TOKEN }
    if (-not [string]::IsNullOrWhiteSpace($env:GITHUB_TOKEN)) { return $env:GITHUB_TOKEN }
    return $null
}

function Test-HttpsAllowedUri {
    param([string]$Uri)
    $parsed = $null
    if (-not [Uri]::TryCreate($Uri, [UriKind]::Absolute, [ref]$parsed)) {
        return $false
    }
    if ($parsed.Scheme -ne "https") {
        return $false
    }
    if (-not [string]::IsNullOrEmpty($parsed.UserInfo) -or -not $parsed.IsDefaultPort) {
        return $false
    }
    $hostLower = $parsed.Host.ToLowerInvariant()
    if ($hostLower -in @("github.com", "api.github.com", "objects.githubusercontent.com", "release-assets.githubusercontent.com")) {
        return $true
    }
    return $hostLower.EndsWith(".githubusercontent.com")
}

function Invoke-HttpsDownload {
    param(
        [string]$Uri,
        [string]$Destination,
        [string]$BearerToken = $null
    )
    if (-not (Test-HttpsAllowedUri -Uri $Uri)) {
        throw "Refusing download from disallowed URL: $Uri"
    }
    # Follow redirects manually so Windows PowerShell 5.1 cannot downgrade
    # HTTPS -> HTTP or forward Authorization headers to third-party hosts.
    $currentUri = $Uri
    $originHost = ([Uri]$Uri).Host.ToLowerInvariant()
    $maxRedirects = 10
    for ($hop = 0; $hop -le $maxRedirects; $hop++) {
        $req = [System.Net.HttpWebRequest]::Create($currentUri)
        $req.Method = "GET"
        $req.UserAgent = "river-pilot-install-ps1"
        $req.Accept = "application/octet-stream"
        $req.AllowAutoRedirect = $false
        $req.Timeout = $httpTimeoutSec * 1000
        $req.ReadWriteTimeout = $httpTimeoutSec * 1000
        if ($BearerToken -and (([Uri]$currentUri).Host.ToLowerInvariant() -eq $originHost)) {
            $req.Headers["Authorization"] = "Bearer $BearerToken"
        }
        $resp = $null
        try {
            $resp = [System.Net.HttpWebResponse]$req.GetResponse()
            $code = [int]$resp.StatusCode
            if ($code -in @(301, 302, 303, 307, 308)) {
                $loc = $resp.Headers["Location"]
                $resp.Close()
                $resp = $null
                if ([string]::IsNullOrWhiteSpace($loc)) {
                    throw "Redirect without Location header from $currentUri"
                }
                $nextUri = [Uri]::new([Uri]$currentUri, $loc).AbsoluteUri
                if (-not (Test-HttpsAllowedUri -Uri $nextUri)) {
                    throw "Refusing redirect to disallowed URL: $nextUri"
                }
                $currentUri = $nextUri
                continue
            }
            if ($code -ne 200) {
                throw "Unexpected HTTP status $code downloading $currentUri"
            }
            $inStream = $resp.GetResponseStream()
            try {
                $outStream = [System.IO.File]::Create($Destination)
                try {
                    $inStream.CopyTo($outStream)
                }
                finally {
                    $outStream.Dispose()
                }
            }
            finally {
                $inStream.Dispose()
            }
            return
        }
        catch [System.Net.WebException] {
            if ($null -ne $_.Exception.Response) {
                $errResp = [System.Net.HttpWebResponse]$_.Exception.Response
                $code = [int]$errResp.StatusCode
                if ($code -in @(301, 302, 303, 307, 308)) {
                    $loc = $errResp.Headers["Location"]
                    $errResp.Close()
                    if ([string]::IsNullOrWhiteSpace($loc)) {
                        throw "Redirect without Location header from $currentUri"
                    }
                    $nextUri = [Uri]::new([Uri]$currentUri, $loc).AbsoluteUri
                    if (-not (Test-HttpsAllowedUri -Uri $nextUri)) {
                        throw "Refusing redirect to disallowed URL: $nextUri"
                    }
                    $currentUri = $nextUri
                    continue
                }
                $errResp.Close()
            }
            throw
        }
        finally {
            if ($null -ne $resp) {
                $resp.Close()
            }
        }
    }
    throw "Too many HTTPS redirects downloading $Uri"
}

function Get-GitHubJson {
    param([string]$Endpoint)
    $headers = @{
        "Accept"               = "application/vnd.github+json"
        "User-Agent"           = "river-pilot-install-ps1"
        "X-GitHub-Api-Version" = "2022-11-28"
    }
    # 1. Try direct unauthenticated HTTPS first (zero credentials sent for public releases).
    try {
        return Invoke-RestMethod -Uri "https://api.github.com/$Endpoint" -Headers $headers -TimeoutSec $httpTimeoutSec
    }
    catch {
        $firstError = $_
    }
    # 2. Fall back to GH_TOKEN / GITHUB_TOKEN if present.
    $token = Get-EnvToken
    if ($token) {
        try {
            $authHeaders = $headers.Clone()
            $authHeaders["Authorization"] = "Bearer $token"
            return Invoke-RestMethod -Uri "https://api.github.com/$Endpoint" -Headers $authHeaders -TimeoutSec $httpTimeoutSec
        }
        catch {
            # Continue to optional gh fallback below.
        }
    }
    # 3. Optional authenticated `gh` fallback (private repository or anonymous rate limit).
    if ($useGh) {
        $prevEap = $ErrorActionPreference
        $ErrorActionPreference = "Continue"
        try {
            $raw = & $gh.Source api $Endpoint 2>$null
            $code = $LASTEXITCODE
        }
        finally {
            $ErrorActionPreference = $prevEap
        }
        if ($code -eq 0 -and $null -ne $raw) {
            return (($raw -join "`n") | ConvertFrom-Json)
        }
    }
    throw $firstError
}

function Save-ReleaseAsset {
    param(
        [string]$ReleaseTag,
        [string]$FileName,
        [object]$Asset,
        [string]$Destination
    )
    $escapedRepo = [regex]::Escape($repo)
    if ($Asset.url -notmatch "^https://api\.github\.com/repos/$escapedRepo/releases/assets/[0-9]+$") {
        throw "Release asset API URL is invalid or outside ${repo}: $($Asset.url)"
    }
    if ($Asset.browser_download_url -notmatch "^https://github\.com/$escapedRepo/releases/download/[A-Za-z0-9._/%-]+$" -or
        $Asset.browser_download_url -match '(^|/)\.\.(/|$)|%2e%2e') {
        throw "Release asset download URL is invalid or outside ${repo}: $($Asset.browser_download_url)"
    }
    # 1. Direct unauthenticated HTTPS CDN download first.
    try {
        Invoke-HttpsDownload -Uri $Asset.browser_download_url -Destination $Destination
        return
    }
    catch {
        if (Test-Path -LiteralPath $Destination) {
            Remove-Item -LiteralPath $Destination -Force -ErrorAction SilentlyContinue
        }
        $firstError = $_
    }
    # 2. Token-authenticated API asset download fallback (only if anonymous HTTPS failed).
    $token = Get-EnvToken
    if ($token) {
        try {
            Invoke-HttpsDownload -Uri $Asset.url -Destination $Destination -BearerToken $token
            return
        }
        catch {
            if (Test-Path -LiteralPath $Destination) {
                Remove-Item -LiteralPath $Destination -Force -ErrorAction SilentlyContinue
            }
        }
    }
    # 3. Optional authenticated `gh` fallback.
    if ($useGh) {
        $destDir = Split-Path -Parent $Destination
        & $gh.Source release download $ReleaseTag --repo $repo --dir $destDir --pattern $FileName --clobber
        if ($LASTEXITCODE -ne 0) {
            throw "Failed to download $FileName via gh release download"
        }
        $downloaded = Join-Path $destDir $FileName
        if ($downloaded -ne $Destination) {
            Move-Item -LiteralPath $downloaded -Destination $Destination -Force
        }
        return
    }
    throw $firstError
}

function Get-Minisign {
    param([string]$ScratchDir)
    $installed = Get-Command minisign -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($null -ne $installed) {
        return $installed.Source
    }
    $zip = Join-Path $ScratchDir "minisign.zip"
    Invoke-HttpsDownload -Uri $minisignUrl -Destination $zip
    $hash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($hash -ne $minisignSha256) {
        throw "SHA-256 mismatch for ${minisignUrl}: expected $minisignSha256, got $hash"
    }
    $extracted = Join-Path $ScratchDir "minisign"
    Expand-Archive -LiteralPath $zip -DestinationPath $extracted
    # Windows on ARM runs this one through emulation, like River Pilot itself.
    return Join-Path $extracted "minisign-win64\x86_64\minisign.exe"
}

function Verify-MinisignTauriSig {
    param(
        [string]$MinisignExe,
        [string]$PayloadPath,
        [string]$EncodedSigPath,
        [string]$PublicKey,
        [string]$ScratchDir
    )
    # Tauri signs assets into base64-wrapped minisign `.sig` files; decode to raw
    # minisign signature text before invoking `minisign -Vm`.
    $rawB64 = (Get-Content -LiteralPath $EncodedSigPath -Raw).Trim()
    $decodedBytes = [Convert]::FromBase64String($rawB64)
    $decodedSig = "decoded-" + [System.IO.Path]::GetFileName($EncodedSigPath)
    [System.IO.File]::WriteAllBytes((Join-Path $ScratchDir $decodedSig), $decodedBytes)
    $payload = [System.IO.Path]::GetFileName($PayloadPath)
    # minisign cannot open a path with letters outside the system's code page, such
    # as a Cyrillic user name on an English Windows, so give it bare file names.
    Push-Location -LiteralPath $ScratchDir
    try {
        $global:LASTEXITCODE = 1
        & $MinisignExe -Vm $payload -x $decodedSig -P $PublicKey
        if ($LASTEXITCODE -ne 0) {
            throw "minisign verification failed for $payload"
        }
    }
    finally {
        Pop-Location
    }
}

function Expand-VerifiedPortableZip {
    param(
        [string]$ZipPath,
        [string]$ExtractRoot,
        [string]$ExpectedBuildId
    )
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $bundleRoot = [System.IO.Path]::GetFullPath((Join-Path $ExtractRoot "River Pilot"))
    $bundlePrefix = $bundleRoot.TrimEnd('\', '/') + [System.IO.Path]::DirectorySeparatorChar
    New-Item -ItemType Directory -Force -Path $bundleRoot | Out-Null

    $archive = [System.IO.Compression.ZipFile]::OpenRead($ZipPath)
    try {
        if ($archive.Entries.Count -eq 0) {
            throw "Portable zip archive is empty."
        }
        foreach ($entry in $archive.Entries) {
            $normalized = $entry.FullName.Replace('\', '/')
            if ([string]::IsNullOrWhiteSpace($normalized) -or
                $normalized.StartsWith("/") -or
                $normalized -match '^[A-Za-z]:' -or
                $normalized -match '(^|/)\.\.(/|$)') {
                throw "Refusing unsafe archive entry path: $($entry.FullName)"
            }
            if ($normalized -ne "River Pilot/" -and -not $normalized.StartsWith("River Pilot/")) {
                throw "Refusing unexpected top-level archive entry: $($entry.FullName)"
            }
            $rel = $normalized.Substring("River Pilot/".Length)
            if ([string]::IsNullOrEmpty($rel)) {
                continue
            }
            $destPath = [System.IO.Path]::GetFullPath((Join-Path $bundleRoot $rel))
            if (-not $destPath.StartsWith($bundlePrefix, [System.StringComparison]::OrdinalIgnoreCase)) {
                throw "Refusing archive entry escaping bundle directory: $($entry.FullName)"
            }
            if ($normalized.EndsWith("/")) {
                New-Item -ItemType Directory -Force -Path $destPath | Out-Null
            }
            else {
                $parentDir = Split-Path -Parent $destPath
                New-Item -ItemType Directory -Force -Path $parentDir | Out-Null
                [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $destPath, $true)
            }
        }
    }
    finally {
        $archive.Dispose()
    }

    $bundleJsonPath = Join-Path $bundleRoot "bundle.json"
    if (-not (Test-Path -LiteralPath $bundleJsonPath -PathType Leaf)) {
        throw "Portable bundle is missing bundle.json."
    }
    $bundleMeta = ([System.Text.Encoding]::UTF8.GetString([System.IO.File]::ReadAllBytes($bundleJsonPath))) | ConvertFrom-Json
    if ($bundleMeta.CFBundleIdentifier -ne $expectedBundleId) {
        throw "Portable bundle identifier mismatch: expected $expectedBundleId, got $($bundleMeta.CFBundleIdentifier)"
    }
    if ($bundleMeta.RiverPilotBuildID -ne $ExpectedBuildId) {
        throw "Portable bundle build ID mismatch: expected $ExpectedBuildId, got $($bundleMeta.RiverPilotBuildID)"
    }
    return $bundleRoot
}

function Add-UserPathPreservingExpand {
    param([string]$Directory)
    $envKey = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey("Environment", $true)
    if ($null -eq $envKey) {
        throw "Unable to open HKCU:\Environment to update user PATH."
    }
    try {
        $rawPath = $envKey.GetValue("Path", "", [Microsoft.Win32.RegistryValueOptions]::DoNotExpandEnvironmentNames)
        $kind = [Microsoft.Win32.RegistryValueKind]::ExpandString
        if ($null -ne $envKey.GetValue("Path", $null)) {
            $existingKind = $envKey.GetValueKind("Path")
            if ($existingKind -eq [Microsoft.Win32.RegistryValueKind]::String -or
                $existingKind -eq [Microsoft.Win32.RegistryValueKind]::ExpandString) {
                $kind = $existingKind
            }
        }
        $entries = @()
        if (-not [string]::IsNullOrWhiteSpace($rawPath)) {
            $entries = @($rawPath -split ";" | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
        }
        $targetTrimmed = $Directory.TrimEnd('\', '/')
        $alreadyPresent = $entries | Where-Object {
            $rawEntry = $_.TrimEnd('\', '/')
            $expandedEntry = [Environment]::ExpandEnvironmentVariables($_).TrimEnd('\', '/')
            $rawEntry.Equals($targetTrimmed, [System.StringComparison]::OrdinalIgnoreCase) -or
                $expandedEntry.Equals($targetTrimmed, [System.StringComparison]::OrdinalIgnoreCase)
        }
        if (-not $alreadyPresent) {
            $newPath = ($entries + $Directory) -join ";"
            $envKey.SetValue("Path", $newPath, $kind)
            # Notify Explorer and open shells that HKCU:\Environment changed so
            # newly opened terminals pick up the updated PATH without sign-out.
            try {
                if (-not ("RiverPilotNative.Env" -as [type])) {
                    Add-Type -Namespace "RiverPilotNative" -Name "Env" -MemberDefinition @"
[System.Runtime.InteropServices.DllImport("user32.dll", SetLastError = true, CharSet = System.Runtime.InteropServices.CharSet.Unicode)]
public static extern System.IntPtr SendMessageTimeout(
    System.IntPtr hWnd, uint Msg, System.UIntPtr wParam, string lParam,
    uint fuFlags, uint uTimeout, out System.UIntPtr lpdwResult);
"@
                }
                $broadcastResult = [System.UIntPtr]::Zero
                [void][RiverPilotNative.Env]::SendMessageTimeout(
                    [System.IntPtr]0xffff, 0x001A, [System.UIntPtr]::Zero, "Environment",
                    0x0002, 5000, [ref]$broadcastResult
                )
            }
            catch {
                # Registry update succeeded; broadcast is best-effort.
            }
            return $true
        }
        return $false
    }
    finally {
        $envKey.Dispose()
    }
}

$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("river-pilot-install-{0}" -f ([guid]::NewGuid().ToString("N")))
New-Item -ItemType Directory -Force -Path $tmp | Out-Null

try {
    Write-Host "Checking $repo channel '$Channel' ($channelTag)..."
    $pointer = Get-GitHubJson -Endpoint "repos/$repo/releases/tags/$([uri]::EscapeDataString($channelTag))"
    $descriptor = $pointer.body | ConvertFrom-Json
    $buildId = $descriptor.build_id
    if ([string]::IsNullOrWhiteSpace($buildId) -or $buildId -notmatch '^[0-9]{6}-[0-9a-f]{8}$') {
        throw "Invalid build_id in $channelTag descriptor: $buildId"
    }
    $buildTag = if ($Channel -eq "main") { "river-pilot/main-$buildId" } else { "river-pilot/$buildId" }
    $release = Get-GitHubJson -Endpoint "repos/$repo/releases/tags/$([uri]::EscapeDataString($buildTag))"

    $payloadAsset = $release.assets | Where-Object { $_.name -eq $assetName } | Select-Object -First 1
    $sigAsset = $release.assets | Where-Object { $_.name -eq "$assetName.sig" } | Select-Object -First 1
    $sumsAsset = $release.assets | Where-Object { $_.name -eq "SHA256SUMS" } | Select-Object -First 1
    $sumsSigAsset = $release.assets | Where-Object { $_.name -eq "SHA256SUMS.sig" } | Select-Object -First 1

    if ($null -eq $payloadAsset) {
        throw "Release $buildTag does not contain $assetName."
    }
    if ($null -eq $sumsAsset) {
        throw "Release $buildTag is missing required SHA256SUMS; refusing unverified download."
    }

    $payloadPath = Join-Path $tmp $assetName
    $sumsPath = Join-Path $tmp "SHA256SUMS"
    Write-Host "Downloading $assetName ($buildId)..."
    Save-ReleaseAsset -ReleaseTag $buildTag -FileName $assetName -Asset $payloadAsset -Destination $payloadPath
    Save-ReleaseAsset -ReleaseTag $buildTag -FileName "SHA256SUMS" -Asset $sumsAsset -Destination $sumsPath

    # Verify SHA-256 against SHA256SUMS (anchored match, fail closed).
    $sumPattern = '^[0-9a-fA-F]{64}\s+\*?' + [regex]::Escape($assetName) + '$'
    $expectedLine = Get-Content -LiteralPath $sumsPath | Where-Object { $_ -match $sumPattern } | Select-Object -First 1
    if ([string]::IsNullOrWhiteSpace($expectedLine)) {
        throw "SHA256SUMS does not list $assetName"
    }
    $expectedHash = ($expectedLine -split '\s+')[0].ToLowerInvariant()
    $actualHash = (Get-FileHash -LiteralPath $payloadPath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actualHash -ne $expectedHash) {
        throw "SHA-256 mismatch for ${assetName}: expected $expectedHash, got $actualHash"
    }
    Write-Host "SHA-256 verified ($actualHash)."

    # Fail-closed cryptographic verification against the pinned updater key.
    if ($null -eq $sigAsset) {
        throw "Release $buildTag is missing required $assetName.sig for minisign verification."
    }
    if ($null -eq $sumsSigAsset) {
        throw "Release $buildTag is missing required SHA256SUMS.sig for minisign verification."
    }
    $sigPath = Join-Path $tmp "$assetName.sig"
    $sumsSigPath = Join-Path $tmp "SHA256SUMS.sig"
    Save-ReleaseAsset -ReleaseTag $buildTag -FileName "$assetName.sig" -Asset $sigAsset -Destination $sigPath
    Save-ReleaseAsset -ReleaseTag $buildTag -FileName "SHA256SUMS.sig" -Asset $sumsSigAsset -Destination $sumsSigPath
    $minisignExe = Get-Minisign -ScratchDir $tmp
    Verify-MinisignTauriSig -MinisignExe $minisignExe -PayloadPath $payloadPath -EncodedSigPath $sigPath -PublicKey $updater_key -ScratchDir $tmp
    Verify-MinisignTauriSig -MinisignExe $minisignExe -PayloadPath $sumsPath -EncodedSigPath $sumsSigPath -PublicKey $updater_key -ScratchDir $tmp
    Write-Host "Minisign signatures verified against pinned updater key."

    if ($Mode -eq "portable") {
        Write-Host "Extracting portable River Pilot to $InstallDir..."
        $extractTmp = Join-Path $tmp "extract"
        $extractedBundle = Expand-VerifiedPortableZip -ZipPath $payloadPath -ExtractRoot $extractTmp -ExpectedBuildId $buildId
        New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
        foreach ($item in (Get-ChildItem -LiteralPath $extractedBundle -Force)) {
            Copy-Item -LiteralPath $item.FullName -Destination $InstallDir -Recurse -Force
        }
    }
    else {
        Write-Host "Running River Pilot Windows installer into $InstallDir..."
        # Pass a single string so neither Windows PowerShell 5.1 nor PowerShell 7
        # wraps `/D=<dir>` in quotes when $InstallDir contains spaces (NSIS requires
        # `/D=` to be the unquoted final argument).
        $proc = Start-Process -FilePath $payloadPath -ArgumentList "/S /D=$InstallDir" -Wait -PassThru
        if ($proc.ExitCode -ne 0) {
            throw "River Pilot installer exited with code $($proc.ExitCode)"
        }
    }

    if (-not $NoAddToPath) {
        if (Add-UserPathPreservingExpand -Directory $InstallDir) {
            Write-Host "Added $InstallDir to your user PATH (open a new terminal to use 'river-pilot' and 'river-pilot-daemon')."
        }
    }

    Write-Host "River Pilot $buildId installed successfully."
}
finally {
    # Windows can hold a program's file for a moment after the program ends.
    for ($try = 0; $try -lt 20 -and (Test-Path -LiteralPath $tmp); $try++) {
        if ($try -gt 0) { Start-Sleep -Milliseconds 500 }
        Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
    }
}
