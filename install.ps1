<#
Gopher installer.

  irm https://raw.githubusercontent.com/kleeedolinux/gopher/main/install.ps1 | iex

Run like that (or as a file without options) in a console, it shows a short menu: install and
make Gopher the shell, install the apps only, uninstall, or cancel - then asks for the folder.
Everything is per user: no admin rights, no system files. A new shell takes effect at the next
sign-in.

With any option, or when there is no interactive console, nothing is asked:
(as a file, or: & ([scriptblock]::Create((irm <url>))) -NoShell)
  -Yes          no questions: install to the default folder and make Gopher the shell
  -NoShell      install the apps but keep Explorer as the shell
  -Dir <path>   install somewhere else (default: %LOCALAPPDATA%\Gopher)
  -Zip <path>   install from a local gopher-windows-x64.zip instead of downloading
  -Uninstall    give the session back to Explorer and remove the files

Environment (for scripted use through iex, and for tests):
  GOPHER_ZIP              same as -Zip, without counting as an option
  GOPHER_INSTALL_ANSWERS  answers for the menu, separated by ';' (e.g. "2;D:\Apps\Gopher;y")
  GOPHER_INSTALL_DRYRUN   1 = print what would be done and stop
#>
param(
    [switch]$NoShell,
    [switch]$Uninstall,
    [string]$Dir = '',
    [string]$Zip = '',
    [switch]$Yes
)

$ErrorActionPreference = 'Stop'
$repo       = 'kleeedolinux/gopher'
$winlogon   = 'HKCU:\Software\Microsoft\Windows NT\CurrentVersion\Winlogon'
$menu       = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\Gopher'
$defaultDir = Join-Path $env:LOCALAPPDATA 'Gopher'
# User-facing apps only (gshell, gopen, gflyout, gclip and gupdate get no Start menu entry).
$apps       = [ordered]@{
    gfiles = 'Files'; gview = 'Photos'; gnote = 'Notes'; gpaint = 'Paint'
    gplay  = 'Player'; gtask = 'Task Manager'; gsnap = 'Screenshot'; gcalc = 'Calculator'
    gcontrol = 'Control Center'
}
# Written into the install folder: gupdate.exe only ever updates a folder that has it.
$marker     = 'gopher.installed'

function Say($text) { Write-Host "gopher: $text" }

# ---- questions ---------------------------------------------------------------------------

$script:canned = $null
if ($env:GOPHER_INSTALL_ANSWERS) {
    $script:canned = New-Object System.Collections.Queue
    foreach ($a in $env:GOPHER_INSTALL_ANSWERS.Split(';')) { $script:canned.Enqueue($a) }
}

function Test-Interactive {
    if ($script:canned) { return $true }
    if (-not [Environment]::UserInteractive) { return $false }
    try { if ([Console]::IsInputRedirected) { return $false } } catch { return $false }
    return ($Host.Name -eq 'ConsoleHost')
}

# One line of input; an empty answer gives $default.
function Ask($prompt, $default) {
    if ($script:canned) {
        if ($script:canned.Count -gt 0) { $answer = [string]$script:canned.Dequeue() } else { $answer = '' }
        Write-Host "${prompt}: $answer"
    } else {
        $answer = Read-Host $prompt
    }
    if ($null -eq $answer) { $answer = '' }
    $answer = $answer.Trim().Trim('"')
    if ($answer -eq '') { return $default }
    return $answer
}

# Returns 'shell', 'apps', 'uninstall' or 'cancel'.
function Read-Menu {
    Write-Host ''
    Write-Host '  Gopher - a small, fast Windows 10 shell and apps'
    Write-Host '  Per user: no admin rights, nothing outside your profile.'
    Write-Host ''
    Write-Host '    1) Install and make Gopher my shell   (default)'
    Write-Host '    2) Install the apps only (keep Explorer)'
    Write-Host '    3) Uninstall'
    Write-Host '    4) Cancel'
    Write-Host ''
    for ($try = 0; $try -lt 5; $try++) {
        switch (Ask 'Choose 1-4 [1]' '1') {
            '1' { return 'shell' }
            '2' { return 'apps' }
            '3' { return 'uninstall' }
            '4' { return 'cancel' }
            default { Write-Host '  Please type 1, 2, 3 or 4.' }
        }
    }
    return 'cancel'
}

function Confirm-Plan($text) {
    $a = Ask "$text Continue? [Y/n]" 'y'
    return ($a -match '^(y|yes|s|sim)$')
}

# ---- what to do --------------------------------------------------------------------------

$anyOption = $NoShell -or $Uninstall -or $Yes -or ($Dir -ne '') -or ($Zip -ne '')
if (-not $anyOption -and (Test-Interactive)) {
    $action = Read-Menu
    if ($action -eq 'cancel') { Say 'Nothing was changed.'; return }
    if ($action -eq 'uninstall') { $Uninstall = $true; $what = 'Remove Gopher from' }
    elseif ($action -eq 'apps')  { $NoShell = $true;   $what = 'Install the Gopher apps (Explorer stays the shell) to' }
    else                         { $what = 'Install Gopher and make it your shell, in' }
    $Dir = Ask "Folder [$defaultDir]" $defaultDir
    if (-not (Confirm-Plan "$what $Dir.")) { Say 'Nothing was changed.'; return }
}
if ($Dir -eq '') { $Dir = $defaultDir }
$Dir = [IO.Path]::GetFullPath($Dir)
if (-not $Zip -and $env:GOPHER_ZIP) { $Zip = $env:GOPHER_ZIP }

if ($env:GOPHER_INSTALL_DRYRUN -eq '1') {
    $mode = if ($Uninstall) { 'uninstall' } elseif ($NoShell) { 'apps' } else { 'shell' }
    $from = if ($Zip) { $Zip } else { 'latest release' }
    Say "dry run: action=$mode dir=$Dir source=$from"
    return
}

# ---- helpers -----------------------------------------------------------------------------

function Stop-Gopher {
    # Only a Gopher started from this folder; ask it to quit cleanly, then make sure it is gone.
    $exe = Join-Path $Dir 'gshell.exe'
    $running = Get-Process gshell -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $exe }
    if ($running) {
        if (Test-Path $exe) { & $exe --exit | Out-Null; Start-Sleep -Seconds 2 }
        $running | Where-Object { -not $_.HasExited } | Stop-Process -Force -ErrorAction SilentlyContinue
    }
    # The clipboard history keeps running without the shell and would lock its file.
    $clip = Join-Path $Dir 'gclip.exe'
    $running = Get-Process gclip -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $clip }
    if ($running) {
        if (Test-Path $clip) { & $clip --quit | Out-Null; Start-Sleep -Seconds 1 }
        $running | Where-Object { -not $_.HasExited } | Stop-Process -Force -ErrorAction SilentlyContinue
    }
}

# File associations (per user, HKCU only) are owned by gopen.exe; piping makes PowerShell wait for it.
function Invoke-Gopen($arg) {
    $gopen = Join-Path $Dir 'gopen.exe'
    if (-not (Test-Path $gopen)) { return $false }
    try { & $gopen $arg | Out-Null; return $true } catch { return $false }
}

# ---- uninstall ---------------------------------------------------------------------------

if ($Uninstall) {
    # Give the session back to Explorer only if the shell really is the Gopher in this folder.
    $current = (Get-ItemProperty -Path $winlogon -Name Shell -ErrorAction SilentlyContinue).Shell
    $mine = Join-Path $Dir 'gshell.exe'
    if ($current -and ($current.Trim('"') -ieq $mine)) {
        Remove-ItemProperty -Path $winlogon -Name Shell -ErrorAction SilentlyContinue
        Say 'Explorer is the shell again (takes effect at the next sign-in).'
        Stop-Gopher
        if (-not (Get-Process explorer -ErrorAction SilentlyContinue)) { Start-Process explorer.exe }
    } else {
        if ($current) { Say "The shell is set to $current - left as it is." }
        Stop-Gopher
    }
    if (Invoke-Gopen '--unregister') { Say 'File types unregistered.' }
    Remove-Item $menu -Recurse -Force -ErrorAction SilentlyContinue
    if (Test-Path $Dir) {
        Remove-Item $Dir -Recurse -Force -ErrorAction SilentlyContinue
        if (Test-Path $Dir) { Say "Some files in $Dir are in use; delete the folder after signing out." }
    }
    Say 'Removed.'
    return
}

# ---- install -----------------------------------------------------------------------------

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
    # Mark the folder as made by the installer (when and from what): without this file
    # gupdate.exe refuses to replace anything. Uninstall removes it with the folder.
    $source = if ($Zip) { $archive } else { "$base/gopher-windows-x64.zip" }
    $stamp  = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
    Set-Content -Path (Join-Path $Dir $marker) -Value @("installed=$stamp", "source=$source") -Encoding ASCII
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

# 4. File types: images, text, music and video open in the Gopher apps; "Edit" on an image opens Paint.
#    Types you already gave a default in Windows keep it (change them in Settings > Default apps).
if (Invoke-Gopen '--register') { Say 'File types registered for the Gopher apps.' }

# 5. Make Gopher the shell (default), for this user only.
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
