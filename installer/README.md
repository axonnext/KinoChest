# KinoChest Setup 1.0.0

[Project overview](../README.md) · [Uninstaller](../uninstaller/README.md) · [Windows checks](../docs/WINDOWS-VERIFICATION.md) · [Build and signing notes](../packaging/SIGNING.md)

KinoChest is free software under the [GNU General Public License, version 3](../LICENSE) (GPL-3.0-only). Slint provides the desktop interface. KinoChest uses AXON Next for its settings, keys, library catalogues and exports. In the application, choose **Help → About KinoChest** for credits.

## Windows installation

Run `KinoChest-1.0.0-Windows-x64-Setup.exe` from the intended user's Windows desktop. Approve the administrator prompt. If Setup cannot identify the desktop account on a first installation, it stops. Sign in as the intended user and run Setup again from that desktop.

Setup carries KinoChest, its offline Help and the uninstaller. It installs them in the system's 64-bit Program Files folder under KinoChest, registers the app in Installed apps and creates a desktop shortcut. The KinoChest folder on the Start menu has **KinoChest**, **Uninstall KinoChest** and **Help**. The last page offers **Open KinoChest** after a successful installation, update or repair. The checkbox starts unchecked. Select it before choosing **Finish** if you want KinoChest to open immediately. Silent setup leaves KinoChest closed. Choose **Library → Add Library…** to add a video folder.

Each installation belongs to one Windows account, which can manage multiple libraries. Setup grants the interactive Windows account access to the contents of settings.axn2 and the data directory. Administrators and SYSTEM retain access. The executable, installer records and resources remain protected. The installation records the owning account in KinoChest.owner. Keep this file in place. Updates and repairs retain the existing owner. Run the application as that account.

| Relative path | Purpose |
|---|---|
| kinochest.exe | Windows x64 application |
| Uninstall KinoChest.exe | The [uninstaller](../uninstaller/README.md) |
| KinoChest-GPLv3.txt | Full text of the GNU General Public License, version 3 |
| THIRD-PARTY-NOTICES.txt | Notices for third-party components |
| settings.axn2 | Preferences and library locations |
| data\\catalogue | The catalogue: one readable AXON Next document per library |
| data\\keys.axn2 | API credentials, stored in readable text |
| data\\media_catalog.axn2 | Default catalogue export when created |
| data\\posters | Artwork cache |
| data\\kinochest.lock | Library writer lock |
| resources\region-codes.axn2 | AXON Next region reference table |
| resources\LICENSE-UNICODE.txt | Unicode licence and attribution |
| KCW_Help.html | Desktop Help home page |
| Help | Individual topic pages, screenshots, style sheets and scripts |

Choose **KinoChest → Help** on the Start menu or open `KCW_Help.html` beside `kinochest.exe`. Choose a topic on the home page to open its own page. The guide works offline. If you copy it elsewhere, keep the home page and the entire `Help` folder together.

## Working through Setup

The welcome page reflects the detected installation. On a first installation or upgrade, Setup goes straight to system checks. It checks the available disk space for staging in both the temporary folder and Program Files, the destination, the owning account and possible library locks. The estimate covers program files, with a small allowance for file-system overhead. Select **Next** to start the checks. If Setup reports an active lock, close KinoChest in every Windows account and choose **Check again**. For an access error, check the reported file and Windows permissions.

On a first installation, review the library information. On an update, Setup goes straight from the checks to the version and folder confirmation. The detailed progress page shows the files as they are unpacked and checked. The results page gives a count of written and unchanged program files. Use **Copy details** to copy the report to the clipboard. It contains no API key values. If you selected **Open KinoChest**, Setup verifies the installed files and asks the library owner’s Windows desktop to open the application. If the desktop is unavailable, open KinoChest later from its shortcut. Verification and shortcut maintenance do not offer to start the application.

## Updating in place

Close KinoChest and run the newer installer. **Update KinoChest** shows the installed and new versions. Review the checks and select **Update**. You can also use `/S` for an unattended update. The installer checks the version and installation location again before making changes.

Running Setup again on the current release offers maintenance options. Setup stops if the installed version is newer.

If an update fails, Setup restores moved files where it can do so safely. If another file now occupies a backup’s destination, Setup keeps that file and the backup, reports incomplete recovery and continues restoring the remaining files. Keep the `.KinoChest-transaction` folder until you have recovered the original files. Setup leaves files outside its manifest alone.

If a file appears at the destination while Setup is installing an individual file, Setup stops and leaves that file in place. When rolling back, Setup checks the contents of each file it installed. If a file has changed in the meantime, Setup preserves the changed copy and the original backup. A file that has already disappeared leaves room to restore the original.

Before completing the installation, Setup compares every program file and any transfer instructions it just created with their recorded SHA-256 digests. It leaves pre-existing transfer instructions alone. If a replacement prevents a complete rollback, keep the reported recovery folders and compare both copies before retrying.

Setup replaces the changed executable, uninstaller, Help and bundled resources in the existing 64-bit Program Files folder. It checks the SHA-256 digests, retains identical program files and refreshes the installation record, Windows registration and shortcuts. It keeps the existing owner, settings, data and access permissions. If settings or the data folder were already missing, the report explains how to run Repair afterwards. Repair can recreate missing locations. Restore lost library contents from a backup.

Setup checks the registration and installation record even when the executable is missing. An unreadable executable requires confirmation. A newer installed version blocks a downgrade. Settings and library files alone do not count as an installed program.

## Checking and repairing

Run the matching Setup again to open **Maintain KinoChest**. The three choices have different effects.

| Choice | Result |
|---|---|
| Repair program and Help | Replaces missing or changed program files, refreshes Setup records, registration and shortcuts, and validates the installed files. |
| Check installed files | Counts missing, changed and unreadable files and lists as many names as fit in the report. No repairs occur. |
| Restore shortcuts only | Verifies the program, then recreates the desktop and Start menu links. If verification fails, choose Repair first. |

Setup checks for a running instance before updating the program. The Start menu Help shortcut opens `KCW_Help.html`.

To check a current installation, run Setup for the same version and choose **Check installed files**. Use the same Setup package that installed the program. Setup checks the installation marker and the SHA-256 digest of every program file, including the uninstaller and each Help page and image. The check leaves your files unchanged. Go back and choose Repair, or reopen Setup and select Repair after completing the check. Setup stops if the `resources` or `Help` folder is redirected or a transaction needs recovery.

Setup rejects downgrades and checks the registered version even if the executable is missing. It rolls back replacements on handled file errors. An interrupted installation can leave `.KinoChest-transaction` in the program folder. Keep the entire folder until you have checked both `old` and `new`. The first contains original files that Setup could not restore. The second can contain a later copy if its usual location was taken again during recovery. Empty installation folders left by a failed first attempt can be reused. If Windows could not finish registration or shortcuts, resolve the error and run Setup again.

Setup never removes KinoChest. The [uninstaller](../uninstaller/README.md) that it installs is a program of its own. It removes everything related to KinoChest and leaves your movie and television files untouched.

## Checking the library after an update

After the scan and daily ratings check finish, choose **Library → Find Unmatched…**. This checks movies and TV episodes together in the open library. The public IMDb download is about 240 MB for movies alone or up to about 300 MB when TV episodes are included. It requires no API key. KinoChest compares titles locally, sends no filenames to IMDb and discards the downloads. When checking unmatched TV episodes, KinoChest keeps a temporary copy of the compressed title list in the data folder. It removes the copy when the check ends, even if you cancel. To stop the search, choose **Library → Cancel Match Search**.

In **Review Matches**, check each suggested title and year. For **Check spelling**, compare the filename with the proposed episode on IMDb before selecting the row. For television, also check the season and episode number. KinoChest verifies the episode against the IMDb series or miniseries listing and keeps episode and series ratings separate. **Apply Selected** saves only the files you tick. Approving one episode leaves the other episodes untouched.

**Library → Find Matches and Ratings…** also checks for missing ratings on previously matched episodes, downloading each required IMDb file once. Use **Library → Cancel IMDb Search** to stop it. A completed search saves verified missing ratings automatically. Cancelling the subsequent review leaves those ratings intact. For ratings alone, choose **Library → Find Missing Episode Ratings…**.

## Building

Setup and the uninstaller are native x64 programs. To build Setup on Windows, install the [build tools](../README.md#build-from-source) and 7-Zip, open PowerShell 7 in the repository root and run

```powershell
$compiler = ./.github/workflows/prepare-nsis.ps1
./installer/build.ps1 -CompilerPath $compiler
```

`prepare-nsis.ps1` downloads NSIS 3.13 and its 64-bit resources and checks both downloads. If a suitable NSIS is already on your PATH, run `./installer/build.ps1` directly.

| File | Purpose |
|---|---|
| [build.ps1](build.ps1) | Builds KinoChest, the uninstaller and Setup |
| [package.ps1](package.ps1) | The list of installed files, the release number and the checks of each program |
| [pe-image.ps1](pe-image.ps1) | Reads the architecture and imports of a program without running it |
| [KinoChest.nsi](KinoChest.nsi) | Setup’s pages and steps |
| [wizard.nsh](wizard.nsh) | The look and rules that Setup and the uninstaller share |
| [engine](engine) | The Rust program that checks, installs, updates and repairs the files |

The script takes the release number from the Windows resources and checks that the application and both engines have the same one. It builds the uninstaller first, then the application, and takes each program from Cargo’s own report of the build. It gathers both programs, the licences, the region table and Help, and checks that KinoChest contains the same Help files. It writes the SHA-256 digest of every file into a list that Setup carries, and Setup’s engine works from that list. A program for another architecture, another version or an NSIS warning stops the build. Setup is saved in `target\installer` only after everything has succeeded.

On Linux, install MinGW-w64, NSIS 3.12 or newer with the amd64 Unicode resources and PowerShell 7, and add `-Target x86_64-pc-windows-gnu`.

Test Setup’s engine with `cargo test --locked --manifest-path installer/engine/Cargo.toml` and the packaging with `./tests/check-release-inputs.ps1`. The [signing notes](../packaging/SIGNING.md) describe signed releases. An ordinary build is unsigned.

Before opening the catalogue, KinoChest checks for a pending Setup transaction and confirms that the data folder is present and local to the installation. A linked lock file or installation record stops startup. The application leaves an interrupted Setup transaction in place for recovery.

A repair preserves the chosen library. So does installing over a library that you restored from a backup. Running Setup from a folder containing an unrelated executable cannot change the recorded source during either operation.

## Deployment

From an elevated command prompt, run `KinoChest-1.0.0-Windows-x64-Setup.exe /S` for silent installation. For silent removal, see the [uninstaller](../uninstaller/README.md#unattended-use). Setup always selects the system's 64-bit Program Files folder, including when a directory override is supplied. Use an interactive desktop account for the first installation.

Use `KinoChest-1.0.0-Windows-x64-Setup.exe /S /VERIFY` for a read-only file check against this package. Exit code 0 indicates success and 4 indicates differences. A silent install refuses to replace an unversioned executable. Run Setup interactively to review that case.

Other exit codes include 10 if Setup or the uninstaller is already running, 11 for unsupported architecture, 12 for registration mismatch, 13 for a downgrade, 14 for an installation change or unknown version requiring review, 15 for a page creation failure, 16 for a failed readiness check, 20 for a file operation failure, 21 for registration or shortcut failure and 23 for a failed final check. NSIS may return other codes for cancellation or startup errors.

## Windows checks

Use disposable data to verify installation as a standard desktop user with administrator approval. Test Finish with the default unchecked box and confirm the program stays closed. Repeat with **Open KinoChest** selected and confirm it opens once as the library owner without elevation. Check both states again after an update and repair. Check that a first installation stops if Setup cannot identify the desktop account. Check that a first launch uses the installation folder and that an update preserves the settings and contents of `data`. Confirm that a normal user can save settings and keys, save the catalogue and export it without elevation. Check that another standard account cannot read the credentials. Test interrupted saves and repair. Check the desktop shortcut, the three Start menu entries and Windows Installed apps. The uninstaller has [checks of its own](../uninstaller/README.md#windows-checks).

Disconnect from the network, choose **KinoChest → Help** on the Start menu and follow a home page link to a topic with a screenshot. Remove a topic file in the test installation, confirm that **Check installed files** identifies it, then repair and reopen the topic.
