# Windows release signing and verification

[Project overview](../README.md) · [Setup guide](../installer/README.md) · [Windows checks](../docs/WINDOWS-VERIFICATION.md)

## Why ordinary builds are unsigned

Ordinary Windows builds produce an unsigned Setup for testing. Windows shows an unknown publisher when it starts, and SmartScreen can ask you to choose **More info → Run anyway**. Production signing uses a separate, protected workflow for approved builds. The trusted signing key stays outside the source tree and ordinary CI jobs.

## Build and release paths

For a push, pull request or unsigned manual build, look for the `kinochest-windows-x64-setup` artifact in the Windows workflow. Its ZIP wrapper contains the setup executable. Setup carries KinoChest, its offline Help, the uninstaller, the region table, the notices and the licences.

The verified Actions artifact `kinochest-signed-x64-setup` contains a single Authenticode-signed and timestamped setup executable. The application, the uninstaller and the engines that both wizards use are also signed and timestamped. A maintainer can attach the verified Setup to a GitHub Release separately.

For a downloadable release, provide the complete corresponding source for that build alongside the binary at no additional charge. Include the build scripts, interface definitions and required dependency sources. The signed binary alone does not contain that source.

## Prepare the native x64 compiler

From the repository root, run `./tests/check-release-inputs.ps1` in PowerShell 7 before submitting a source update. It checks that every file of the build is there, that the versions agree, that both workflows publish nothing but Setup, and that the packaging scripts reject wrong versions, unexpected files, 32-bit programs and unsigned releases. `.cargo/config.toml` must link the C runtime statically for `x86_64-pc-windows-msvc`.

The Windows build uses NSIS 3.13 with the `amd64-unicode` target. The standard Windows distribution needs additional x64 resources. With 7-Zip in its standard Program Files directory, prepare an isolated compiler with the same steps as CI.

```powershell
# PowerShell 7, from the repository root.
$compiler = ./.github/workflows/prepare-nsis.ps1
./installer/build.ps1 -CompilerPath $compiler
```

The [build script](../installer/build.ps1) runs Cargo for the application and both engines and takes each program from Cargo’s own report of that run. It never packages an executable that was left in the source or build folders. It checks the architecture, the version and the imports of each program without running it. A 32-bit program, another version or an import of a Visual C++ runtime DLL stops the build. It also checks that the application contains exactly the Help files that Setup installs, and it treats every NSIS warning as an error.

The [compiler preparation script](../.github/workflows/prepare-nsis.ps1) verifies SHA-256 digests before extracting the NSIS 3.13 Windows distribution from Chocolatey and the matching Windows x64 stubs and plug-ins from Debian’s `nsis-common` package. Debian’s main archive removes a package version once a newer one replaces it, so the script then downloads the same file from its permanent copy on `snapshot.debian.org`. Neither package installer runs. To prepare a signing machine offline, supply a new administrator-controlled directory with `-Destination` and a folder containing `nsis.install.3.13.0.nupkg` and `nsis-common_3.13-1_all.deb` with `-PackageDirectory`. Keep copies of both packages under the project’s control for this purpose. The script checks the same digests whichever source you use. Put the directory containing the returned `makensis.exe` first on the signing runner’s PATH. Keep compiler provisioning separate from the protected signing job.

## One-time configuration

1. Protect the default branch, including the installer recipe, the workflows and their verification scripts. Restrict the `windows-signing` environment to that branch, require an independent reviewer and prevent self-approval.
2. Restrict the `kinochest-signing` runner group to `.github/workflows/sign-windows.yml` at the protected branch. Provision isolated Windows runners with PowerShell 7, Windows SDK SignTool on PATH, 7-Zip in its standard Program Files directory, the native x64 NSIS 3.13 toolchain described above and an Actions runner supporting Node 24. They need no Rust toolchain. Keep the packaging tools and their directories under administrator control. Keep this group unavailable to normal CI and pull requests. Leave signing disabled if those restrictions are unavailable.
3. Use a publicly trusted code-signing certificate in the runner account’s `CurrentUser\My` store. Its hardware-backed, non-exportable key must support unattended Authenticode signing. Put its 40-character SHA-1 thumbprint in the `windows-signing` environment variable `SIGNING_CERT_SHA1`. SignTool uses this value to select the certificate. File digests use SHA-256.
4. Independently confirm the SHA-256 fingerprint of the publisher’s DER certificate. Set the repository Actions variable `RELEASE_SIGNER_SHA256` to those 64 hex characters without separators. Publish the same fingerprint through an authenticated channel separate from the downloads. Update both pins when rotating the certificate. Never put a private key in source, CI variables or artifacts.

## Release

Work through the [Windows checks](../docs/WINDOWS-VERIFICATION.md) with an unsigned build first. Then dispatch the Windows workflow from the protected default branch and enable `sign_release`. Review the commit before authorising the protected signing job.

The build uploads the tested setup executable. The signer checks its SHA-256 digest and unpacks the application and both engines with 7-Zip. It runs `build.ps1` from the approved commit with these programs instead of Cargo. Each program is signed and timestamped as soon as it is ready: the engine of the uninstaller, the uninstaller, the application, the engine of Setup and Setup itself. Setup’s list of digests is written after its programs are signed. The signer then compares that list with the tested one. Only the application and the uninstaller may differ. The signing worker never launches the downloaded Setup or anything in it.

A fresh hosted Windows runner checks the signed Setup against the expected publisher, timestamp and hash. It unpacks Setup, verifies the signature of every program inside, compares each installed file with the list that Setup carries, then tests installation, repair and uninstallation. Only setup executables pass between jobs as artifacts. See the [Windows workflow](../.github/workflows/windows.yml) and [signing workflow](../.github/workflows/sign-windows.yml).

## Verify a downloaded release

On Windows, open the downloaded setup file’s **Properties → Digital Signatures**, select its signature, and open **Details**. Check the signature status and timestamp. Compare the signer’s certificate fingerprint with the value provided by the publisher through an independent channel. In PowerShell 7, these commands display the signature status, signer and SHA-256 fingerprint.

```powershell
$sig = Get-AuthenticodeSignature -LiteralPath '.\KinoChest-1.1.2-Windows-x64-Setup.exe'
$sig | Select-Object Status, StatusMessage, SignerCertificate, TimeStamperCertificate
if ($sig.Status -ne 'Valid' -or !$sig.TimeStamperCertificate) { throw 'Expected a valid timestamped signature.' }
$sig.SignerCertificate.GetCertHashString([Security.Cryptography.HashAlgorithmName]::SHA256)
```

For an unsigned release, compare the SHA-256 digest that GitHub shows beside the file under **Assets** with the digest of your download.

```powershell
(Get-FileHash -LiteralPath '.\KinoChest-1.1.2-Windows-x64-Setup.exe' -Algorithm SHA256).Hash
```
