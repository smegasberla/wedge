#Requires -Version 5.1
<#
.SYNOPSIS
    Removes wedge from Windows.

.PARAMETER Prefix
    Install directory to remove. Defaults to %LOCALAPPDATA%\Programs\wedge.

.PARAMETER KeepPath
    Leave the user PATH untouched.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\uninstall.ps1
#>
[CmdletBinding()]
param(
    [string]$Prefix = (Join-Path $env:LOCALAPPDATA 'Programs\wedge'),
    [switch]$KeepPath
)

$ErrorActionPreference = 'Stop'

if (-not (Test-Path $Prefix)) {
    Write-Host "wedge: nothing to do, $Prefix is not installed"
    exit 0
}

Write-Host "==> Removing $Prefix"
Remove-Item -Recurse -Force -Path $Prefix

if (-not $KeepPath) {
    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    if ($userPath) {
        $entries = $userPath -split ';' | Where-Object { $_ -ne '' }
        $kept = $entries | Where-Object { $_.TrimEnd('\') -ine $Prefix.TrimEnd('\') }
        if ($kept.Count -ne $entries.Count) {
            [Environment]::SetEnvironmentVariable('Path', ($kept -join ';'), 'User')
            Write-Host "==> Removed $Prefix from your user PATH"
        }
    }
}

Write-Host "The build directory target\ was left alone; delete it or the checkout if you are done."
