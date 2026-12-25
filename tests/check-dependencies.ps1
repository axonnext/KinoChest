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
$notices = [IO.Path]::GetTempFileName()
function Set-Notices([string[]] $Rows) { [IO.File]::WriteAllLines($notices, @('Package inventory', '') + $Rows + @('', '[1]', 'MIT License')) }
function Get-Rows([string[]] $Tree) { $Tree | Where-Object { $_ -notmatch '^kinochest |\(\*\)$' } | ForEach-Object { ($_ -replace ' v', ' ') + '   MIT   [1]' } }
Set-Notices (Get-Rows $program)
function cargo {
    if ($args[0] -cne 'tree' -or $args[1] -cne '--frozen') { throw "Unexpected Cargo call: $args" }
    $global:LASTEXITCODE = 0
    if ($args -ccontains 'normal,no-proc-macro') { return $program + $extraProgram }
    if ($args -ccontains 'normal,build') { return $program + $tools + $extraTools }
    throw "Unexpected dependency scope: $args"
}
function Assert-Rejected([string] $Message) {
    try { & $check -Frozen -Notices $notices 6> $null } catch {
        if (!$_.Exception.Message.Contains($Message)) { throw "Expected '$Message', got '$_'" }
        return
    }
    throw "A dependency list passed that should fail with '$Message'."
}
& $check -Frozen -Notices $notices 6> $null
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
Set-Notices 'serde 1.0.230+build   MIT   [1, 12]'
& $check -Frozen -Notices $notices 6> $null
Write-Host 'PASS the check finds every library that comes in twice'
foreach ($licence in 'MIT OR Apache-2.0', 'Apache-2.0', 'BSL-1.0', '(MIT OR Apache-2.0) AND Unicode-3.0') {
    Set-Notices "serde 1.0.230+build   $licence"
    & $check -Frozen -Notices $notices 6> $null
}
foreach ($licence in 'MIT', 'BSD-3-Clause', 'NotApache-2.0', 'Apache-2.0-like') {
    Set-Notices "serde 1.0.230+build   $licence"
    Assert-Rejected "serde 1.0.230+build ($licence) has no licence text"
}
foreach ($row in '', 'serde 1.0.229   MIT   [1]', 'serde_core 1.0.230+build   MIT   [1]') {
    Set-Notices $row
    Assert-Rejected 'serde 1.0.230+build is missing'
}
[IO.File]::Delete($notices)
Write-Host 'PASS the check finds every library without its licence text'
