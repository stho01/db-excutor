#Requires -Version 5.1
<#
.SYNOPSIS
    Installs db-xctr for the current user. No administrator rights needed.
.DESCRIPTION
    Copies db-xctr.exe to %LOCALAPPDATA%\Programs\db-xctr, adds that folder to the user
    PATH and lists the program under Installed apps (uninstall works from there too). Uses
    a db-xctr.exe lying next to this script (a release zip); otherwise builds one with cargo.
    -Update downloads the latest GitHub release instead and installs that. Connections (%APPDATA%\db-xctr) and saved passwords (Windows Credential
    Manager) are never touched, also not by -Uninstall.
.EXAMPLE
    .\install.ps1
.EXAMPLE
    .\install.ps1 -Update
.EXAMPLE
    .\install.ps1 -Uninstall
#>
param(
    [switch]$Update,
    [switch]$Uninstall,
    [string]$Dir = (Join-Path $env:LOCALAPPDATA 'Programs\db-xctr'),
    # Only copy or remove the files: leave the PATH and the Installed apps list alone.
    [switch]$FilesOnly
)
$ErrorActionPreference = 'Stop'
$apps = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\db-xctr'
$repo = 'stho01/db-excutor'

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
    if (-not $FilesOnly) {
        Update-UserPath $false
        if (Test-Path $apps) { Remove-Item -Recurse -Force $apps }
    }
    Write-Host "Removed $Dir. Connections and saved passwords were kept."
    return
}

if ($Update) {
    [Net.ServicePointManager]::SecurityProtocol = 'Tls12' # Windows PowerShell 5.1 default is older
    $release = Invoke-RestMethod "https://api.github.com/repos/$repo/releases/latest"
    $latest = $release.tag_name -replace '^v', ''
    $exe = Join-Path $Dir 'db-xctr.exe'
    $current = if (Test-Path $exe) { (& $exe --version) -replace '^db-xctr ', '' }
    if ($current -eq $latest) {
        Write-Host "db-xctr $current is the latest version."
        return
    }
    $asset = $release.assets | Where-Object name -like '*-x86_64-pc-windows-msvc.zip' | Select-Object -First 1
    if (-not $asset) { throw "Release $($release.tag_name) has no Windows zip." }
    $tmp = Join-Path ([IO.Path]::GetTempPath()) "db-xctr-update-$PID"
    New-Item -ItemType Directory -Force $tmp | Out-Null
    try {
        $zip = Join-Path $tmp $asset.name
        Invoke-WebRequest $asset.browser_download_url -OutFile $zip -UseBasicParsing
        # Guards against a damaged download; the hash comes from the same place as the file.
        $hash = "sha256:$((Get-FileHash $zip -Algorithm SHA256).Hash)"
        if ($asset.digest -and $asset.digest -ne $hash) { throw "Hash mismatch for $($asset.name)." }
        Expand-Archive $zip -DestinationPath $tmp
        $new = Get-ChildItem $tmp -Recurse -Filter install.ps1 | Select-Object -First 1
        if (-not $new) { throw "Release $($release.tag_name) has no install.ps1." }
        Write-Host "Updating db-xctr $current -> $latest"
        & $new.FullName -Dir $Dir -FilesOnly:$FilesOnly
    } finally {
        Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
    }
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
    # A running exe cannot be overwritten on Windows, but it can be renamed.
    $target = Join-Path $Dir 'db-xctr.exe'
    # Old copies still running from earlier updates cannot be deleted yet, hence the unique name.
    if ((Test-Path $target) -and $source -ne $target) { Move-Item $target "$target.old-$PID" }
    Copy-Item $source $target -Force
    Remove-Item "$target.old*" -Force -ErrorAction SilentlyContinue
} catch {
    throw "Could not replace $Dir\db-xctr.exe. Close running db-xctr windows and try again. ($_)"
}
# The script goes along so Installed apps can run the uninstall.
$script = Join-Path $Dir 'install.ps1'
if ($PSCommandPath -ne $script) { Copy-Item $PSCommandPath $script -Force }
if (-not $FilesOnly) {
    Update-UserPath $true
    $exe = Join-Path $Dir 'db-xctr.exe'
    $command = "powershell.exe -NoProfile -ExecutionPolicy Bypass -File `"$script`" -Uninstall -Dir `"$Dir`""
    New-Item -Force $apps | Out-Null
    Set-ItemProperty $apps -Name DisplayName -Value 'db-xctr'
    Set-ItemProperty $apps -Name DisplayVersion -Value ((& $exe --version) -replace '^db-xctr ', '')
    Set-ItemProperty $apps -Name Publisher -Value 'db-xctr'
    Set-ItemProperty $apps -Name InstallLocation -Value $Dir
    Set-ItemProperty $apps -Name DisplayIcon -Value $exe
    Set-ItemProperty $apps -Name UninstallString -Value $command
    Set-ItemProperty $apps -Name EstimatedSize -Type DWord -Value ([int]((Get-Item $exe).Length / 1KB))
    Set-ItemProperty $apps -Name NoModify -Type DWord -Value 1
    Set-ItemProperty $apps -Name NoRepair -Type DWord -Value 1
}
Write-Host "Installed to $Dir. Open a new terminal and run: db-xctr"
