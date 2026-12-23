# SPDX-License-Identifier: GPL-3.0-only
#Requires -Version 7.0
# Checks a signed release on a clean Windows computer: Setup, every program inside it and the files that
# it installs. The publisher's fingerprint is configured outside the build.
param(
    [Parameter(Mandatory)][string]$Directory,
    [Parameter(Mandatory)][ValidatePattern('\A[0-9]+\.[0-9]+\.[0-9]+\z')][string]$Version,
    [Parameter(Mandatory)][ValidatePattern('\A[0-9a-fA-F]{64}\z')][string]$PublisherSha256,
    # A new folder for the extracted files.
    [Parameter(Mandatory)][string]$Destination
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$folder = Get-Item -LiteralPath $Directory -Force
if (!$folder.PSIsContainer -or ($folder.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
    throw 'Expected a regular release directory.'
}
$entries = @(Get-ChildItem -LiteralPath $folder.FullName -Force | Select-Object -First 2)
if ($entries.Count -ne 1) { throw 'Expected Setup and nothing else.' }
$setup = $entries[0]
if ($setup.Name -cne "KinoChest-$Version-Windows-x64-Setup.exe" -or $setup.PSIsContainer -or !$setup.Length -or
    ($setup.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
    throw "Unexpected release entry: $($setup.Name)"
}
$signature = Join-Path $PSScriptRoot 'verify-signature.ps1'
& $signature -Path $setup.FullName -PublisherSha256 $PublisherSha256
# The signature on Setup covers everything it carries. The programs also need their own, because
# Windows shows it once they are installed or running.
& (Join-Path $PSScriptRoot 'extract-installer-payload.ps1') -Setup $setup.FullName -Destination $Destination
foreach ($program in 'payload/kinochest.exe', 'payload/Uninstall KinoChest.exe', 'programs/kinochest-setup.exe', 'programs/kinochest-uninstaller.exe') {
    & $signature -Path (Join-Path $Destination $program) -PublisherSha256 $PublisherSha256
}
'Verified Setup, the programs that it carries and its list of installed files.'
