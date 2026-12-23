# SPDX-License-Identifier: GPL-3.0-only
#Requires -Version 7.0
# Build a private NSIS directory without installing or changing a system compiler.
[CmdletBinding()]
param(
    [string] $Destination = (Join-Path $PSScriptRoot "../../target/nsis-$([guid]::NewGuid())"),
    [string] $PackageDirectory
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$sevenZip = if ($IsWindows) {
    Join-Path $env:ProgramFiles '7-Zip/7z.exe'
} else {
    (Get-Command 7z -CommandType Application | Select-Object -First 1).Source
}
if (!(Test-Path -LiteralPath $sevenZip -PathType Leaf)) { throw 'Install 7-Zip before preparing NSIS.' }
if (Test-Path -LiteralPath $Destination) { throw 'Choose a new folder for the NSIS toolchain.' }
$workspace = (New-Item -ItemType Directory -Path $Destination).FullName
function Assert-Digest([string]$Path, [string]$Digest) {
    if ((Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash -ne $Digest) {
        throw "SHA-256 mismatch for $Path. Do not use this compiler."
    }
}
# Try each source in order. Only the pinned digest decides whether a file is used.
function Get-CheckedPackage([string]$Name, [string[]]$Uris, [string]$Digest) {
    $path = Join-Path $workspace $Name
    if ($PackageDirectory) {
        Copy-Item -LiteralPath (Join-Path $PackageDirectory $Name) -Destination $path
    } else {
        for ($index = 0; ; $index++) {
            try {
                Invoke-WebRequest -Uri $Uris[$index] -OutFile $path -MaximumRetryCount 2
                break
            } catch {
                if ($index + 1 -ge $Uris.Count) { throw }
                Write-Warning "Could not download $Name from $($Uris[$index]). Trying $($Uris[$index + 1])."
            }
        }
    }
    Assert-Digest $path $Digest
    $path
}
function Expand-Component([string]$Format, [string]$Path, [string]$Folder, [string[]]$Members = @()) {
    & $sevenZip x "-t$Format" -y "-o$Folder" $Path @Members | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "Cannot extract $Path." }
}

# The official Windows distribution contains the compiler but only x86 stubs.
# Extract its contents without running either the package script or the installer.
$bundle = Get-CheckedPackage 'nsis.install.3.13.0.nupkg' `
    'https://community.chocolatey.org/api/v2/package/nsis.install/3.13.0' `
    'cefd57d4ebbc56d3ab104034044f54d61918642d51f6fcc44ff8d6c960533f91'
# Debian's main archive drops superseded versions. The snapshot archive keeps
# this exact file permanently, at the same digest.
$common = Get-CheckedPackage 'nsis-common_3.13-1_all.deb' @(
    'https://deb.debian.org/debian/pool/main/n/nsis/nsis-common_3.13-1_all.deb'
    'https://snapshot.debian.org/archive/debian/20261112T143323Z/pool/main/n/nsis/nsis-common_3.13-1_all.deb'
) '5d66cf54a09214dd7874a038a94af42894066d1fb136d662619528b0c7ed1c8c'
$compiler = Join-Path $workspace 'nsis-3.13'
Expand-Component zip $bundle $workspace @('tools/nsis-3.13-setup.exe')
$setup = Join-Path $workspace 'tools/nsis-3.13-setup.exe'
Assert-Digest $setup 'db9a1038bbc0e53fef24f423fd609979bd578e942f1be1198db186d1c42652a3'
Expand-Component nsis $setup $compiler @('makensis.exe', 'Bin', 'Include', 'Contrib', 'Plugins', 'Stubs', 'COPYING', 'nsisconf.nsh')

# The matching Debian package supplies the Windows PE64 stubs and DLLs.
# Its Linux compiler is neither required nor imported.
Expand-Component ar $common $workspace @('data.tar.xz')
Expand-Component xz (Join-Path $workspace 'data.tar.xz') $workspace
Expand-Component tar (Join-Path $workspace 'data.tar') $workspace
$resources = Join-Path $workspace 'usr/share/nsis'
Copy-Item -Path (Join-Path $resources 'Stubs/*-amd64-unicode') -Destination (Join-Path $compiler 'Stubs')
Copy-Item -LiteralPath (Join-Path $resources 'Plugins/amd64-unicode') -Destination (Join-Path $compiler 'Plugins') -Recurse
foreach ($file in 'makensis.exe', 'Bin/makensis.exe', 'Stubs/lzma_solid-amd64-unicode', 'Plugins/amd64-unicode/System.dll') {
    if (!(Test-Path -LiteralPath (Join-Path $compiler $file) -PathType Leaf)) {
        throw "Missing NSIS component $file."
    }
}
Write-Host 'Prepared NSIS 3.13 with Windows amd64-unicode resources.'
Join-Path $compiler 'makensis.exe'
