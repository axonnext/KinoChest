# KinoChest 1.1.4 on Windows

[Project overview](../README.md) · [Setup guide](../installer/README.md) · [Uninstaller](../uninstaller/README.md) · [Build and signing notes](../packaging/SIGNING.md)

Run Setup on a disposable Windows 10 or 11 x64 system and approve the administrator prompt. Launch KinoChest from the Start menu. Run the source checks below from a separate checkout of the same version.

These are verification instructions. A cross-build or a run on Linux does not verify the administrator prompt, the Start menu, the Recycle Bin or the default player. Record each check separately. Use a virtual machine with a restore point, copies of a few videos and invented file names.

## Run the source checks

Open a standard, non-elevated **PowerShell 7** window in the repository root of a fresh checkout, with the [Windows build tools](../README.md#build-from-source) installed.

```powershell
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
./tests/check-release-inputs.ps1
cargo test --locked --all-targets
cargo test --locked --manifest-path installer/engine/Cargo.toml
cargo test --locked --manifest-path uninstaller/engine/Cargo.toml
```

The tests use synthetic files in the account’s temporary folder and a local server in place of the information services. They need no service keys and leave an installed copy of KinoChest alone.

The Windows workflow also installs, checks, repairs and uninstalls KinoChest with [test-installer.ps1](../.github/workflows/test-installer.ps1). That script changes the whole computer, so it only runs on a disposable GitHub-hosted runner.

## Check Setup

1. **First installation.** Run Setup from a standard account and approve the prompt with an administrator’s credentials. Check the pages, the version and the KinoChest picture. Leave **Open KinoChest** unticked on the last page and confirm that the app stays closed.
2. **What it installs.** Check for the desktop shortcut and a **KinoChest** folder on the Start menu with **KinoChest**, **Uninstall KinoChest** and **Help**. Open each one. Check that **KinoChest** appears in **Settings → Apps → Installed apps** with its icon, publisher and version.
3. **First launch.** Start KinoChest from the account that was signed in. Confirm that it opens without an administrator prompt and that it can save a setting. Sign in as another standard account and confirm that `settings.axn2` and `data` cannot be opened from there.
4. **Maintenance.** Run Setup again. Try **Check installed files**, delete a page from the `Help` folder, check again and choose **Repair program and Help**. Delete a shortcut and choose **Restore shortcuts only**. Settings, keys, catalogues and posters have to survive every step.
5. **Open files.** Leave KinoChest open and run Setup. Confirm that it asks you to close the app and that **Check again** continues afterwards.
6. **Update.** Install the previous release, add a library and run this Setup. Check both version numbers on **Update KinoChest** and confirm that the library, matches and watched marks are still there.

## Check the uninstaller

1. **From the Start menu.** Choose **Uninstall KinoChest**. Read the first page and the confirmation. Afterwards check that `%ProgramFiles%\KinoChest`, the desktop shortcut, the Start menu folder, a pinned taskbar icon and the entry in **Installed apps** are gone. Compare the videos in your test library with the originals.
2. **From Installed apps.** Install KinoChest again. Confirm that it starts with an empty library, then uninstall it through Windows Settings.
3. **Open app.** Leave KinoChest open and start the uninstaller. It has to ask you to close KinoChest and remove nothing until you do.
4. **File in use.** Open a poster from `data\posters` in a program that keeps the file open. Confirm that the uninstaller names what is in use, puts everything back and that KinoChest still starts.
5. **Video in the folder.** Put a test video in `data`. Confirm that the uninstaller names it and removes nothing until you have moved it.

## Check a library

1. **Add a library.** Choose **Library → Add Library…** and select a folder with movies, two seasons of a show, a sample and a file that is not a video. Compare the counts and the total size in the **Scan** window with the folder before you choose **Scan**.
2. **Keys.** Enter a key on the **Keys** tab of **Settings** and save it. Check that the library is looked up straight away. Enter a wrong key and confirm that the message names the service and never shows the key.
3. **Play.** Play a movie and an episode. Confirm that each opens in the default player for its kind of file and is marked as watched. Play a video whose kind of file has no program in Windows. Windows has to ask which one to use. Close its window without choosing. KinoChest has to say so and leave the mark alone. Choose **Reveal in Folder** and check that File Explorer opens the video’s folder. Rename a file in File Explorer and try to play it from an open page. The page has to follow the file or say that it is missing.
4. **Moves and renames.** Rename a watched movie and move a whole show to another folder while KinoChest is open. Read **Check library drive**, choose **Continue** and confirm that matches, ratings and watched marks came along. Repeat with KinoChest closed, and with a library on a USB stick formatted as exFAT or FAT32.
5. **Disconnected drive.** Disconnect a USB drive or network share that holds a library. Confirm that KinoChest keeps the catalogue. Reconnect it and check that the titles return.
6. **Delete.** Delete a movie that has a folder of its own, a movie in a shared folder and a whole show. Compare the question, including the number of other files in the folder, with what arrives in the Recycle Bin. Restore the files and rescan. Delete a video on a network share. The question has to say that Windows normally has no Recycle Bin there, and a file that Windows does not recycle has to stay.
7. **Export and import.** Export a catalogue to a local drive, to a network share and to a USB stick. Each has to finish without a warning. Change a few watched marks and import an export. Check the report of matched and skipped videos.

## Check the window and Help

1. **Display scaling.** Check the window at 100%, 125% and 150% scaling, in both appearances and both sizes, on the shelves and in List view. Move it between two monitors with different scaling.
2. **Long names.** Use a long folder name, a title with accents and a title in another alphabet. Confirm that nothing is cut off without a way to read it in full.
3. **Menu bar.** Open **Library**, move along to **Help** and back, then click **Settings** once. The Settings window has to open straight away. Check the menu bar in both appearances.
4. **Keyboard.** Go through the window with **Tab** and watch the outline. Paste a key in **Settings** with **Ctrl+V** and save it with **Enter**. Open a cover with **Enter**, open **Fix Match…** and leave each page with **Esc**. [Mouse and Keyboard](../Help/keyboard.html) lists the keys.
5. **Offline Help.** Disconnect from the network. Choose **Help → KinoChest Help** and **KinoChest → Help** on the Start menu. Follow a link to a page with a picture and enlarge it.
6. **About.** Choose **Help → About KinoChest**. Check the version, the credits and **Read GPLv3**.

Record the app version, the Windows build, the account type, the expected and observed results and any exact message. Mark checks you haven’t run as pending. Restore the snapshot after testing.
