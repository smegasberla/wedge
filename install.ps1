#Requires -Version 5.1
<#
.SYNOPSIS
    Builds and installs wedge on Windows.

.DESCRIPTION
    Compiles a release binary from this checkout with Cargo, copies it to an
    install directory, and adds that directory to the current user's PATH.
    Requires a Rust toolchain (https://rustup.rs).

.PARAMETER Prefix
    Install directory. Defaults to %LOCALAPPDATA%\Programs\wedge.

.PARAMETER NoPath
    Do not modify the user PATH.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\install.ps1

.EXAMPLE
    .\install.ps1 -Prefix C:\Tools\wedge
#>
[CmdletBinding()]
param(
    [string]$Prefix = (Join-Path $env:LOCALAPPDATA 'Programs\wedge'),
    [switch]$NoPath
)

$ErrorActionPreference = 'Stop'
$bin = 'wedge.exe'
$root = Split-Path -Parent $MyInvocation.MyCommand.Path

if (-not (Test-Path (Join-Path $root 'Cargo.toml'))) {
    throw "$root does not look like a wedge checkout (no Cargo.toml)."
}

$cargo = Get-Command cargo -ErrorAction SilentlyContinue
if (-not $cargo) {
    throw "cargo was not found on PATH. Install a Rust toolchain first: https://rustup.rs"
}

Write-Host "==> Building $bin (release)"
Push-Location $root
try {
    & cargo build --release --locked
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE" }
}
finally {
    Pop-Location
}

$built = Join-Path $root 'target\release\wedge.exe'
if (-not (Test-Path $built)) { throw "build finished but $built is missing" }

Write-Host "==> Installing to $Prefix"
New-Item -ItemType Directory -Force -Path $Prefix | Out-Null
$target = Join-Path $Prefix $bin
Copy-Item -Force -Path $built -Destination $target

if (-not $NoPath) {
    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    if ($null -eq $userPath) { $userPath = '' }
    $entries = $userPath -split ';' | Where-Object { $_ -ne '' }
    $already = $entries | Where-Object { $_.TrimEnd('\') -ieq $Prefix.TrimEnd('\') }
    if (-not $already) {
        $newPath = if ($entries.Count -gt 0) { ($entries -join ';') + ';' + $Prefix } else { $Prefix }
        [Environment]::SetEnvironmentVariable('Path', $newPath, 'User')
        Write-Host "==> Added $Prefix to your user PATH"
        Write-Host "    Open a new terminal for it to take effect."
    }
    if (-not (($env:Path -split ';') | Where-Object { $_.TrimEnd('\') -ieq $Prefix.TrimEnd('\') })) {
        $env:Path = $env:Path + ';' + $Prefix
    }
}

& $target --version

Write-Host "==> Done. Run 'wedge --help' to get started."
