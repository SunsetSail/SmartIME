#Requires -Version 5.1
<#
.SYNOPSIS
Installs smart-ime-helper.exe into a directory that is already on the user's PATH.

.DESCRIPTION
OpenIDEA resolves `process:smart-ime-helper` from PATH when the permission is granted.
Run this script once (as the same user who runs OpenIDEA), then reload/approve the plugin.
If the helper is already installed with the same content, nothing is changed.
Pass -Force to replace an older version; afterwards use "Reset executable" in
Settings > Plugins > Smart IME so OpenIDEA pins the new file hash.
#>
[CmdletBinding()]
param(
    [switch]$Force
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$source = Join-Path $root 'helper\smart-ime-helper.exe'
if (-not (Test-Path -LiteralPath $source -PathType Leaf)) {
    throw "Helper not found: $source. Build it first with scripts\build.ps1, or keep the helper/smart-ime-helper.exe that ships with the plugin."
}

$pathDirs = @($env:PATH -split ';' | Where-Object { $_ -and (Test-Path -LiteralPath $_.Trim('"') -PathType Container) } | ForEach-Object { $_.Trim('"').TrimEnd('\') })
$userProfileBin = if ($env:USERPROFILE) { Join-Path $env:USERPROFILE '.local\bin' } else { $null }
$windowsApps = if ($env:LOCALAPPDATA) { Join-Path $env:LOCALAPPDATA 'Microsoft\WindowsApps' } else { $null }

$targetDir = $null
foreach ($candidate in @($userProfileBin, $windowsApps)) {
    if ($candidate -and ($pathDirs -contains $candidate.TrimEnd('\'))) {
        $targetDir = $candidate
        break
    }
}
if (-not $targetDir) {
    throw "No writable per-user PATH directory was found. Add a folder to your user PATH or choose helper\smart-ime-helper.exe in Settings > Plugins > Smart IME."
}

if (-not (Test-Path -LiteralPath $targetDir -PathType Container)) {
    New-Item -ItemType Directory -Force -Path $targetDir | Out-Null
}
$target = Join-Path $targetDir 'smart-ime-helper.exe'

if (Test-Path -LiteralPath $target -PathType Leaf) {
    $oldHash = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash
    $newHash = (Get-FileHash -LiteralPath $source -Algorithm SHA256).Hash
    if ($oldHash -eq $newHash) {
        Write-Host "smart-ime-helper is already installed and up to date: $target"
        return
    }
    if (-not $Force) {
        throw "A different smart-ime-helper.exe already exists at $target. Re-run with -Force to replace it, then use 'Reset executable' in OpenIDEA Settings > Plugins > Smart IME."
    }
}

Copy-Item -LiteralPath $source -Destination $target -Force
$installedHash = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash
Write-Host "Installed smart-ime-helper: $target"
Write-Host "SHA256: $installedHash"
Write-Host "Next: open Settings > Plugins > Smart IME in OpenIDEA and allow 'process:smart-ime-helper'."
Write-Host "If it was already approved for an older helper, click 'Reset executable' / '重置可执行文件' on that permission."
