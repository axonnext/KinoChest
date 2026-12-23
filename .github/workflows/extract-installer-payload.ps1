# SPDX-License-Identifier: GPL-3.0-only
#Requires -Version 7.0
# Unpacks Setup with 7-Zip and checks what it carries, without running any of it. The new destination
# folder receives
#   payload       every file that Setup installs
#   programs      the application and the engines of Setup and the uninstaller, named as
#                 installer/build.ps1 expects them
#   manifest.txt  the list of files and digests that Setup carries
param(
    [Parameter(Mandatory)][string]$Setup,
    [Parameter(Mandatory)][string]$Destination
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../..')).Path
. (Join-Path $root 'installer/pe-image.ps1')
. (Join-Path $root 'installer/package.ps1')
$setupPath = (Get-PlainFile $Setup).FullName
if (Test-Path -LiteralPath $Destination) { throw 'Expected a fresh extraction directory.' }
$target = (New-Item -ItemType Directory -Path $Destination).FullName
$sevenZip = if ($IsWindows) {
    Join-Path $env:ProgramFiles '7-Zip/7z.exe'
} else {
    (Get-Command 7z -CommandType Application -ErrorAction Stop | Select-Object -First 1).Source
}
# Extracts files by their exact names into one folder. The archive never chooses a path to write to.
function Expand-Files([string]$Archive, [string]$Folder, [string[]]$Names) {
    $null = [IO.Directory]::CreateDirectory($Folder)
    $members = @($Names | ForEach-Object { Join-Path '$PLUGINSDIR' $_ })
    & $sevenZip e -tNSIS -spd -ssc -r- -y -bso0 -bsp0 "-o$Folder" $Archive @members | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "Could not extract files from $(Split-Path -Leaf $Archive)." }
    foreach ($name in $Names) { $null = Get-PlainFile (Join-Path $Folder (Split-Path -Leaf $name)) }
}
$payload = Join-Path $target 'payload'
foreach ($group in Get-InstalledFiles $root | Group-Object { Split-Path -Parent $_ }) {
    Expand-Files $setupPath (Join-Path $payload $group.Name) @($group.Group | ForEach-Object { "payload/$_" })
}
Expand-Files $setupPath $target 'manifest.txt'
$programs = (New-Item -ItemType Directory -Path (Join-Path $target 'programs')).FullName
foreach ($engine in @($setupPath, 'kinochest-setup.exe'), @((Join-Path $payload $UninstallerName), 'kinochest-uninstaller.exe')) {
    Expand-Files $engine[0] $target 'engine.exe'
    Move-Item -LiteralPath (Join-Path $target 'engine.exe') -Destination (Join-Path $programs $engine[1])
}
Copy-Item -LiteralPath (Join-Path $payload 'kinochest.exe') -Destination $programs

# The list that Setup carries has to describe exactly these files.
$check = Join-Path $target 'manifest-check.txt'
$null = Write-Manifest $root $payload $check
if ([IO.File]::ReadAllText($check) -cne [IO.File]::ReadAllText((Join-Path $target 'manifest.txt'))) {
    throw 'The files in Setup differ from the list that it carries.'
}
Remove-Item -LiteralPath $check
