<#
.SYNOPSIS
Signs Windows River Pilot executables and installers with Azure Artifact Signing,
through the Azure CLI's login. Fails without all three signing parameters.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string[]]$Paths,
    [string]$Endpoint = $env:WINDOWS_AZURE_SIGN_ENDPOINT,
    [string]$CodeSigningAccountName = $env:WINDOWS_AZURE_SIGN_ACCOUNT,
    [string]$CertificateProfileName = $env:WINDOWS_AZURE_SIGN_PROFILE,
    [string]$TimestampServer = "http://timestamp.acs.microsoft.com"
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$missing = @(
    if ([string]::IsNullOrWhiteSpace($Endpoint)) { "WINDOWS_AZURE_SIGN_ENDPOINT" }
    if ([string]::IsNullOrWhiteSpace($CodeSigningAccountName)) { "WINDOWS_AZURE_SIGN_ACCOUNT" }
    if ([string]::IsNullOrWhiteSpace($CertificateProfileName)) { "WINDOWS_AZURE_SIGN_PROFILE" }
)
if ($missing.Count -gt 0) { throw "Signing needs $($missing -join ', ')" }

# A release makes about 30 signatures, each a call to Azure and one to the timestamp
# server, and nothing can add Windows files to it later: ride out a short outage.
function Invoke-WithRetry {
    param([string]$What, [scriptblock]$Action)
    $pauses = @(5, 20)
    for ($attempt = 1; ; $attempt++) {
        try {
            & $Action
            return
        }
        catch {
            if ($attempt -gt $pauses.Count) { throw }
            Write-Warning "$What failed (attempt $attempt of $($pauses.Count + 1)): $_"
            Start-Sleep -Seconds $pauses[$attempt - 1]
        }
    }
}

# Pinned Microsoft.Trusted.Signing.Client 1.0.60 digests.
$PinnedClientVersion = "1.0.60"
$PinnedNupkgSha256 = "b37683cdc08321769edaca252dc96958ba22cbd72bee701cd7b42cae98adccee"
$PinnedDlibSha256 = "2ced483030470578435b368be992ec49d4a9ac42ca87b9a1543002eb77a2ea1a"

$resolvedPaths = @()
foreach ($path in $Paths) {
    if (-not (Test-Path -LiteralPath $path)) {
        throw "Windows artifact to sign not found: $path"
    }
    $resolvedPaths += (Resolve-Path -LiteralPath $path).Path
}

function Find-SignTool {
    foreach ($kitBase in @(
        (Join-Path ${env:ProgramFiles(x86)} "Windows Kits\10\bin"),
        (Join-Path $env:ProgramFiles "Windows Kits\10\bin")
    )) {
        if ($kitBase -and (Test-Path -LiteralPath $kitBase)) {
            $candidate = Get-ChildItem -LiteralPath $kitBase -Directory -ErrorAction SilentlyContinue |
                Where-Object { $_.Name -match '^\d+(\.\d+){1,3}$' } |
                Sort-Object { [version]$_.Name } -Descending |
                ForEach-Object { Join-Path $_.FullName "x64\signtool.exe" } |
                Where-Object { Test-Path -LiteralPath $_ } |
                Select-Object -First 1
            if ($null -ne $candidate) {
                return $candidate
            }
        }
    }
    $fromPath = Get-Command signtool.exe -ErrorAction SilentlyContinue
    if ($null -ne $fromPath) {
        return $fromPath.Source
    }
    throw "signtool.exe not found under Windows Kits\10\bin or on PATH"
}

function Ensure-SigningDlib {
    # 1. Prefer pre-installed Microsoft Artifact Signing Client Tools.
    $preinstalledCandidates = @(
        (Join-Path $env:LOCALAPPDATA "Microsoft\MicrosoftArtifactSigningClientTools\Azure.CodeSigning.Dlib.dll"),
        (Join-Path $env:LOCALAPPDATA "Microsoft\MicrosoftTrustedSigningClientTools\Azure.CodeSigning.Dlib.dll"),
        "C:\ProgramData\Microsoft\MicrosoftArtifactSigningClientTools\Azure.CodeSigning.Dlib.dll",
        "C:\ProgramData\Microsoft\MicrosoftTrustedSigningClientTools\Azure.CodeSigning.Dlib.dll",
        "C:\Program Files\Microsoft\ArtifactSigningClientTools\bin\x64\Azure.CodeSigning.Dlib.dll",
        "C:\Program Files (x86)\Microsoft\ArtifactSigningClientTools\bin\x64\Azure.CodeSigning.Dlib.dll"
    )
    foreach ($candidate in $preinstalledCandidates) {
        if ($candidate -and (Test-Path -LiteralPath $candidate -PathType Leaf)) {
            $hash = (Get-FileHash -LiteralPath $candidate -Algorithm SHA256).Hash.ToLowerInvariant()
            if ($hash -eq $PinnedDlibSha256) {
                return $candidate
            }
            $sig = Get-AuthenticodeSignature -LiteralPath $candidate
            if ($sig.Status -eq 'Valid' -and
                $null -ne $sig.SignerCertificate -and
                $sig.SignerCertificate.Subject -match '(^|,\s*)CN=Microsoft Corporation(,|$)') {
                return $candidate
            }
            Write-Warning "Skipping unverified pre-installed Azure.CodeSigning.Dlib.dll at $candidate (status=$($sig.Status))"
        }
    }

    # 2. Otherwise download the pinned NuGet package into a user-private cache
    #    under %LOCALAPPDATA% and verify BOTH the archive and DLL SHA-256 digests.
    $cacheRoot = Join-Path $env:LOCALAPPDATA "river-pilot\azure-signing-client\$PinnedClientVersion"
    $extractDir = Join-Path $cacheRoot "client"
    $expectedDlib = Join-Path $extractDir "bin\x64\Azure.CodeSigning.Dlib.dll"

    if (Test-Path -LiteralPath $expectedDlib) {
        $actualDlibHash = (Get-FileHash -LiteralPath $expectedDlib -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actualDlibHash -eq $PinnedDlibSha256) {
            return $expectedDlib
        }
        Write-Warning "Cached Azure.CodeSigning.Dlib.dll SHA-256 mismatch ($actualDlibHash); re-downloading verified package."
        Remove-Item -LiteralPath $cacheRoot -Recurse -Force -ErrorAction SilentlyContinue
    }

    New-Item -ItemType Directory -Force -Path $cacheRoot | Out-Null
    # Use a .zip extension so Windows PowerShell 5.1's Expand-Archive accepts it.
    $zipPath = Join-Path $cacheRoot "Microsoft.Trusted.Signing.Client.$PinnedClientVersion.zip"
    Invoke-WithRetry "Downloading Microsoft.Trusted.Signing.Client" {
        Invoke-WebRequest `
            -Uri "https://www.nuget.org/api/v2/package/Microsoft.Trusted.Signing.Client/$PinnedClientVersion" `
            -OutFile $zipPath `
            -TimeoutSec 120 `
            -UseBasicParsing

        $actualNupkgHash = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actualNupkgHash -ne $PinnedNupkgSha256) {
            Remove-Item -LiteralPath $zipPath -Force -ErrorAction SilentlyContinue
            throw "Microsoft.Trusted.Signing.Client $PinnedClientVersion SHA-256 mismatch: expected $PinnedNupkgSha256, got $actualNupkgHash"
        }
    }

    if (Test-Path -LiteralPath $extractDir) {
        Remove-Item -LiteralPath $extractDir -Recurse -Force
    }
    Expand-Archive -LiteralPath $zipPath -DestinationPath $extractDir -Force
    Remove-Item -LiteralPath $zipPath -Force -ErrorAction SilentlyContinue

    if (-not (Test-Path -LiteralPath $expectedDlib)) {
        throw "Failed to locate bin\x64\Azure.CodeSigning.Dlib.dll in Microsoft.Trusted.Signing.Client $PinnedClientVersion"
    }
    $verifiedDlibHash = (Get-FileHash -LiteralPath $expectedDlib -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($verifiedDlibHash -ne $PinnedDlibSha256) {
        Remove-Item -LiteralPath $extractDir -Recurse -Force -ErrorAction SilentlyContinue
        throw "Azure.CodeSigning.Dlib.dll SHA-256 mismatch: expected $PinnedDlibSha256, got $verifiedDlibHash"
    }
    return $expectedDlib
}

$signTool = Find-SignTool
$dlibPath = Ensure-SigningDlib
$metadataPath = Join-Path ([System.IO.Path]::GetTempPath()) ("river-pilot-signing-metadata-{0}.json" -f ([guid]::NewGuid().ToString("N")))

try {
    # Write UTF-8 without BOM because some Artifact Signing dlib versions reject BOM-prefixed JSON.
    $metadataJson = [ordered]@{
        Endpoint               = $Endpoint
        CodeSigningAccountName = $CodeSigningAccountName
        CertificateProfileName = $CertificateProfileName
        # Every login the client knows but the Azure CLI's: it would try these too, and
        # GitHub's runners, being Azure VMs, may offer an identity that is not ours.
        ExcludeCredentials     = @(
            "Environment", "WorkloadIdentity", "ManagedIdentity", "SharedTokenCache", "VisualStudio",
            "VisualStudioCode", "AzurePowerShell", "AzureDeveloperCli", "InteractiveBrowser"
        ) | ForEach-Object { "${_}Credential" }
    } | ConvertTo-Json -Depth 3
    [System.IO.File]::WriteAllText($metadataPath, $metadataJson, (New-Object System.Text.UTF8Encoding($false)))

    foreach ($artifact in $resolvedPaths) {
        Write-Host "Signing Windows artifact: $artifact"
        # Signing again replaces a signature that got no timestamp.
        Invoke-WithRetry "Signing $artifact" {
            & $signTool sign /v /debug /fd SHA256 /tr $TimestampServer /td SHA256 /dlib $dlibPath /dmdf $metadataPath $artifact
            if ($LASTEXITCODE -ne 0) {
                throw "signtool sign failed with exit code $LASTEXITCODE for $artifact"
            }
            & $signTool verify /pa /v $artifact
            if ($LASTEXITCODE -ne 0) {
                throw "signtool verify failed with exit code $LASTEXITCODE for $artifact"
            }
        }
    }
}
finally {
    if (Test-Path -LiteralPath $metadataPath) {
        Remove-Item -LiteralPath $metadataPath -Force -ErrorAction SilentlyContinue
    }
}
