# SPDX-License-Identifier: GPL-3.0-only
# Checks on the two executables that Setup ships. Each image is read as data
# and never run. installer/build.ps1 and tests/check-release-inputs.ps1 load
# this file.

function Assert-Amd64Image([string]$Path) {
    $item = Get-Item -LiteralPath $Path -Force
    if ($item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "Expected a regular x64 file at $Path."
    }
    $reader = [IO.BinaryReader]::new([IO.File]::OpenRead($item.FullName))
    try {
        $stream = $reader.BaseStream
        if ($stream.Length -lt 64 -or $reader.ReadUInt16() -ne 0x5a4d) { throw "Invalid PE image at $Path." }
        $stream.Position = 0x3c
        $offset = $reader.ReadUInt32()
        if ($offset -gt ($stream.Length - 26)) { throw "Invalid PE offset at $Path." }
        $stream.Position = $offset
        if ($reader.ReadUInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne 0x8664) {
            throw "Expected an AMD64 image at $Path."
        }
        $stream.Position = $offset + 24
        if ($reader.ReadUInt16() -ne 0x20b) { throw "Expected a PE32+ image at $Path." }
    } finally {
        $reader.Dispose()
    }
}

# Every DLL an image names, from its import table and its delay-load table.
# Each table, descriptor and name must lie within one section's data in the
# file. Every Windows program imports from KERNEL32 at least, so an image
# without an import table can't be checked and is rejected.
# Call after Assert-Amd64Image, which establishes a PE32+ image.
function Get-ImageImports([string]$Path) {
    $image = [IO.File]::ReadAllBytes((Get-Item -LiteralPath $Path -Force).FullName)
    $fail = { param([string]$What) throw "Invalid $What at $Path." }
    $u16 = {
        param([long]$At)
        if ($At -lt 0 -or $At + 2 -gt $image.Length) { & $fail 'PE headers' }
        [long][BitConverter]::ToUInt16($image, $At)
    }
    $u32 = {
        param([long]$At)
        if ($At -lt 0 -or $At + 4 -gt $image.Length) { & $fail 'PE headers' }
        [long][BitConverter]::ToUInt32($image, $At)
    }
    $header = & $u32 0x3c
    $sectionCount = & $u16 ($header + 6)
    $optionalSize = & $u16 ($header + 20)
    $optional = $header + 24
    if ($optionalSize -lt 112 -or $sectionCount -lt 1 -or
        $optional + $optionalSize + 40 * $sectionCount -gt $image.Length) {
        & $fail 'PE headers'
    }
    $sections = @(foreach ($index in 0..($sectionCount - 1)) {
        $entry = $optional + $optionalSize + 40 * $index
        $virtualSize = & $u32 ($entry + 8)
        $rawSize = & $u32 ($entry + 16)
        [pscustomobject]@{
            Address = & $u32 ($entry + 12)
            # Only data stored in the file counts. A zero virtual size means
            # the stored size.
            Size = $(if ($virtualSize) { [Math]::Min($virtualSize, $rawSize) } else { $rawSize })
            Pointer = & $u32 ($entry + 20)
        }
    })
    # The file offset of $Length bytes at a relative virtual address.
    $offsetOf = {
        param([long]$Rva, [long]$Length, [string]$What)
        foreach ($section in $sections) {
            if ($Rva -ge $section.Address -and $Rva + $Length -le $section.Address + $section.Size) {
                $at = $Rva - $section.Address + $section.Pointer
                if ($at + $Length -le $image.Length) { return $at }
            }
        }
        & $fail $What
    }
    $nameAt = {
        param([long]$Rva)
        $at = & $offsetOf $Rva 1 'import name'
        $end = [Array]::IndexOf($image, [byte]0, [int]$at)
        if ($end -le $at -or $end - $at -gt 255) { & $fail 'import name' }
        $null = & $offsetOf $Rva ($end - $at + 1) 'import name'
        [Text.Encoding]::ASCII.GetString($image, [int]$at, [int]($end - $at))
    }
    # PE32+ keeps the number of data directories at offset 108 of the
    # optional header and the directories from offset 112, 8 bytes each.
    $directories = & $u32 ($optional + 108)
    $directory = {
        param([int]$Index)
        if ($Index -ge $directories -or 112 + 8 * ($Index + 1) -gt $optionalSize) { return 0 }
        & $u32 ($optional + 112 + 8 * $Index)
    }
    $imports = [Collections.Generic.List[string]]::new()
    # Import directory, entry 1. Each 20-byte descriptor holds its DLL
    # name's address at offset 12. A zero name ends the table.
    $table = & $directory 1
    if (!$table) { & $fail 'import table' }
    for ($count = 0; ; $count++) {
        if ($count -ge 4096) { & $fail 'import table' }
        $at = & $offsetOf ($table + 20 * $count) 20 'import table'
        $name = & $u32 ($at + 12)
        if (!$name) { break }
        $imports.Add((& $nameAt $name))
    }
    if (!$imports.Count) { & $fail 'import table' }
    # Delay-load directory, entry 13. Each 32-byte descriptor holds its
    # attributes first and its DLL name's address at offset 4. A 64-bit
    # image uses only relative addresses, marked by attribute 1.
    $table = & $directory 13
    if ($table) {
        for ($count = 0; ; $count++) {
            if ($count -ge 4096) { & $fail 'delay-load table' }
            $at = & $offsetOf ($table + 32 * $count) 32 'delay-load table'
            $name = & $u32 ($at + 4)
            if (!$name) { break }
            if (!((& $u32 $at) -band 1)) { & $fail 'delay-load table' }
            $imports.Add((& $nameAt $name))
        }
    }
    $imports
}

# Windows does not include the Visual C++ Redistributable. Both executables
# link the C runtime statically (.cargo/config.toml and the helper's rustc
# options), so reject any image that still imports a Visual C++ runtime DLL,
# directly or when first used.
function Assert-StaticRuntime([string]$Path) {
    $runtime = @(Get-ImageImports $Path | Where-Object { $_ -match '^(vcruntime|msvcp|concrt|vccorlib)\d' })
    if ($runtime.Count) {
        throw "$Path imports $($runtime -join ', '). Link the C runtime statically (target-feature=+crt-static)."
    }
}
