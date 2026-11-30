#Requires -Version 5.1
<#
.SYNOPSIS
    Installs db-xctr for the current user. No administrator rights needed.
.DESCRIPTION
    Copies db-xctr.exe to %LOCALAPPDATA%\Programs\db-xctr and adds that folder to the user
    PATH. Uses a db-xctr.exe lying next to this script (a release zip); otherwise builds one
    with cargo. Connections (%APPDATA%\db-xctr) and saved passwords (Windows Credential
    Manager) are never touched, also not by -Uninstall.
.EXAMPLE
    .\install.ps1
.EXAMPLE
    .\install.ps1 -Uninstall
#>
param(
    [switch]$Uninstall,
    [string]$Dir = (Join-Path $env:LOCALAPPDATA 'Programs\db-xctr'),
    # Leave the PATH alone.
    [switch]$NoPath
)
$ErrorActionPreference = 'Stop'

# Adds or removes $Dir in the user PATH. Goes through the registry so %VAR% entries already
# in the PATH stay unexpanded.
function Update-UserPath([bool]$add) {
    $key = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey('Environment', $true)
    $old = $key.GetValue('Path', '', 'DoNotExpandEnvironmentNames')
    $parts = @($old -split ';' | Where-Object { $_ -and $_.TrimEnd('\') -ne $Dir.TrimEnd('\') })
    if ($add) { $parts += $Dir }
    $new = $parts -join ';'
    if ($new -eq $old) { return }
    $key.SetValue('Path', $new, 'ExpandString')
    # Setting any user variable broadcasts the change, so new terminals see the new PATH.
    [Environment]::SetEnvironmentVariable('DBXCTR_PATH_REFRESH', $null, 'User')
}

if ($Uninstall) {
    if (Test-Path $Dir) { Remove-Item -Recurse -Force $Dir }
    if (-not $NoPath) { Update-UserPath $false }
    Write-Host "Removed $Dir. Connections and saved passwords were kept."
    return
}

$source = Join-Path $PSScriptRoot 'db-xctr.exe'
if (-not (Test-Path $source)) {
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        throw 'No db-xctr.exe next to this script and cargo is not installed.'
    }
    cargo build --release --manifest-path (Join-Path $PSScriptRoot 'Cargo.toml')
    if ($LASTEXITCODE) { throw 'cargo build failed' }
    $source = Join-Path $PSScriptRoot 'target\release\db-xctr.exe'
}

New-Item -ItemType Directory -Force $Dir | Out-Null
try {
    Copy-Item $source (Join-Path $Dir 'db-xctr.exe') -Force
} catch {
    throw "Could not replace $Dir\db-xctr.exe. Close running db-xctr windows and try again. ($_)"
}
if (-not $NoPath) { Update-UserPath $true }
Write-Host "Installed to $Dir. Open a new terminal and run: db-xctr"
