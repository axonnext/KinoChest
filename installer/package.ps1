# SPDX-License-Identifier: GPL-3.0-only
# What the packaging scripts know about KinoChest's files, versions and compiler. installer/build.ps1
# and tests/check-release-inputs.ps1 load this file. Every executable is read as data and never run.

# The uninstaller is a program of its own. Setup carries it and installs it under this name.
$UninstallerName = 'Uninstall KinoChest.exe'
# The files that Setup installs beside the two programs and Help, with their names in the source.
$InstalledDocuments = [ordered]@{
    'KinoChest-GPLv3.txt' = 'LICENSE'
    'THIRD-PARTY-NOTICES.txt' = 'THIRD-PARTY-NOTICES.txt'
    'resources/LICENSE-UNICODE.txt' = 'resources/LICENSE-UNICODE.txt'
    'resources/region-codes.axn2' = 'resources/region-codes.axn2'
}

# Returns a file that is neither empty nor a link.
function Get-PlainFile([string]$Path) {
    $item = Get-Item -LiteralPath $Path -Force
    if ($item.PSIsContainer -or !$item.Length -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Expected an ordinary file with content at $Path."
    }
    $item
}

# The release number comes from the resource that Windows shows for kinochest.exe. Windows compares
# versions as numbers, and Setup compares the first three. The fourth is always zero.
function Get-ReleaseNumbers([string]$Resource) {
    $text = Get-Content -LiteralPath $Resource -Raw
    $versions = foreach ($field in 'FILEVERSION', 'PRODUCTVERSION') {
        $found = [regex]::Matches($text, "(?m)^$field[ \t]+(\d+),(\d+),(\d+),(\d+)[ \t]*\r?$")
        if ($found.Count -ne 1) { throw "Expected one $field in $Resource." }
        (1..4 | ForEach-Object { $found[0].Groups[$_].Value }) -join '.'
    }
    if ($versions[0] -cne $versions[1]) { throw "The two versions in $Resource differ." }
    $major, $minor, $fix, $build = $versions[0] -split '\.' | ForEach-Object { [long]$_ }
    if ($major -gt 65535 -or $minor -gt 65535 -or $fix -gt 9 -or $build) {
        throw "Invalid release number $($versions[0]) in $Resource."
    }
    [pscustomobject]@{
        Text = "$major.$minor.$fix"
        High = '0x{0:X}' -f ($major * 65536 + $minor)
        Fix = $fix
    }
}

function Assert-CargoVersion([string]$Manifest, [string]$Version) {
    $package = [regex]::Match((Get-Content -LiteralPath $Manifest -Raw), '(?ms)^\[package\][ \t]*\r?\n(.*?)(?=^\[|\z)')
    if ($package.Groups[1].Value -cnotmatch '(?m)^version[ \t]*=[ \t]*"([^"]+)"[ \t]*\r?$' -or $Matches[1] -cne $Version) {
        throw "The version in $Manifest differs from $Version in assets/kinochest.rc."
    }
}

# Finds the one program that this run of Cargo built, from Cargo's own messages. An executable left
# in the source or in the build folder is never packaged.
function Get-BuiltProgram([string[]]$Messages, [string]$Manifest, [string]$Name) {
    $project = (Get-Item -LiteralPath $Manifest).FullName
    $programs = @(foreach ($message in $Messages) {
        $entry = $message | ConvertFrom-Json -AsHashtable
        if ($entry.reason -ceq 'compiler-artifact' -and $entry.target.name -ceq $Name -and
            $entry.target.kind -ccontains 'bin' -and !$entry.profile.test -and $entry.executable -and
            [IO.Path]::GetFullPath($entry.manifest_path) -eq $project) {
            $entry.executable
        }
    })
    if ($programs.Count -ne 1) { throw "Cargo did not build one $Name program." }
    (Get-PlainFile $programs[0]).FullName
}

# Help is one flat folder and its home page. The names have to work on Windows and in the list that
# build.rs makes, and none of the entries may lead to a file somewhere else.
function Get-HelpFiles([string]$Root) {
    $folder = Get-Item -LiteralPath (Join-Path $Root 'Help') -Force
    if (!$folder.PSIsContainer -or ($folder.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Expected an ordinary Help folder at $($folder.FullName)."
    }
    $null = Get-PlainFile (Join-Path $Root 'KCW_Help.html')
    $names = @(Get-ChildItem -LiteralPath $folder.FullName -Force | ForEach-Object Name)
    foreach ($name in $names) {
        if ($name -cnotmatch '^[a-z0-9][a-z0-9-]*\.(html|css|js|png)$' -or
            $name -cmatch '^(con|prn|aux|nul|(com|lpt)[1-9])\.') {
            throw "Unexpected name in Help: $name"
        }
        $null = Get-PlainFile (Join-Path $folder.FullName $name)
    }
    if (!($names -clike '*.html')) { throw 'Help has no topics.' }
    'KCW_Help.html'
    $names | ForEach-Object { "Help/$_" }
}

# Reads a file so that its bytes can be searched as text. Each byte becomes one character.
function Read-Image([string]$Path) {
    [Text.Encoding]::Latin1.GetString([IO.File]::ReadAllBytes((Get-PlainFile $Path).FullName))
}
function ConvertTo-Image([byte[]]$Bytes) { [Text.Encoding]::Latin1.GetString($Bytes) }

# Checks the numbers and the text of the version that Windows shows for a program.
function Assert-WindowsVersion([string]$Path, [string]$Version, [string]$Name) {
    $image = Read-Image $Path
    $wide = { param([string]$Text) ConvertTo-Image ([Text.Encoding]::Unicode.GetBytes($Text)) }
    # The fixed part follows this key and starts with its own signature. After the version of the
    # structure come the file version and the product version, each as two 32-bit numbers.
    $fixed = (& $wide "VS_VERSION_INFO`0`0") + (ConvertTo-Image @(0xbd, 0x04, 0xef, 0xfe))
    $at = $image.IndexOf($fixed, [StringComparison]::Ordinal)
    $major, $minor, $fix = $Version -split '\.' | ForEach-Object { [uint32]$_ }
    $pair = [BitConverter]::GetBytes([uint32]($major * 65536 + $minor)) + [BitConverter]::GetBytes([uint32]($fix * 65536))
    $numbers = ConvertTo-Image ($pair + $pair)
    # Skip the structure version. For 1.0.1 it matches all four words
    # that follow, so the first occurrence need not be the file version.
    $offset = $at + $fixed.Length + 4
    if ($at -lt 0 -or $offset + $numbers.Length -gt $image.Length -or
        ![string]::Equals($image.Substring($offset, $numbers.Length), $numbers, [StringComparison]::Ordinal)) {
        throw "$Name does not have version $Version."
    }
    foreach ($key in 'FileVersion', 'ProductVersion') {
        # A six-byte header comes before each key. The value starts at a multiple of four bytes.
        $padding = "`0" * (((6 + 2 * ($key.Length + 1)) % 4) / 2)
        if (!$image.Contains((& $wide "$key`0$padding$Version`0"), [StringComparison]::Ordinal)) {
            throw "$Name shows another $key than $Version."
        }
    }
}

# KinoChest carries its own copy of Help. It must be the one that Setup installs.
function Assert-Application([string]$Path, [string]$Root, [string]$Version) {
    Assert-Amd64Image $Path
    Assert-WindowsVersion $Path $Version 'KinoChest'
    $image = Read-Image $Path
    foreach ($name in Get-HelpFiles $Root) {
        if (!$image.Contains((Read-Image (Join-Path $Root $name)), [StringComparison]::Ordinal)) {
            throw "KinoChest was built with another $name."
        }
    }
}

# Sorts names the same way on every computer, whatever its language.
function Get-Sorted([string[]]$Names) {
    [Array]::Sort($Names, [StringComparer]::Ordinal)
    $Names
}

# The name of every file that Setup installs, in the order of the list that Setup carries.
function Get-InstalledFiles([string]$Root) {
    Get-Sorted (@('kinochest.exe', $UninstallerName) + @($InstalledDocuments.Keys) + @(Get-HelpFiles $Root))
}

# Lists every file in the payload with its SHA-256 digest, after checking that the payload holds
# exactly what Setup installs.
function Write-Manifest([string]$Root, [string]$Payload, [string]$Manifest) {
    $expected = @(Get-InstalledFiles $Root)
    $base = (Get-Item -LiteralPath $Payload).FullName
    $found = @(Get-Sorted @(Get-ChildItem -LiteralPath $base -File -Force -Recurse |
        ForEach-Object { [IO.Path]::GetRelativePath($base, $_.FullName).Replace('\', '/') }))
    if (($found -join '|') -cne ($expected -join '|')) { throw 'Unexpected files in the installation payload.' }
    [long]$bytes = 0
    $lines = foreach ($name in $found) {
        $file = Get-PlainFile (Join-Path $base $name)
        $bytes += $file.Length
        "$((Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash.ToLowerInvariant())  $name"
    }
    [IO.File]::WriteAllText($Manifest, ($lines -join "`n") + "`n")
    [pscustomobject]@{ Count = $found.Count; Bytes = $bytes }
}

function Copy-Documents([string]$Root, [string]$Payload) {
    foreach ($folder in 'Help', 'resources') { $null = New-Item -ItemType Directory -Path (Join-Path $Payload $folder) }
    foreach ($name in Get-HelpFiles $Root) {
        Copy-Item -LiteralPath (Join-Path $Root $name) -Destination (Join-Path $Payload $name)
    }
    foreach ($entry in $InstalledDocuments.GetEnumerator()) {
        Copy-Item -LiteralPath (Get-PlainFile (Join-Path $Root $entry.Value)).FullName -Destination (Join-Path $Payload $entry.Key)
    }
}

# Finds NSIS and checks that it can build native x64 programs.
function Get-NsisCompiler([string]$CompilerPath, [version]$RequiredSeries) {
    $name = $IsWindows ? 'makensis.exe' : 'makensis'
    if (!$CompilerPath) {
        $command = Get-Command $name -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
        $CompilerPath = if ($command) { $command.Source }
            elseif ($IsWindows) { Join-Path ${env:ProgramFiles(x86)} 'NSIS/makensis.exe' }
            else { '/usr/bin/makensis' }
    }
    if (!(Test-Path -LiteralPath $CompilerPath -PathType Leaf)) {
        throw 'Install NSIS 3.12 or later with amd64-unicode support, or use .github/workflows/prepare-nsis.ps1.'
    }
    $path = (Get-Item -LiteralPath $CompilerPath).FullName
    $version = (& $path ($IsWindows ? '/VERSION' : '-VERSION') | Out-String).Trim()
    if ($LASTEXITCODE -ne 0 -or $version -notmatch '^v?(\d+\.\d+)(?:\.\d+)*(?:-\d+)?$' -or [version]$Matches[1] -lt [version]'3.12') {
        throw "NSIS 3.12 or later is required. Found '$version' at $path."
    }
    if ($RequiredSeries -and [version]$Matches[1] -ne $RequiredSeries) {
        throw "This build requires NSIS $RequiredSeries. Found '$version' at $path."
    }
    $folder = Split-Path -Parent $path
    if (!$IsWindows) {
        $folder = if ($env:NSISDIR) { $env:NSISDIR } else { '/usr/share/nsis' }
    } elseif ((Split-Path -Leaf $folder) -eq 'Bin') {
        $folder = Split-Path -Parent $folder
    }
    foreach ($component in 'Stubs/lzma_solid-amd64-unicode', 'Plugins/amd64-unicode/System.dll',
        'Plugins/amd64-unicode/nsDialogs.dll', 'Plugins/amd64-unicode/nsExec.dll') {
        $file = Join-Path $folder $component
        if (!(Test-Path -LiteralPath $file -PathType Leaf)) {
            throw "Missing $component. Use .github/workflows/prepare-nsis.ps1 to prepare native x64 NSIS resources."
        }
        Assert-Amd64Image $file
    }
    [pscustomobject]@{ Path = $path; Folder = (Get-Item -LiteralPath $folder).FullName; Version = $version }
}
