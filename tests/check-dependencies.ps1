# SPDX-License-Identifier: GPL-3.0-only
#Requires -Version 7.0
# Tests .github/workflows/check-duplicates.ps1 with made-up dependency lists. Cargo never runs.
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$check = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '../.github/workflows/check-duplicates.ps1')).Path
$program = @('kinochest v1.2.3 (C:\KinoChest)', 'serde v1.0.230', 'hashbrown v0.16.1', 'hashbrown v0.17.2',
    'miniz_oxide v0.8.9', 'miniz_oxide v0.9.1', 'walkdir v2.5.1', 'walkdir v3.1.1', 'windows-link v0.2.1', 'windows-link v0.101.0',
    'windows-result v0.4.1', 'windows-result v0.101.0', 'windows-strings v0.5.1', 'windows-strings v0.101.0',
    'windows-sys v0.52.0', 'windows-sys v0.61.2', 'windows-sys v0.101.0', 'smol_str v0.2.2', 'serde v1.0.230 (*)')
$tools = @('hashbrown v0.14.5', 'smol_str v0.3.7', 'syn v2.0.119', 'syn v3.0.10 (proc-macro)')
$extraProgram = @()
$extraTools = @()
function cargo {
    if ($args[0] -cne 'tree' -or $args[1] -cne '--frozen') { throw "Unexpected Cargo call: $args" }
    $global:LASTEXITCODE = 0
    if ($args -ccontains 'normal,no-proc-macro') { return $program + $extraProgram }
    if ($args -ccontains 'normal,build') { return $program + $tools + $extraTools }
    throw "Unexpected dependency scope: $args"
}
function Assert-Rejected([string] $Message) {
    try { & $check -Frozen 6> $null } catch {
        if (!$_.Exception.Message.Contains($Message)) { throw "Expected '$Message', got '$_'" }
        return
    }
    throw "A dependency list passed that should fail with '$Message'."
}
& $check -Frozen 6> $null
foreach ($name in 'hashbrown', 'miniz_oxide', 'serde', 'smol_str', 'syn', 'walkdir', 'windows-link', 'windows-result', 'windows-strings', 'windows-sys') {
    $extraTools = @("$name v55.77.88")
    Assert-Rejected "$name has"
}
$extraTools = @('new-library v1.2.3-rc.1', 'new-library v1.2.3-rc.2')
Assert-Rejected 'new-library has 2 versions'
$extraTools = @('not a library')
Assert-Rejected 'Unexpected cargo tree output'
$extraTools = @()
# A second version that only build tools need must not reach the program unnoticed.
foreach ($name in 'hashbrown', 'smol_str', 'syn') {
    $extraProgram = @($tools | Where-Object { $_ -like "$name v*" }) + @("$name v55.77.88")
    Assert-Rejected "$name has"
}
$extraProgram = @()
$program = @('kinochest v1.2.3 (C:\KinoChest)', 'serde v1.0.230+build', 'serde v1.0.230+build (*)')
$tools = @()
& $check -Frozen 6> $null
Write-Host 'PASS the check finds every library that comes in twice'
