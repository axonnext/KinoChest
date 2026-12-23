# SPDX-License-Identifier: GPL-3.0-only
#Requires -Version 7.0
# Installs, checks, repairs and uninstalls KinoChest with a finished Setup and the uninstaller that it
# carries. The tests change the whole computer, so they only run on a disposable runner.
param(
    [Parameter(Mandatory)][string]$Setup,
    # The files that Setup installs, as extract-installer-payload.ps1 unpacks them.
    [Parameter(Mandatory)][string]$PayloadDirectory,
    [Parameter(Mandatory)][string]$Version
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
if (!$IsWindows -or $env:GITHUB_ACTIONS -ne 'true' -or $env:RUNNER_ENVIRONMENT -ne 'github-hosted') {
    throw 'Run the installer tests on a disposable GitHub-hosted Windows runner.'
}
$identity = [Security.Principal.WindowsPrincipal]::new([Security.Principal.WindowsIdentity]::GetCurrent())
if (!$identity.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator) -or ![Environment]::Is64BitProcess) {
    throw 'Setup and the uninstaller need a 64-bit process with administrator rights.'
}
$setupApp = (Resolve-Path -LiteralPath $Setup).Path
$payload = (Resolve-Path -LiteralPath $PayloadDirectory).Path
$folder = Join-Path $env:ProgramFiles 'KinoChest'
$menu = Join-Path ([Environment]::GetFolderPath('CommonPrograms')) 'KinoChest'
$desktop = Join-Path ([Environment]::GetFolderPath('CommonDesktopDirectory')) 'KinoChest.lnk'
$registration = 'HKLM:\Software\Microsoft\Windows\CurrentVersion\Uninstall\KinoChest.x64'
$application = Join-Path $folder 'kinochest.exe'
$installedUninstaller = Join-Path $folder 'Uninstall KinoChest.exe'
$uninstallerCopy = Join-Path $env:TEMP "kinochest-uninstaller-$([guid]::NewGuid()).exe"
Copy-Item -LiteralPath (Join-Path $payload 'Uninstall KinoChest.exe') -Destination $uninstallerCopy
# Windows leaves a name that begins with "Uninstall" and an ordinary space out of the Start menu.
$shortcuts = [ordered]@{
    $desktop = $application
    (Join-Path $menu 'KinoChest.lnk') = $application
    (Join-Path $menu "Uninstall$([char]0xa0)KinoChest.lnk") = $installedUninstaller
    (Join-Path $menu 'Help.lnk') = Join-Path $folder 'KCW_Help.html'
}
$packaged = @(Get-ChildItem -LiteralPath $payload -File -Recurse | ForEach-Object { [IO.Path]::GetRelativePath($payload, $_.FullName) })

function Test-Case([string]$Name, [scriptblock]$Body) {
    & $Body
    Write-Host "PASS $Name"
}
# Runs a program to its end and requires one exit code.
function Invoke-Program([int]$Expected, [string]$Path, [string]$Arguments) {
    $process = Start-Process -FilePath $Path -ArgumentList $Arguments -PassThru
    if (!$process.WaitForExit(600000)) {
        $process.Kill($true)
        throw "$(Split-Path -Leaf $Path) $Arguments did not finish."
    }
    if ($process.ExitCode -ne $Expected) {
        throw "$(Split-Path -Leaf $Path) $Arguments returned $($process.ExitCode), expected $Expected."
    }
}
function Install([int]$Expected = 0) {
    if (!$hasDesktop -and !(Test-Path -LiteralPath (Join-Path $folder 'KinoChest.owner'))) {
        $null = [IO.Directory]::CreateDirectory($folder)
        [IO.File]::WriteAllText((Join-Path $folder 'KinoChest.owner'), $identity.Identity.User.Value)
    }
    Invoke-Program $Expected $setupApp '/S'
}
function Test-Files([int]$Expected) { Invoke-Program $Expected $setupApp '/S /VERIFY' }
# Windows starts the uninstaller, which copies itself to the temporary folder, runs the copy and ends at
# once. For its exit code, run a copy directly. NSIS takes _?= as the last argument, without quotes.
function Uninstall([int]$Expected = 0) { Invoke-Program $Expected $uninstallerCopy "/S _?=$folder" }

function Get-Digest([string]$Path) { (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash }
# Everything that a refused or read-only run has to leave as it was.
function Get-State {
    foreach ($place in $folder, $menu, $desktop) {
        Get-ChildItem -LiteralPath $place -File -Force -Recurse -ErrorAction SilentlyContinue |
            ForEach-Object { "$($_.FullName) $($_.LastWriteTimeUtc.Ticks) $(Get-Digest $_.FullName)" }
    }
    if (Test-Path -LiteralPath $registration) {
        $key = Get-Item -LiteralPath $registration
        $key.GetValueNames() | Sort-Object | ForEach-Object { "$_ = $($key.GetValue($_))" }
    }
}
function Assert-Unchanged([string]$What, [scriptblock]$Run) {
    $before = @(Get-State) -join "`n"
    & $Run
    if ((@(Get-State) -join "`n") -cne $before) { throw "$What changed the installation." }
}
function Assert-Installed {
    foreach ($name in $packaged) {
        if ((Get-Digest (Join-Path $folder $name)) -ne (Get-Digest (Join-Path $payload $name))) {
            throw "The installed $name differs from the package."
        }
    }
    foreach ($name in 'KinoChest.install', 'KinoChest.owner', 'settings.axn2', 'data') {
        if (!(Test-Path -LiteralPath (Join-Path $folder $name))) { throw "Setup did not make $name." }
    }
    if (Test-Path -LiteralPath (Join-Path $folder '.KinoChest-transaction')) { throw 'Setup left its work folder behind.' }
    $entry = Get-Item -LiteralPath $registration
    $expected = [ordered]@{
        DisplayName = 'KinoChest'
        DisplayVersion = $Version
        InstallLocation = $folder
        DisplayIcon = "$application,0"
        UninstallString = "`"$installedUninstaller`""
        QuietUninstallString = "`"$installedUninstaller`" /S"
    }
    foreach ($value in $expected.GetEnumerator()) {
        if ($entry.GetValue($value.Key) -cne $value.Value) { throw "Unexpected $($value.Key) in Installed apps: $($entry.GetValue($value.Key))" }
    }
    foreach ($link in $shortcuts.GetEnumerator()) {
        if (!(Test-Path -LiteralPath $link.Key -PathType Leaf)) { throw "Missing shortcut $($link.Key)." }
        # A shortcut holds the full path of a local file as plain text.
        $content = [Text.Encoding]::Latin1.GetString([IO.File]::ReadAllBytes($link.Key))
        if (!$content.Contains("$($link.Value)`0", [StringComparison]::OrdinalIgnoreCase)) {
            throw "$($link.Key) does not lead to $($link.Value)."
        }
    }
    if (@(Get-ChildItem -LiteralPath $menu -Force).Count -ne $shortcuts.Count - 1) { throw 'Unexpected entries on the Start menu.' }
}
function Assert-Removed {
    foreach ($place in $folder, $menu, $desktop, $registration) {
        if (Test-Path -LiteralPath $place) { throw "The uninstaller left $place behind." }
    }
}
# One of each kind of file that KinoChest keeps, and one that someone else put there.
$personal = @('settings.axn2', 'data\keys.axn2', 'data\catalogue\videos2-0123456789abcdef.axn2', 'data\media_catalog.axn2',
    'data\posters\movies\0123456789abcdef.jpg', 'data\posters\tvshows\fedcba9876543210.png', 'data\My export.axn2', 'Help\notes.txt')
function Add-PersonalFiles {
    foreach ($name in $personal) {
        $path = Join-Path $folder $name
        $null = [IO.Directory]::CreateDirectory((Split-Path -Parent $path))
        [IO.File]::WriteAllText($path, "test content of $name")
    }
}
function Assert-PersonalFiles {
    foreach ($name in $personal) {
        if ([IO.File]::ReadAllText((Join-Path $folder $name)) -cne "test content of $name") { throw "Setup changed $name." }
    }
}
function Set-Registration([string]$Name, [string]$Value, [scriptblock]$Run) {
    $before = (Get-Item -LiteralPath $registration).GetValue($Name)
    Set-ItemProperty -LiteralPath $registration -Name $Name -Value $Value
    try { & $Run } finally { Set-ItemProperty -LiteralPath $registration -Name $Name -Value $before }
}

# On a first installation, Setup asks the desktop which account is signed in. If a runner has none and
# Explorer cannot start one, Install names the account in the record that Setup would write.
Add-Type -Namespace KinoChest -Name Desktop -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern System.IntPtr GetShellWindow();
'@
$hasDesktop = [KinoChest.Desktop]::GetShellWindow() -ne [IntPtr]::Zero
if (!$hasDesktop) {
    Start-Process -FilePath explorer.exe
    for ($try = 0; $try -lt 60 -and !$hasDesktop; $try++) {
        Start-Sleep -Milliseconds 500
        $hasDesktop = [KinoChest.Desktop]::GetShellWindow() -ne [IntPtr]::Zero
    }
    if (!$hasDesktop) { Write-Host 'INCONCLUSIVE recognising the desktop account. This runner has no Windows desktop.' }
}
foreach ($place in $folder, $menu, $desktop, $registration) {
    if (Test-Path -LiteralPath $place) { throw "Expected a clean runner but found $place." }
}
# A stand-in for someone's own library. Nothing here may ever change it.
$library = Join-Path $env:TEMP "kinochest-library-$([guid]::NewGuid())"
$null = [IO.Directory]::CreateDirectory($library)
$film = Join-Path $library 'A film.mkv'
[IO.File]::WriteAllText($film, 'someone''s own film')

Test-Case 'the uninstaller has nothing to do on a clean computer' {
    Uninstall
    Assert-Removed
}
Test-Case 'a first installation' {
    Install
    Assert-Installed
}
Test-Case 'the library belongs to the desktop account' {
    $owner = [IO.File]::ReadAllText((Join-Path $folder 'KinoChest.owner'))
    foreach ($name in 'settings.axn2', 'data') {
        $rules = (Get-Acl -LiteralPath (Join-Path $folder $name)).GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])
        $accounts = @($rules | ForEach-Object { $_.IdentityReference.Value } | Sort-Object -Unique)
        # Windows itself, administrators and the owner.
        if (Compare-Object $accounts @('S-1-5-18', 'S-1-5-32-544', $owner)) {
            throw "Unexpected accounts can use $name`: $($accounts -join ', ')"
        }
    }
}
Test-Case 'checking installed files changes nothing' {
    Assert-Unchanged 'A check' { Test-Files 0 }
}
Test-Case 'a check finds changed and missing files, and a repair restores them' {
    Add-PersonalFiles
    # Keep the length, so that comparing sizes would not be enough.
    $page = Join-Path $folder 'KCW_Help.html'
    $bytes = [IO.File]::ReadAllBytes($page)
    $bytes[-1] = $bytes[-1] -bxor 1
    [IO.File]::WriteAllBytes($page, $bytes)
    Remove-Item -LiteralPath (Join-Path $folder 'Help\files.html'), $desktop
    Assert-Unchanged 'A check' { Test-Files 4 }
    Install
    Assert-Installed
    Test-Files 0
    Assert-PersonalFiles
}
Test-Case 'a repair restores a changed uninstaller' {
    [IO.File]::WriteAllText($installedUninstaller, 'damaged')
    Assert-Unchanged 'A check' { Test-Files 4 }
    Install
    Assert-Installed
    Assert-PersonalFiles
}
Test-Case 'an unattended Setup leaves a program without a version alone' {
    $bytes = [IO.File]::ReadAllBytes($application)
    [IO.File]::WriteAllText($application, 'damaged')
    Assert-Unchanged 'An unattended Setup' { Install 14 }
    [IO.File]::WriteAllBytes($application, $bytes)
}
Test-Case 'an older Setup stops' {
    Set-Registration 'DisplayVersion' '99.0.0' { Assert-Unchanged 'An older Setup' { Install 13 } }
}
Test-Case 'Setup and the uninstaller stop when Windows lists KinoChest in another folder' {
    Set-Registration 'InstallLocation' 'C:\Elsewhere' { Assert-Unchanged 'A stopped program' { Install 12; Uninstall 12 } }
}
Test-Case 'Setup and the uninstaller never run at the same time' {
    $other = [Threading.Mutex]::new($false, 'Global\KinoChestSetup')
    try { Assert-Unchanged 'A second program' { Install 10; Uninstall 10 } } finally { $other.Dispose() }
}
Test-Case 'Setup and the uninstaller wait for KinoChest to close' {
    # KinoChest holds its installation record open and locks its library while it runs.
    $record = [IO.File]::Open((Join-Path $folder 'KinoChest.install'), 'Open', 'Read', 'Read')
    $lock = [IO.File]::Open((Join-Path $folder 'data\kinochest.lock'), 'OpenOrCreate', 'ReadWrite', 'ReadWrite')
    try {
        $lock.Lock(0, [long]::MaxValue)
        Install 16
        Uninstall 16
    } finally {
        $lock.Dispose()
        $record.Dispose()
    }
    Assert-Installed
    Assert-PersonalFiles
}
Test-Case 'the uninstaller never deletes a movie or television file' {
    $video = Join-Path $folder 'data\Holiday.mp4'
    [IO.File]::WriteAllText($video, 'a video in KinoChest''s own folder')
    Assert-Unchanged 'A stopped uninstaller' { Uninstall 16 }
    Remove-Item -LiteralPath $video
}
Test-Case 'the installed uninstaller removes everything' {
    # Installed apps runs this command. Wait for the copy that the uninstaller starts.
    $command = (Get-Item -LiteralPath $registration).GetValue('QuietUninstallString')
    if ($command -cnotmatch '^"([^"]+)" (/S)$') { throw "Unexpected command in Installed apps: $command" }
    Start-Process -FilePath $Matches[1] -ArgumentList $Matches[2] -Wait
    $deadline = [DateTime]::UtcNow.AddMinutes(2)
    while ([DateTime]::UtcNow -lt $deadline -and (Test-Path -LiteralPath $registration)) { Start-Sleep -Milliseconds 250 }
    Assert-Removed
}
Test-Case 'KinoChest installs again after it was removed' {
    Install
    Assert-Installed
}
Test-Case 'the uninstaller works without an entry in Installed apps' {
    Add-PersonalFiles
    Remove-Item -LiteralPath $registration
    Uninstall
    Assert-Removed
}
if ([IO.File]::ReadAllText($film) -cne 'someone''s own film') { throw 'A test changed a film outside KinoChest''s folder.' }
Remove-Item -LiteralPath $library -Recurse
Remove-Item -LiteralPath $uninstallerCopy
Write-Host "PASS KinoChest $Version"
