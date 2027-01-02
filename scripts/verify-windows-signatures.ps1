<#
.SYNOPSIS
Checks that every program a user gets from the Windows release files carries a
valid, timestamped Authenticode signature by the expected publisher.

.DESCRIPTION
Covers both installers, the programs in the .zip and the updater .tar.gz, the
programs in the .msi, and what the NSIS installer puts on disk, its uninstaller
included. Installs into a scratch directory, then uninstalls. For a CI machine:
this would replace a River Pilot already installed there, then remove it.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$ArtifactsDir,
    [Parameter(Mandatory = $true)]
    [string]$ExpectedSigner,
    [string]$ProductName = "River Pilot",
    [string]$ArtifactPrefix = "River-Pilot",
    [string[]]$Programs = @("river-pilot.exe", "river-pilot-daemon.exe", "river-pilot-installer.exe")
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$artifacts = (Resolve-Path -LiteralPath $ArtifactsDir).Path
$setup = Join-Path $artifacts "$ArtifactPrefix-windows-x86_64-setup.exe"
$msi = Join-Path $artifacts "$ArtifactPrefix-windows-x86_64.msi"
$scratch = Join-Path ([System.IO.Path]::GetTempPath()) ("river-pilot-signatures-{0}" -f ([guid]::NewGuid().ToString("N")))
New-Item -ItemType Directory -Force -Path $scratch | Out-Null

function Assert-Signed {
    param([string]$Path)
    $signature = Get-AuthenticodeSignature -LiteralPath $Path
    if ($signature.Status -ne "Valid") {
        throw "$Path is not validly signed: $($signature.Status) ($($signature.StatusMessage))"
    }
    $signer = $signature.SignerCertificate.GetNameInfo([System.Security.Cryptography.X509Certificates.X509NameType]::SimpleName, $false)
    if ($signer -cne $ExpectedSigner) {
        throw "$Path is signed by '$signer', expected '$ExpectedSigner'"
    }
    # The certificate lives for days; only the timestamp keeps the signature valid after it.
    if ($null -eq $signature.TimeStamperCertificate) {
        throw "$Path has no timestamp, so its signature expires with the certificate"
    }
    Write-Host "Signed by ${signer}: $Path"
}

function Assert-DirectorySigned {
    param([string]$Directory, [string[]]$Required)
    $binaries = @(Get-ChildItem -LiteralPath $Directory -Recurse -File | Where-Object { $_.Extension -in @(".exe", ".dll") })
    foreach ($name in $Required) {
        if ($binaries.Name -notcontains $name) { throw "$Directory holds no $name" }
    }
    foreach ($binary in $binaries) { Assert-Signed $binary.FullName }
}

function Invoke-Checked {
    param([string]$Exe, [string]$Arguments)
    $process = Start-Process -FilePath $Exe -ArgumentList $Arguments -PassThru -Wait
    if ($process.ExitCode -ne 0) { throw "$Exe $Arguments exited with $($process.ExitCode)" }
}

try {
    Assert-Signed $setup
    Assert-Signed $msi

    $zipDir = Join-Path $scratch "zip"
    Expand-Archive -LiteralPath (Join-Path $artifacts "$ArtifactPrefix-windows-x86_64.zip") -DestinationPath $zipDir
    Assert-DirectorySigned $zipDir $Programs

    $tarDir = Join-Path $scratch "tar"
    New-Item -ItemType Directory -Path $tarDir | Out-Null
    & (Join-Path $env:SystemRoot "System32\tar.exe") -xzf (Join-Path $artifacts "$ArtifactPrefix-windows-x86_64.tar.gz") -C $tarDir
    if ($LASTEXITCODE -ne 0) { throw "unpacking the updater archive failed" }
    Assert-DirectorySigned $tarDir $Programs

    $msiDir = Join-Path $scratch "msi"
    Invoke-Checked "msiexec.exe" "/a `"$msi`" /qn TARGETDIR=`"$msiDir`""
    Assert-DirectorySigned $msiDir $Programs

    # NSIS takes /D last and unquoted.
    $installDir = Join-Path $scratch "installed"
    Invoke-Checked $setup "/S /D=$installDir"
    Assert-DirectorySigned $installDir ($Programs + @("uninstall.exe"))

    # `_?=`, also last and unquoted, keeps the uninstaller from handing over to a copy
    # of itself and returning at once. It then cannot delete its own file.
    Invoke-Checked (Join-Path $installDir "uninstall.exe") "/S _?=$installDir"
    $left = @(Get-ChildItem -LiteralPath $installDir -Recurse -File | Where-Object { $_.Name -ne "uninstall.exe" })
    if ($left.Count -gt 0) { throw "The uninstaller left $($left.Name -join ', ') in $installDir" }
    # The uninstaller keeps the folder it was installed to; windows-smoke-test.ps1
    # installs only where there is no such trace.
    Remove-Item -LiteralPath "HKCU:\Software\River Pilot\$ProductName" -Recurse -ErrorAction SilentlyContinue
}
finally {
    Remove-Item -LiteralPath $scratch -Recurse -Force -ErrorAction SilentlyContinue
}
