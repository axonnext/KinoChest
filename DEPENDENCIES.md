# KinoChest dependency review

[Project overview](README.md) · [Third-party notices](THIRD-PARTY-NOTICES.txt)

## Current Windows builds

Cargo downloads every library from [crates.io](https://crates.io) while it builds, in the version that `Cargo.lock` names, and checks the SHA-256 digest of each one. The complete offline copy supplies the locked registry sources in `dev/vendor`, and `dev/offline.toml` points Cargo at them. The repository on GitHub uses the registry directly. Neither version patches these libraries.

The Windows x64 MSVC and GNU builds use the same locked dependencies except for the target-specific Windows import library. The MSVC build of KinoChest and of both engines links the C runtime statically and needs no Visual C++ Redistributable. Windows Setup requires NSIS 3.12 or newer. The application has no built-in updater.

KinoChest reads and writes its own documents with serde_axon alone. Connections to TMDB, TVDb, OMDb and IMDb use the TLS library of Windows and its proxy settings. The release has no OpenSSL.

| Dependency scope | Libraries | Library versions | In more than one version |
|---|---:|---:|---:|
| Windows target, excluding procedural macros | 255 | 263 | 7 |
| Windows normal dependencies, including procedural macros | 310 | 321 | 9 |
| Windows normal and build dependencies | 326 | 337 | 9 |

Each version is counted once, however many libraries use it. Counts exclude KinoChest. The first row is what the linker chooses from. None of these counts measures how much code ends up in the program. The lockfile also records dependencies for Linux and for optional backends that a Windows build never uses.

## Direct dependencies

| Library | Version | What KinoChest uses it for |
|---|---|---|
| `slint` | 1.19.1 | The desktop interface |
| `serde_axon` | 1.2.0 | Catalogues, settings, keys and exports, and the services’ replies |
| `serde` | 1.0.230 | The records in those documents |
| `reqwest` | 0.13.5 | Requests to the information services |
| `image` | 0.25.10 | Decoding and scaling posters |
| `flate2` | 1.1.11 | Unpacking IMDb’s daily files |
| `regex` | 1.13.2 | Reading titles, seasons and episodes from file names |
| `icu_normalizer`, `unicase` | 2.4.0, 2.10.0 | Finding a title in any letter case and Unicode spelling |
| `walkdir` | 3.1.1 | Walking a library’s folder |
| `notify` | 9.0.1 | Watching the open library for moved and deleted files |
| `rayon-core` | 1.13.0 | Worker threads |
| `rfd` | 0.18.0 | Windows’ folder and file pickers |
| `open` | 5.4.5 | Opening videos and web pages on other systems, where KinoChest is built only for tests. On Windows it asks Windows itself. |
| `trash` | 5.4.2 | Moving files to the Recycle Bin |
| `slint-build`, `embed-resource` | 1.19.1, 3.0.12 | Compiling the interface, and the program’s icon and version |
| `sha2`, `toml` | 0.10.9, 1.2.3 | Tests of the lockfile, AXON files and Setup’s lists |

The engine of Setup uses `sha2` 0.11.3 to check files and `windows` 0.62.2 to open KinoChest from the desktop. The engine of the uninstaller has no dependencies.

## Why nine names have multiple versions

| Library | Versions | Requirements |
|---|---|---|
| `hashbrown` | 0.14.5, 0.16.1, 0.17.2 | indexmap and the font libraries use 0.17. clru, a cache in Slint, requires 0.16. rowan, which only the Slint compiler uses, requires 0.14. |
| `miniz_oxide` | 0.8.9, 0.9.1 | png requires 0.8. flate2 uses 0.9. |
| `walkdir` | 2.5.1, 3.1.1 | notify requires 2.5. KinoChest walks a library with 3.1. |
| `windows-sys` | 0.52.0, 0.61.2, 0.101.0 | winit 0.30 and glutin require 0.52. The file pickers, the clipboard and the network libraries use 0.61. notify and walkdir 3.1 use 0.101. |
| `windows-link` | 0.2.1, 0.101.0 | windows-core 0.62, windows-sys 0.61 and chrono use 0.2. The newer Windows libraries use 0.101. |
| `windows-result` | 0.4.1, 0.101.0 | windows-core 0.62 requires 0.4. windows-registry, which finds the proxy settings, requires 0.101. |
| `windows-strings` | 0.5.1, 0.101.0 | The same two libraries. |
| `smol_str` | 0.2.2, 0.3.7 | winit needs 0.2 in the program. The Slint compiler needs 0.3. |
| `syn` | 2.0.119, 3.0.10 | Procedural macros only. Neither version is part of the program. |

## How to reproduce the counts

Run the following from the repository root. Use `x86_64-pc-windows-gnu` to repeat the check for GNU builds. Count distinct names and versions after ignoring repeated references marked with an asterisk.

```sh
cargo tree --locked --target x86_64-pc-windows-msvc --edges normal,no-proc-macro --prefix none
cargo tree --locked --target x86_64-pc-windows-msvc --edges normal --prefix none
cargo tree --locked --target x86_64-pc-windows-msvc --edges normal,build --prefix none
```

The Windows workflow runs [check-duplicates.ps1](.github/workflows/check-duplicates.ps1). It rejects a library that newly comes in twice and an increase beyond the versions above. Fewer versions always pass. It also requires a licence text in [THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt) for every library in the program whose licence asks for one. The [regression tests](tests/check-dependencies.ps1) use made-up Cargo output. Use the `-Frozen` switch with a populated Cargo cache for an offline check.
