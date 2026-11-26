#Requires -Version 5.1
<#
.SYNOPSIS
    Builds and installs wedge on Windows.

.DESCRIPTION
    Compiles a release binary with Cargo, copies it to an install directory, and
    adds that directory to the current user's PATH. Requires a Rust toolchain
    (https://rustup.rs).

    Run it from a checkout, or pipe it straight from the network:

        irm https://raw.githubusercontent.com/smegasberla/wedge/master/install.ps1 | iex

    When piped there is no checkout to build from, so the source tarball is
    downloaded to a temporary directory and removed afterwards.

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
$repo = 'smegasberla/wedge'
$tarball = "https://codeload.github.com/$repo/tar.gz/refs/heads/master"

$root = $null
$scriptPath = $MyInvocation.MyCommand.Path
if ($scriptPath) { $root = Split-Path -Parent $scriptPath }

$temp = $null
if (-not $root -or -not (Test-Path (Join-Path $root 'Cargo.toml'))) {
    # No checkout next to this script, so treat it as a standalone installer.
    $temp = Join-Path ([IO.Path]::GetTempPath()) ('wedge-install-' + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Force -Path $temp | Out-Null
    try {
        Write-Host "==> Downloading $repo (master)"
        $archive = Join-Path $temp 'src.tar.gz'
        Invoke-WebRequest -UseBasicParsing -Uri $tarball -OutFile $archive

        Write-Host "==> Unpacking"
        & tar -xzf $archive -C $temp
        if ($LASTEXITCODE -ne 0) { throw 'could not unpack the source archive' }
        Remove-Item -Force $archive

        $dir = Get-ChildItem -Path $temp -Directory | Select-Object -First 1
        if (-not $dir) { throw 'downloaded archive did not contain a wedge checkout' }
        $root = $dir.FullName
        if (-not (Test-Path (Join-Path $root 'Cargo.toml'))) {
            throw 'downloaded archive did not contain a wedge checkout'
        }
    }
    catch {
        Remove-Item -Recurse -Force $temp -ErrorAction SilentlyContinue
        throw
    }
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

if ($temp) {
    Remove-Item -Recurse -Force $temp -ErrorAction SilentlyContinue
}
else {
    Write-Host "The build directory $root\target was left alone; delete it or the checkout if you are done."
}

Write-Host "==> Done. Run 'wedge --help' to get started."
