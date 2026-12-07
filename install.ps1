<#
Gopher installer.

  irm https://raw.githubusercontent.com/kleeedolinux/gopher/main/install.ps1 | iex

Downloads the latest release, puts it in %LOCALAPPDATA%\Gopher and makes Gopher the shell for
the current user (takes effect at the next sign-in). Per user: no admin rights, no system files.

Options (when run as a file, or: & ([scriptblock]::Create((irm <url>))) -NoShell):
  -NoShell      install the apps but keep Explorer as the shell
  -Dir <path>   install somewhere else
  -Zip <path>   install from a local gopher-windows-x64.zip instead of downloading
  -Uninstall    give the session back to Explorer and remove the files
#>
param(
    [switch]$NoShell,
    [switch]$Uninstall,
    [string]$Dir = (Join-Path $env:LOCALAPPDATA 'Gopher'),
    [string]$Zip = ''
)

$ErrorActionPreference = 'Stop'
$repo     = 'kleeedolinux/gopher'
$winlogon = 'HKCU:\Software\Microsoft\Windows NT\CurrentVersion\Winlogon'
$menu     = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Gopher'
$apps     = [ordered]@{
    gfiles = 'Files'; gview = 'Photos'; gnote = 'Notes'; gpaint = 'Paint'
    gplay  = 'Player'; gtask = 'Task Manager'; gsnap = 'Screenshot'
}

function Say($text) { Write-Host "gopher: $text" }

function Stop-Gopher {
    # Only a Gopher started from this folder; ask it to quit cleanly, then make sure it is gone.
    $exe = Join-Path $Dir 'gshell.exe'
    $running = Get-Process gshell -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $exe }
    if ($running) {
        if (Test-Path $exe) { & $exe --exit | Out-Null; Start-Sleep -Seconds 2 }
        $running | Where-Object { -not $_.HasExited } | Stop-Process -Force -ErrorAction SilentlyContinue
    }
}

if ($Uninstall) {
    Remove-ItemProperty -Path $winlogon -Name Shell -ErrorAction SilentlyContinue
    Say 'Explorer is the shell again (takes effect at the next sign-in).'
    Stop-Gopher
    if (-not (Get-Process explorer -ErrorAction SilentlyContinue)) { Start-Process explorer.exe }
    Remove-Item $menu -Recurse -Force -ErrorAction SilentlyContinue
    if (Test-Path $Dir) {
        Remove-Item $Dir -Recurse -Force -ErrorAction SilentlyContinue
        if (Test-Path $Dir) { Say "Some files in $Dir are in use; delete the folder after signing out." }
    }
    Say 'Removed.'
    return
}

if ([Environment]::OSVersion.Version.Major -lt 10) { throw 'Gopher needs Windows 10 or later.' }
if (-not [Environment]::Is64BitOperatingSystem)    { throw 'Gopher needs 64-bit Windows.' }

# 1. Get the release.
$tmp = Join-Path ([IO.Path]::GetTempPath()) ("gopher-" + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force $tmp | Out-Null
try {
    if ($Zip) {
        $archive = (Resolve-Path $Zip).Path
    } else {
        $archive = Join-Path $tmp 'gopher-windows-x64.zip'
        $base = "https://github.com/$repo/releases/latest/download"
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12
        Say 'Downloading the latest release...'
        Invoke-WebRequest "$base/gopher-windows-x64.zip" -OutFile $archive -UseBasicParsing
        # Verify against the published checksum.
        $sum = (Invoke-WebRequest "$base/gopher-windows-x64.zip.sha256" -UseBasicParsing).Content
        if ($sum -is [byte[]]) { $sum = [Text.Encoding]::ASCII.GetString($sum) }
        $want = ($sum -split '\s+')[0].ToLower()
        $have = (Get-FileHash $archive -Algorithm SHA256).Hash.ToLower()
        if ($want -ne $have) { throw "Checksum mismatch: expected $want, got $have." }
    }

    # 2. Unpack next to each other: the apps find one another as siblings.
    $stage = Join-Path $tmp 'stage'
    Expand-Archive $archive -DestinationPath $stage
    if (-not (Test-Path (Join-Path $stage 'gshell.exe'))) { throw 'The archive has no gshell.exe.' }
    Stop-Gopher
    New-Item -ItemType Directory -Force $Dir | Out-Null
    Copy-Item (Join-Path $stage '*') $Dir -Recurse -Force
} finally {
    Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue
}
Say "Installed to $Dir"

# 3. Start menu entries for the apps.
New-Item -ItemType Directory -Force $menu | Out-Null
$ws = New-Object -ComObject WScript.Shell
foreach ($app in $apps.Keys) {
    $target = Join-Path $Dir "$app.exe"
    if (Test-Path $target) {
        $lnk = $ws.CreateShortcut((Join-Path $menu ($apps[$app] + '.lnk')))
        $lnk.TargetPath = $target
        $lnk.WorkingDirectory = $Dir
        $lnk.Save()
    }
}

# 4. Make Gopher the shell (default), for this user only.
$shell = Join-Path $Dir 'gshell.exe'
if ($NoShell) {
    Say "Explorer stays your shell. Try Gopher on top of it any time: $shell"
} else {
    if (-not (Test-Path $winlogon)) { New-Item -Path $winlogon -Force | Out-Null }
    $value = if ($shell -match '\s') { '"' + $shell + '"' } else { $shell }
    Set-ItemProperty -Path $winlogon -Name Shell -Value $value -Type String
    Say 'Gopher is now your shell. Sign out and back in to start it.'
    Say 'To go back:   gshell.exe --uninstall   (or run this script with -Uninstall)'
    Say 'If the screen ever comes up empty: Ctrl+Shift+Esc > File > Run new task > explorer.exe'
}
