# SPDX-License-Identifier: GPL-3.0-only
#Requires -Version 7.0
# Checks what a release is made from, on any system: the files it needs, the versions, the lists of
# files and the packaging functions. Small test files stand in for programs. No program or key is used.
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
Set-Location -LiteralPath $root
. ./installer/pe-image.ps1
. ./installer/package.ps1

# Requires that a block fails. An expected message also has to say why.
function Assert-Rejected([string]$What, [scriptblock]$Run, [string]$Message) {
    try { $null = & $Run } catch {
        if ($Message -and $_.Exception.Message -notlike "*$Message*") { throw "$What was rejected for another reason: $_" }
        return
    }
    throw "$What was accepted."
}
$area = Join-Path ([IO.Path]::GetTempPath()) "kinochest-inputs-$([guid]::NewGuid())"
$null = New-Item -ItemType Directory -Path $area
function New-TestFile([string]$Name, [object]$Content) {
    $path = Join-Path $area $Name
    $null = [IO.Directory]::CreateDirectory((Split-Path -Parent $path))
    if ($Content -is [byte[]]) { [IO.File]::WriteAllBytes($path, $Content) } else { [IO.File]::WriteAllText($path, $Content) }
    $path
}
function New-TestFolder([string]$Name) { (New-Item -ItemType Directory -Path (Join-Path $area $Name)).FullName }

try {
    # A fresh checkout has to hold everything that builds, signs and tests a release.
    foreach ($name in '.cargo/config.toml', '.github/workflows/windows.yml', '.github/workflows/sign-windows.yml',
        '.github/workflows/check-duplicates.ps1', '.github/workflows/prepare-nsis.ps1', '.github/workflows/extract-installer-payload.ps1',
        '.github/workflows/sign-file.ps1', '.github/workflows/verify-signature.ps1', '.github/workflows/verify-release.ps1',
        '.github/workflows/test-installer.ps1', 'assets/kinochest.ico', 'assets/kinochest.manifest', 'assets/kinochest.rc',
        'installer/build.ps1', 'installer/package.ps1', 'installer/pe-image.ps1', 'installer/KinoChest.nsi', 'installer/wizard.nsh',
        'installer/welcome.bmp', 'installer/header.bmp', 'installer/reply.rs', 'installer/engine/Cargo.lock', 'installer/engine/src/main.rs',
        'uninstaller/Uninstaller.nsi', 'uninstaller/engine/Cargo.lock', 'uninstaller/engine/src/main.rs') {
        $null = Get-PlainFile $name
    }
    Write-Host 'PASS every file of the build is here'

    # Windows does not include the Visual C++ Redistributable, so releases link its runtime statically.
    function Assert-StaticRuntimeConfig([string]$Text) {
        $section = [regex]::Match($Text, '(?ms)^\[target\.x86_64-pc-windows-msvc\][ \t]*\r?\n(.*?)(?=^\[|\z)')
        if (!$section.Success -or
            $section.Groups[1].Value -cnotmatch '(?m)^rustflags[ \t]*=[ \t]*\[[^\]\r\n]*"-C",[ \t]*"target-feature=\+crt-static"[^\]\r\n]*\][ \t]*(?:#[^\r\n]*)?\r?$') {
            throw '.cargo/config.toml must link the C runtime statically for x86_64-pc-windows-msvc.'
        }
    }
    $flags = 'rustflags = ["-C", "target-feature=+crt-static"]'
    Assert-StaticRuntimeConfig (Get-Content -LiteralPath .cargo/config.toml -Raw)
    foreach ($config in '', "[target.x86_64-pc-windows-msvc]`nrustflags = []`n", "[target.x86_64-pc-windows-gnu]`n$flags`n",
        "[target.x86_64-pc-windows-msvc]`n# $flags`n", "[target.x86_64-pc-windows-msvc]`n[build]`n$flags`n") {
        Assert-Rejected "The configuration '$config'" { Assert-StaticRuntimeConfig $config }
    }
    Write-Host 'PASS releases link the C runtime statically'

    # The repository has no copy of the libraries. A configuration that points Cargo at one would stop every build there.
    function Assert-CargoSources([string]$Text, [bool]$Bundled) {
        if ($Text -cmatch '(?m)^[ \t]*(?:\[source\b|replace-with\b|directory\b)') { throw 'Keep the settings for the bundled libraries in dev/offline.toml.' }
        if ($Bundled -and $Text -cnotmatch '(?m)^include = \[\{ path = "\.\./dev/offline\.toml", optional = true \}\]\r?$') {
            throw '.cargo/config.toml must include dev/offline.toml, which points Cargo at the bundled libraries.'
        }
    }
    $include = 'include = [{ path = "../dev/offline.toml", optional = true }]'
    $bundled = Test-Path -LiteralPath dev/vendor
    Assert-CargoSources (Get-Content -LiteralPath .cargo/config.toml -Raw) $bundled
    if ($bundled) { $null = Get-PlainFile 'dev/offline.toml' }
    Assert-CargoSources '' $false
    Assert-CargoSources $include $true
    foreach ($config in '', 'include = ["../dev/offline.toml"]') { Assert-Rejected "The configuration '$config'" { Assert-CargoSources $config $true } }
    Assert-Rejected 'A configuration that needs the bundled libraries' { Assert-CargoSources "$include`n[source.crates-io]`nreplace-with = `"offline`"`n" $false }
    Write-Host 'PASS Cargo uses the bundled libraries only where they are'

    # A workflow may publish Setup and nothing else. A folder, a wildcard or a loose program would not do.
    foreach ($workflow in '.github/workflows/windows.yml', '.github/workflows/sign-windows.yml') {
        $uploads = 0
        foreach ($step in (Get-Content -LiteralPath $workflow -Raw) -split '(?m)(?=^      - )') {
            if ($step -notmatch '(?m)^      (?:- |  )uses: actions/upload-artifact@') { continue }
            $uploads++
            if ($step -notmatch '(?m)^          path:[ \t]+([^\r\n]+)') { throw "Missing artifact path in $workflow." }
            $leaf = ($Matches[1].Trim() -split '/')[-1]
            if ($leaf -cnotmatch '^KinoChest-\$\{\{ [a-z.-]+version \}\}-Windows-x64-Setup\.exe$') { throw "Unexpected artifact in ${workflow}: $leaf" }
        }
        if (!$uploads) { throw "Expected $workflow to upload Setup." }
    }
    Write-Host 'PASS workflows publish only Setup'

    $release = Get-ReleaseNumbers 'assets/kinochest.rc'
    foreach ($folder in '.', 'installer/engine', 'uninstaller/engine') { Assert-CargoVersion "$folder/Cargo.toml" $release.Text }
    $valid = "FILEVERSION 41,12,9,0`nPRODUCTVERSION 41,12,9,0`n"
    foreach ($text in $valid, $valid.Replace("`n", "`r`n")) {
        $numbers = Get-ReleaseNumbers (New-TestFile 'version.rc' $text)
        if ($numbers.Text -cne '41.12.9' -or $numbers.High -cne '0x29000C' -or $numbers.Fix -ne 9) { throw "Wrong release numbers: $numbers" }
    }
    # 7.12.0 comes after 7.11.9, although its last number is smaller.
    $numbers = foreach ($version in '7,11,9,0', '7,12,0,0') {
        $read = Get-ReleaseNumbers (New-TestFile 'version.rc' "FILEVERSION $version`nPRODUCTVERSION $version`n")
        [long]$read.High * 65536 + $read.Fix
    }
    if ($numbers[0] -ge $numbers[1]) { throw 'A new minor version does not follow the last fix of the earlier one.' }
    foreach ($text in ($valid -split "`n")[0], $valid.Replace('PRODUCTVERSION 41,12,9,0', 'PRODUCTVERSION 41,12,8,0'), $valid.Replace(',9,0', ',10,0'),
        $valid.Replace(',9,0', ',9,1'), $valid.Replace(' 41,', ' 65536,'), ($valid + $valid)) {
        Assert-Rejected "The version resource '$text'" { Get-ReleaseNumbers (New-TestFile 'version.rc' $text) }
    }
    $manifest = New-TestFile 'Cargo.toml' "[package]`nname = `"kinochest`"`nversion = `"41.12.9`"`n[dependencies]`nversion = `"1.0.0`"`n"
    Assert-CargoVersion $manifest '41.12.9'
    Assert-Rejected 'Another version in Cargo.toml' { Assert-CargoVersion $manifest '1.0.0' }
    Write-Host 'PASS release numbers'

    # Only the program that Cargo has just built for the right project counts.
    $program = New-TestFile 'compiled.exe' 'program'
    $other = New-TestFile 'other/kinochest.exe' 'another program'
    $built = [ordered]@{
        reason = 'compiler-artifact'; target = @{ name = 'kinochest'; kind = @('bin') }; profile = @{ test = $false }
        executable = $program; manifest_path = $manifest
    }
    function Get-Message([hashtable]$Changes = @{}) {
        $message = [ordered]@{}
        foreach ($entry in $built.GetEnumerator()) { $message[$entry.Key] = $Changes.ContainsKey($entry.Key) ? $Changes[$entry.Key] : $entry.Value }
        $message | ConvertTo-Json -Compress -Depth 5
    }
    $noise = @(
        '{"reason":"build-finished","success":true}'
        Get-Message @{ executable = $other; profile = @{ test = $true } }
        Get-Message @{ executable = $other; target = @{ name = 'example'; kind = @('bin') } }
        Get-Message @{ executable = $other; target = @{ name = 'kinochest'; kind = @('example') } }
        Get-Message @{ executable = $null }
    )
    if ((Get-BuiltProgram ($noise + @(Get-Message)) $manifest 'kinochest') -cne (Get-Item -LiteralPath $program).FullName) { throw 'Another program was chosen.' }
    Assert-Rejected 'A build without a program' { Get-BuiltProgram $noise $manifest 'kinochest' }
    Assert-Rejected 'A build with two programs' { Get-BuiltProgram @((Get-Message), (Get-Message)) $manifest 'kinochest' }
    $project = New-TestFile 'other/Cargo.toml' '[package]'
    Assert-Rejected 'A program from another project' { Get-BuiltProgram @(Get-Message @{ manifest_path = $project }) $manifest 'kinochest' }
    Remove-Item -LiteralPath $program
    Assert-Rejected 'A program that is missing' { Get-BuiltProgram @(Get-Message) $manifest 'kinochest' }
    Write-Host 'PASS only programs of the current build are packaged'

    # A small source tree with a Help folder, a payload and a stand-in for the application.
    $source = New-TestFolder 'source'
    $null = New-TestFile 'source/KCW_Help.html' 'guide home'
    foreach ($name in 'topic.html', 'other-1.html', 'style.css', 'menu.js', 'view-12.png') { $null = New-TestFile "source/Help/$name" "content of $name" }
    foreach ($name in $InstalledDocuments.Values) { $null = New-TestFile "source/$name" "content of $name" }
    $null = New-TestFile 'source/data/keys.axn2' 'private'
    $names = @(Get-HelpFiles $source)
    if ($names.Count -ne 6 -or $names[0] -cne 'KCW_Help.html') { throw "Wrong list of Help files: $names" }
    # Windows cannot store a file with the name of a device, so only other systems can try one.
    foreach ($name in @('bad.txt', 'bad name.html', 'wrong.HTML', 'x.y.js', '-x.html') + ($IsWindows ? @() : @('aux.png'))) {
        $file = New-TestFile "source/Help/$name" 'content'
        Assert-Rejected "Help/$name" { Get-HelpFiles $source } 'Unexpected name'
        Remove-Item -LiteralPath $file
    }
    $topic = Join-Path $source 'Help/topic.html'
    [IO.File]::WriteAllText($topic, '')
    Assert-Rejected 'An empty Help page' { Get-HelpFiles $source }
    Remove-Item -LiteralPath $topic
    $null = New-Item -ItemType Directory -Path $topic
    Assert-Rejected 'A folder inside Help' { Get-HelpFiles $source }
    Remove-Item -LiteralPath $topic
    if (!$IsWindows) {
        # Making a link can need special rights on Windows.
        $null = New-Item -ItemType SymbolicLink -Path $topic -Target (Join-Path $source 'KCW_Help.html')
        Assert-Rejected 'A link inside Help' { Get-HelpFiles $source }
        Remove-Item -LiteralPath $topic
        Rename-Item -LiteralPath (Join-Path $source 'Help') -NewName 'Elsewhere'
        $null = New-Item -ItemType SymbolicLink -Path (Join-Path $source 'Help') -Target (Join-Path $source 'Elsewhere')
        Assert-Rejected 'A link in place of Help' { Get-HelpFiles $source } 'ordinary Help folder'
        Remove-Item -LiteralPath (Join-Path $source 'Help')
        Rename-Item -LiteralPath (Join-Path $source 'Elsewhere') -NewName 'Help'
    }
    [IO.File]::WriteAllText($topic, 'content of topic.html')
    Write-Host 'PASS Help is one flat folder of ordinary files'

    # PE32+ images for tests. They have one section of data at relative address 0x1000, stored at file
    # offset 0x200: import descriptors at 0x1000, delay-load descriptors at 0x1080, names from 0x1100.
    function New-PeImage([string[]]$Imports = @(), [string[]]$Delayed = @(), [long]$ImportTable = 0x1000, [int]$Machine = 0x8664) {
        $image = [byte[]]::new(0x400)
        $put = { param([long]$At, [long]$Value, [int]$Size) [Array]::Copy([BitConverter]::GetBytes([uint64]$Value), 0, $image, $At, $Size) }
        $stored = { param([long]$Rva) $Rva - 0x1000 + 0x200 }
        & $put 0 0x5a4d 2
        & $put 0x3c 0x40 4
        & $put 0x40 0x4550 4
        & $put 0x44 $Machine 2
        & $put 0x46 1 2
        & $put 0x54 240 2
        $optional = 0x58
        & $put $optional 0x20b 2
        & $put ($optional + 108) 16 4
        $section = $optional + 240
        foreach ($field in @(8, 0x200), @(12, 0x1000), @(16, 0x200), @(20, 0x200)) { & $put ($section + $field[0]) $field[1] 4 }
        $name = 0x1100
        foreach ($table in @(1, 0x1000, 20, 12, $Imports, $ImportTable), @(13, 0x1080, 32, 4, $Delayed, 0x1080)) {
            $entry, $address, $size, $field, $dlls, $directory = $table
            if (!$dlls.Count) { continue }
            & $put ($optional + 112 + 8 * $entry) $directory 4
            & $put ($optional + 116 + 8 * $entry) ($size * ($dlls.Count + 1)) 4
            foreach ($index in 0..($dlls.Count - 1)) {
                $at = (& $stored $address) + $size * $index
                if ($entry -eq 13) { & $put $at 1 4 }
                & $put ($at + $field) $name 4
                $text = [Text.Encoding]::ASCII.GetBytes($dlls[$index])
                [Array]::Copy($text, 0, $image, (& $stored $name), $text.Length)
                $name += $text.Length + 1
            }
        }
        , $image
    }
    # The version block of a Windows program: numbers, then text at aligned places.
    function New-VersionBlock([string]$File = '1.2.3', [string]$Product = '1.2.3', [int]$FileBuild = 0, [int]$ProductBuild = 0,
        [int]$MajorMinor = 0x10002, [int]$Fix = 3) {
        $wide = { param([string]$Text) [Text.Encoding]::Unicode.GetBytes($Text) }
        $numbers = foreach ($value in $MajorMinor, ($Fix * 65536 + $FileBuild), $MajorMinor, ($Fix * 65536 + $ProductBuild)) { [BitConverter]::GetBytes([uint32]$value) }
        [byte[]]((& $wide "VS_VERSION_INFO`0`0") + @(0xbd, 0x04, 0xef, 0xfe, 0, 0, 1, 0) + $numbers +
            (& $wide "FileVersion`0`0$File`0ProductVersion`0$Product`0"))
    }
    $plain = New-PeImage 'KERNEL32.dll'
    $file = New-TestFile 'image.exe' $plain
    Assert-Amd64Image $file
    Assert-Rejected 'A 32-bit program' { Assert-Amd64Image (New-TestFile 'image.exe' (New-PeImage 'KERNEL32.dll' -Machine 0x14c)) }
    foreach ($case in @('an ordinary program', $true, (New-PeImage 'KERNEL32.dll')),
        @('a delay-loaded system DLL', $true, (New-PeImage 'KERNEL32.dll' 'USER32.dll')),
        @('a Visual C++ runtime', $false, (New-PeImage @('KERNEL32.dll', 'VCRUNTIME140.dll'))),
        @('a delay-loaded runtime', $false, (New-PeImage 'KERNEL32.dll' 'MSVCP140.dll')),
        @('no import table', $false, (New-PeImage)),
        @('an import table outside the file', $false, (New-PeImage 'KERNEL32.dll' -ImportTable 0x5000))) {
        $file = New-TestFile 'image.exe' $case[2]
        if ($case[1]) { Assert-StaticRuntime $file } else { Assert-Rejected "A program with $($case[0])" { Assert-StaticRuntime $file } }
    }
    Assert-WindowsVersion (New-TestFile 'image.exe' ([byte[]]($plain + (New-VersionBlock)))) '1.2.3' 'The test program'
    # In 1.0.1 the four version words and the preceding structure version
    # all have the same value. A search can land one word too early.
    $same = @{ File = '1.0.1'; Product = '1.0.1'; MajorMinor = 0x10000; Fix = 1 }
    $valid = New-VersionBlock @same
    Assert-WindowsVersion (New-TestFile 'image.exe' ([byte[]]($plain + $valid))) '1.0.1' 'The test program'
    $wrong = New-VersionBlock @same -ProductBuild 1
    Assert-Rejected 'Overlapping version words with a wrong product build' {
        Assert-WindowsVersion (New-TestFile 'image.exe' ([byte[]]($plain + $wrong))) '1.0.1' 'The test program'
    }
    foreach ($block in (New-VersionBlock -File '1.2.3.0'), (New-VersionBlock -Product '1.2.4'), (New-VersionBlock -FileBuild 1),
        (New-VersionBlock -ProductBuild 1), [byte[]]@(0)) {
        Assert-Rejected 'A program with another version' { Assert-WindowsVersion (New-TestFile 'image.exe' ([byte[]]($plain + $block))) '1.2.3' 'The test program' }
    }
    Write-Host 'PASS programs have to be 64-bit, self-contained and of this release'

    # The application carries Help, and Setup lists exactly the files that it installs.
    $carried = foreach ($name in $names) { [IO.File]::ReadAllBytes((Join-Path $source $name)) }
    $application = New-TestFile 'kinochest.exe' ([byte[]]($plain + (New-VersionBlock) + $carried))
    Assert-Application $application $source '1.2.3'
    [IO.File]::WriteAllText($topic, 'a later text')
    Assert-Rejected 'An application with another Help' { Assert-Application $application $source '1.2.3' } 'Help/topic.html'
    [IO.File]::WriteAllText($topic, 'content of topic.html')
    $payload = New-TestFolder 'payload'
    Copy-Documents $source $payload
    Copy-Item -LiteralPath $application -Destination $payload
    $list = Join-Path $area 'manifest.txt'
    Assert-Rejected 'A payload without the uninstaller' { Write-Manifest $source $payload $list } 'Unexpected files'
    $null = New-TestFile "payload/$UninstallerName" 'uninstaller'
    $files = Write-Manifest $source $payload $list
    $lines = [IO.File]::ReadAllText($list).TrimEnd("`n") -split "`n"
    if ($files.Count -ne 12 -or $lines.Count -ne 12 -or ($lines -clike '*private*')) { throw "Wrong list of installed files: $lines" }
    [long]$bytes = 0
    foreach ($line in $lines) {
        if ($line -cnotmatch '^([0-9a-f]{64})  (\S.*)$') { throw "Unexpected line in the list: $line" }
        $item = Get-Item -LiteralPath (Join-Path $payload $Matches[2])
        if ((Get-FileHash -LiteralPath $item.FullName).Hash -ne $Matches[1]) { throw "Wrong digest: $line" }
        $bytes += $item.Length
    }
    if ($files.Bytes -ne $bytes) { throw 'Wrong size of the installed files.' }
    foreach ($entry in $InstalledDocuments.GetEnumerator()) {
        if ([IO.File]::ReadAllText((Join-Path $payload $entry.Key)) -cne "content of $($entry.Value)") { throw "Wrong content in $($entry.Key)." }
    }
    $null = New-TestFile 'payload/data/keys.axn2' 'private'
    Assert-Rejected 'A payload with a private file' { Write-Manifest $source $payload $list } 'Unexpected files'
    Remove-Item -LiteralPath (Join-Path $payload 'data') -Recurse
    # Setup names each file outside Help itself. The names have to be the same.
    $script = Get-Content -LiteralPath installer/KinoChest.nsi -Raw
    $packed = @([regex]::Matches($script, '"payload\\([^"*]+)"') | ForEach-Object { $_.Groups[1].Value.Replace('\', '/') })
    $expected = @('kinochest.exe', $UninstallerName, 'KCW_Help.html') + @($InstalledDocuments.Keys)
    if (Compare-Object $packed $expected -CaseSensitive) { throw "Setup packs other files: $($packed -join ', ')" }
    if (([regex]::Matches($script, 'File "payload\\Help\\\*"')).Count -ne 1) { throw 'Setup has to pack the Help folder once.' }
    Write-Host 'PASS Setup lists exactly the files that it installs'

    # Nothing about a downloaded release may be trusted before its signature has been checked.
    $verify = Join-Path $root '.github/workflows/verify-release.ps1'
    $download = New-TestFolder 'download'
    $check = {
        param([string]$Version = '1.2.3', [string]$Publisher = ('a' * 64))
        & $verify -Directory $download -Version $Version -PublisherSha256 $Publisher -Destination (Join-Path $area 'unpacked')
    }
    Assert-Rejected 'An empty release' $check 'nothing else'
    $setup = New-TestFile 'download/KinoChest-1.2.3-Windows-x64-Setup.exe' ''
    Assert-Rejected 'An empty Setup' $check 'Unexpected release entry'
    [IO.File]::WriteAllBytes($setup, $plain)
    Assert-Rejected 'An unsigned Setup' $check 'ignature'
    Assert-Rejected 'Another version' { & $check -Version '1.2.4' } 'Unexpected release entry'
    Assert-Rejected 'A version that is a path' { & $check -Version '../1.2.3' }
    Assert-Rejected 'A publisher without a fingerprint' { & $check -Publisher 'publisher' }
    $extra = New-TestFile 'download/extra.txt' 'extra'
    Assert-Rejected 'A release with another file' $check 'nothing else'
    Remove-Item -LiteralPath $extra
    Remove-Item -LiteralPath $setup
    $null = New-Item -ItemType Directory -Path $setup
    Assert-Rejected 'A folder in place of Setup' $check 'Unexpected release entry'
    if (Test-Path -LiteralPath (Join-Path $area 'unpacked')) { throw 'The check unpacked a release that it had to reject.' }
    Write-Host 'PASS a release without a trusted signature is never unpacked'
} finally {
    Remove-Item -LiteralPath $area -Recurse -Force
}
