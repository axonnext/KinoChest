# SPDX-License-Identifier: GPL-3.0-only
#Requires -Version 7.0
# Builds KinoChest Setup for Windows x64 from this source and saves it in target/installer. Setup
# carries the application, its Help and the uninstaller, which is a program of its own.
[CmdletBinding()]
param(
    [string] $OutputDirectory = (Join-Path $PSScriptRoot '../target/installer'),
    [string] $CompilerPath,
    [version] $RequiredNsisSeries,
    # Releases use MSVC. The GNU target builds the same Setup on Linux with MinGW-w64.
    [ValidateSet('x86_64-pc-windows-msvc', 'x86_64-pc-windows-gnu')]
    [string] $Target = 'x86_64-pc-windows-msvc',
    # The signing job supplies the three programs of a tested build here instead of running Cargo,
    # and a script that signs the file it is given. See packaging/SIGNING.md.
    [string] $ProgramDirectory,
    [string] $SignWith
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
. (Join-Path $PSScriptRoot 'pe-image.ps1')
. (Join-Path $PSScriptRoot 'package.ps1')
$root = (Get-Item -LiteralPath (Join-Path $PSScriptRoot '..')).FullName
$release = Get-ReleaseNumbers (Join-Path $root 'assets/kinochest.rc')
# Setup and the uninstaller each do their work through a small program of their own, their engine.
$projects = [ordered]@{
    'kinochest' = $root
    'kinochest-setup' = Join-Path $root 'installer/engine'
    'kinochest-uninstaller' = Join-Path $root 'uninstaller/engine'
}
foreach ($project in $projects.Values) { Assert-CargoVersion (Join-Path $project 'Cargo.toml') $release.Text }
$compiler = Get-NsisCompiler $CompilerPath $RequiredNsisSeries
if ($SignWith) { $SignWith = (Get-Item -LiteralPath $SignWith).FullName }

function Get-Program([string]$Name) {
    if ($ProgramDirectory) {
        $program = (Get-PlainFile (Join-Path $ProgramDirectory "$Name.exe")).FullName
    } else {
        $manifest = Join-Path $projects[$Name] 'Cargo.toml'
        # Cargo reads .cargo/config.toml from the folder that it runs in.
        Push-Location -LiteralPath $root
        try {
            $messages = @(& cargo build --release --locked --target $Target --manifest-path $manifest --bin $Name `
                --message-format=json-render-diagnostics)
        } finally {
            Pop-Location
        }
        if ($LASTEXITCODE -ne 0) { throw "Cargo could not build $Name." }
        $program = Get-BuiltProgram $messages $manifest $Name
    }
    Assert-Amd64Image $program
    if ($Target -like '*-msvc') { Assert-StaticRuntime $program }
    $program
}
function Protect-Program([string]$Path) {
    if ($SignWith) { & $SignWith -Path $Path | Out-Host }
}
# NSIS compiles each of the two in a folder of its own that holds everything the script names.
function Build-Wizard([string]$Folder, [string]$Script, [string]$Engine, [string]$Result, [string[]]$Values) {
    $inputs = [ordered]@{
        $Script = $Script
        'installer/wizard.nsh' = 'wizard.nsh'
        'installer/welcome.bmp' = 'welcome.bmp'
        'installer/header.bmp' = 'header.bmp'
        'assets/kinochest.ico' = 'icon.ico'
    }
    foreach ($entry in $inputs.GetEnumerator()) {
        Copy-Item -LiteralPath (Get-PlainFile (Join-Path $root $entry.Key)).FullName `
            -Destination (Join-Path $Folder (Split-Path -Leaf $entry.Value))
    }
    $helper = Join-Path $Folder 'engine.exe'
    Copy-Item -LiteralPath (Get-Program $Engine) -Destination $helper
    Protect-Program $helper
    $switch = $IsWindows ? '/' : '-'
    $options = @('V3', 'WX', "DKC_RELEASE=$($release.Text)") + $Values | ForEach-Object { $switch + $_ }
    Push-Location -LiteralPath $Folder
    try {
        & $compiler.Path @options (Split-Path -Leaf $Script) | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "NSIS could not compile $Script." }
    } finally {
        Pop-Location
    }
    $wizard = (Get-PlainFile (Join-Path $Folder $Result)).FullName
    Assert-Amd64Image $wizard
    Assert-WindowsVersion $wizard $release.Text $Result
    Protect-Program $wizard
    $wizard
}

Write-Host "Building KinoChest $($release.Text) for $Target with NSIS $($compiler.Version) ($($compiler.Path))"
$name = "KinoChest-$($release.Text)-Windows-x64-Setup.exe"
$output = $PSCmdlet.GetUnresolvedProviderPathFromPSPath($OutputDirectory)
$null = [IO.Directory]::CreateDirectory($output)
$work = (New-Item -ItemType Directory -Path (Join-Path $output "build-$([guid]::NewGuid())")).FullName
$originalNsisDir = $env:NSISDIR
try {
    $env:NSISDIR = $compiler.Folder
    $folder = (New-Item -ItemType Directory -Path (Join-Path $work 'uninstaller')).FullName
    $uninstaller = Build-Wizard $folder 'uninstaller/Uninstaller.nsi' 'kinochest-uninstaller' $UninstallerName @()

    $folder = (New-Item -ItemType Directory -Path (Join-Path $work 'setup')).FullName
    $payload = (New-Item -ItemType Directory -Path (Join-Path $folder 'payload')).FullName
    $application = Join-Path $payload 'kinochest.exe'
    $program = Get-Program 'kinochest'
    if ($Target -like '*-gnu') {
        & x86_64-w64-mingw32-strip --strip-all -o $application $program
        if ($LASTEXITCODE -ne 0) { throw 'MinGW-w64 could not strip the application.' }
    } else {
        Copy-Item -LiteralPath $program -Destination $application
    }
    Assert-Application $application $root $release.Text
    Protect-Program $application
    Copy-Item -LiteralPath $uninstaller -Destination (Join-Path $payload $UninstallerName)
    Copy-Documents $root $payload
    # Setup's engine checks every file against this list before and after it installs them.
    $files = Write-Manifest $root $payload (Join-Path $folder 'manifest.txt')
    $setup = Build-Wizard $folder 'installer/KinoChest.nsi' 'kinochest-setup' $name @(
        "DKC_HIGH=$($release.High)", "DKC_FIX=$($release.Fix)", "DKC_FILES=$($files.Count)", "DKC_BYTES=$($files.Bytes)")

    # An earlier Setup stays until this one is ready.
    $final = Join-Path $output $name
    Move-Item -LiteralPath $setup -Destination $final -Force
    Write-Host "$((Get-FileHash -LiteralPath $final -Algorithm SHA256).Hash.ToLowerInvariant())  $name"
    Write-Output $final
} finally {
    $env:NSISDIR = $originalNsisDir
    Remove-Item -LiteralPath $work -Recurse -Force
}
