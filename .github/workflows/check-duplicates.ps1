# SPDX-License-Identifier: GPL-3.0-only
#Requires -Version 7.0
# Checks the libraries of the Windows build, including build tools and procedural macros. A library
# that comes in twice makes KinoChest larger and has to be updated twice. See DEPENDENCIES.md.
param(
    [ValidateSet('x86_64-pc-windows-msvc', 'x86_64-pc-windows-gnu')]
    [string] $Target = 'x86_64-pc-windows-msvc',
    # Use only crates that are already downloaded. Neither mode can change Cargo.lock.
    [switch] $Frozen
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$lockMode = $Frozen ? '--frozen' : '--locked'

# The most versions that a library may have. Fewer always pass. Every other library has one.
function Assert-Versions([hashtable] $Limits, [string] $Edges) {
    $rows = @(& cargo tree $lockMode --target $Target --edges $Edges --prefix none)
    if ($LASTEXITCODE -ne 0 -or !$rows.Count) { throw "Cannot resolve the locked dependency tree for $Target." }
    $versions = @{}
    foreach ($row in $rows) {
        # Cargo marks a library that it has already listed with (*).
        if ($row -notmatch '^(\S+) v(\d+\.\d+\.\d+\S*)(?:\s|$)') { throw "Unexpected cargo tree output for ${Target}: $row" }
        $name, $version = $Matches[1], $Matches[2]
        if (!$versions.ContainsKey($name)) { $versions[$name] = [Collections.Generic.HashSet[string]]::new() }
        $null = $versions[$name].Add($version)
    }
    foreach ($name in $versions.Keys | Sort-Object) {
        $limit = $Limits.ContainsKey($name) ? $Limits[$name] : 1
        if ($versions[$name].Count -gt $limit) {
            throw "$name has $($versions[$name].Count) versions in the Windows build ($Edges), more than ${limit}: $(($versions[$name] | Sort-Object) -join ', ')"
        }
    }
    Write-Host "PASS $($versions.Count) libraries for $Target ($Edges)"
}
$linked = @{ hashbrown = 2; miniz_oxide = 2; walkdir = 2; 'windows-link' = 2; 'windows-result' = 2; 'windows-strings' = 2; 'windows-sys' = 3 }
$all = $linked.Clone()
$all.hashbrown = 3
$all.smol_str = 2
$all.syn = 2
Assert-Versions $all 'normal,build'
# These libraries end up in kinochest.exe. The other versions only serve build tools.
Assert-Versions $linked 'normal,no-proc-macro'
