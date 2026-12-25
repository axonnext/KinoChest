# KinoChest Uninstaller 1.1.2

[Project overview](../README.md) · [Setup guide](../installer/README.md) · [Windows checks](../docs/WINDOWS-VERIFICATION.md)

The uninstaller is a program of its own. [KinoChest Setup](../installer/README.md) carries it and installs it with KinoChest. It removes everything related to KinoChest from a Windows x64 computer. Setup installs, updates and repairs KinoChest and removes nothing.

## Uninstall KinoChest

Close KinoChest, then start the uninstaller in one of these two ways and approve the administrator prompt.

* Choose **KinoChest → Uninstall KinoChest** on the Start menu.
* Open **Installed apps** in Windows Settings and uninstall KinoChest there.

If the uninstaller is missing or damaged, run Setup and repair KinoChest first.

## What it removes

| Removed | Where it is |
|---|---|
| The application and its folders | `%ProgramFiles%\KinoChest` with everything in it |
| Settings and API keys | `settings.axn2` and `data\keys.axn2` |
| Library catalogues and watched history | `data\catalogue`, with the exports and recovery copies in `data` |
| Cached posters and other application data | The rest of `data` |
| Desktop and Start menu shortcuts | The shared desktop, KinoChest’s Start menu folder and its pinned icons |
| Registry entries and installation records | KinoChest’s entry in **Installed apps**, `KinoChest.install`, `KinoChest.owner` and `KinoChest.source` |

This cannot be undone. To keep your catalogues, settings or keys, [back them up](../REFERENCE.md#backups-and-pending-changes) in another folder first.

Your movie and television files remain untouched. They normally sit in folders of their own. If the uninstaller finds one in KinoChest’s folder, it names the file and stops until you have moved it. It uses KinoChest’s own list of [video files](../src/KinoChest/Core/video_files.rs).

A standalone copy of KinoChest in another folder is not part of the installation. Delete its folder yourself if you no longer need it. Windows removes pinned icons for the account that approves the uninstaller.

## If something is in use

The uninstaller first checks that KinoChest is closed in every Windows account. It then moves everything aside before it deletes anything. If another program has a file open, the uninstaller names the file or folder, puts everything back and stops. Close that program and run the uninstaller again.

If a file is taken again after that point, KinoChest is already gone. Windows deletes the file at the next restart, and the uninstaller says so. A running program cannot delete itself, so Windows also deletes the uninstaller’s own temporary copy at the next restart.

## Unattended use

From an elevated command prompt, run `"%ProgramFiles%\KinoChest\Uninstall KinoChest.exe" /S`. It removes everything without asking.

| Exit code | Meaning |
|---|---|
| 0 | KinoChest is gone, or was not there |
| 10 | Setup or another uninstaller is running |
| 12 | Windows lists KinoChest in another folder |
| 16 | KinoChest is open, or its folder holds a video |
| 20 | A file is in use. Nothing was removed |
| 22 | KinoChest is gone, but Windows still lists it in Installed apps |
| 3010 | KinoChest is gone. Restart Windows to delete the last files |

Like most uninstallers, it continues in a temporary copy and returns at once. To wait for the exit code, copy `Uninstall KinoChest.exe` to another folder, run the copy and add `_?=C:\Program Files\KinoChest` as the last argument, without quotation marks.

## Source and build

`Uninstaller.nsi` holds the pages. It shares its look with Setup through [wizard.nsh](../installer/wizard.nsh). `engine` is the Rust program that checks and deletes the folder. It takes no path. The folder is always KinoChest in the 64-bit Program Files folder, so nothing can point the elevated program at another one.

The [Setup build](../installer/README.md#building) compiles the uninstaller first and packs it into Setup.

## Windows checks

Use disposable data. After each removal, check that `%ProgramFiles%\KinoChest`, the desktop shortcut, the Start menu folder, a pinned taskbar icon and the entry in **Installed apps** are gone, and that the videos in a library folder are unchanged.

* Uninstall from the Start menu and from **Installed apps**.
* Leave KinoChest open and confirm that the uninstaller asks you to close it and that **Check again** continues afterwards.
* Keep a poster open in another program. Confirm that the uninstaller names what is in use and that the installation still works.
* Put a video in `data`. Confirm that the uninstaller names it and removes nothing until you have moved it.
* Install KinoChest again and confirm that it starts with an empty library.
