# The Tauri config override that build-windows-app.ps1 compiles with and
# package-windows-app.ps1 bundles with. Dot-source it.

function Write-WindowsTauriConfig {
    param(
        [Parameter(Mandatory = $true)][string]$Path,
        [Parameter(Mandatory = $true)][string]$Version,
        [Parameter(Mandatory = $true)][string]$IconDir,
        # Holds both companion programs, THIRD-PARTY-NOTICES.txt and bundle.json.
        [Parameter(Mandatory = $true)][string]$ResourcesDir,
        [Parameter(Mandatory = $true)][string[]]$CompanionExeNames,
        # Tauri's `bundle.windows`, which only packaging needs.
        [System.Collections.IDictionary]$Windows = [ordered]@{}
    )
    $resources = [ordered]@{}
    foreach ($name in $CompanionExeNames + @("THIRD-PARTY-NOTICES.txt", "bundle.json")) {
        $resources[(Join-Path $ResourcesDir $name)] = $name
    }
    $icons = @("32x32.png", "128x128.png", "128x128@2x.png", "icon.icns", "icon.ico") |
        ForEach-Object { Join-Path $IconDir $_ }
    $notice = Select-String -LiteralPath (Join-Path $PSScriptRoot "..\NOTICE") -Pattern '^Copyright (\d{4} .+)$' | Select-Object -First 1
    if ($null -eq $notice) { throw "NOTICE has no copyright line" }
    $json = [ordered]@{
        version = $Version
        bundle  = [ordered]@{
            icon      = $icons
            resources = $resources
            # NSIS shows this under each page, in place of its own name.
            copyright = "$([char]0xA9) $($notice.Matches[0].Groups[1].Value)"
            windows   = $Windows
        }
    } | ConvertTo-Json -Depth 8
    # Without a BOM, which Windows PowerShell 5.1's own cmdlets would add.
    [System.IO.File]::WriteAllText($Path, $json, (New-Object System.Text.UTF8Encoding($false)))
}
