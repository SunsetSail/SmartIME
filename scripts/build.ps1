#Requires -Version 5.1
<#
.SYNOPSIS
Runs the unit tests and builds dist\plugin.wasm and helper\smart-ime-helper.exe.

.NOTES
Requires Rust (rustup) with the wasm32-wasip2 and x86_64-pc-windows-gnu targets.
The helper is a native Rust executable with no third-party crates.
#>
[CmdletBinding()]
param(
    [switch]$SkipTests,
    [switch]$ForceHelper
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Set-Location -LiteralPath $root

$cargo = Get-Command cargo -ErrorAction SilentlyContinue
$cargoPath = if ($cargo) { $cargo.Source } else {
    $fallback = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
    if (Test-Path -LiteralPath $fallback -PathType Leaf) { $fallback } else { $null }
}
if (-not $cargoPath) {
    throw 'cargo was not found on PATH. Install Rust with rustup first.'
}
$env:Path = (Split-Path -Parent $cargoPath) + ';' + $env:Path

if (-not $SkipTests) {
    & $cargoPath test --color never
    if ($LASTEXITCODE -ne 0) { throw 'cargo test failed' }
}

& $cargoPath build --release --target wasm32-wasip2 --color never
if ($LASTEXITCODE -ne 0) { throw 'plugin build failed. Install the target with: rustup target add wasm32-wasip2' }

New-Item -ItemType Directory -Force -Path (Join-Path $root 'dist') | Out-Null
Copy-Item -Force -LiteralPath (Join-Path $root 'target\wasm32-wasip2\release\smart_ime.wasm') -Destination (Join-Path $root 'dist\plugin.wasm')

$helperManifest = Join-Path $root 'helper\Cargo.toml'
$helperSource = Join-Path $root 'helper\src\main.rs'
$helperExe = Join-Path $root 'helper\smart-ime-helper.exe'
$helperStale = $ForceHelper -or -not (Test-Path -LiteralPath $helperExe -PathType Leaf)
if (-not $helperStale) {
    $helperExeTime = (Get-Item -LiteralPath $helperExe).LastWriteTimeUtc
    $helperStale = (Get-Item -LiteralPath $helperManifest).LastWriteTimeUtc -gt $helperExeTime -or
        (Get-Item -LiteralPath $helperSource).LastWriteTimeUtc -gt $helperExeTime
}
if ($helperStale) {
    & $cargoPath build --release --target x86_64-pc-windows-gnu --manifest-path $helperManifest --color never
    if ($LASTEXITCODE -ne 0) { throw 'helper build failed. Install the target with: rustup target add x86_64-pc-windows-gnu' }
    Copy-Item -Force -LiteralPath (Join-Path $root 'helper\target\x86_64-pc-windows-gnu\release\smart-ime-helper.exe') -Destination $helperExe
} else {
    Write-Host "Helper is up to date (use -ForceHelper to rebuild): $helperExe"
}

Write-Host ''
Write-Host "Built: $(Join-Path $root 'dist\plugin.wasm')"
Write-Host "Built: $(Join-Path $root 'helper\smart-ime-helper.exe')"
Write-Host 'If you changed the helper, run scripts\install-helper.ps1 -Force and click "Reset executable" for process:smart-ime-helper in OpenIDEA Settings.'
