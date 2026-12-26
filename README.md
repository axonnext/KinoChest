<h1 align="center">
  <img src="Help/icon.png" alt="" width="104"><br>
  KinoChest
</h1>

<div align="center">

[![version 1.1.4](https://img.shields.io/badge/version-1.1.4-4c6ef5)](CHANGELOG.md)
[![Windows 10 and 11 x64](https://img.shields.io/badge/Windows-10%20%26%2011%20x64-3776ab)](docs/WINDOWS-VERIFICATION.md)
[![Rust 1.96 or newer](https://img.shields.io/badge/Rust-1.96%2B-dea584)](#build-from-source)
[![serde_axon 1.2.0](https://img.shields.io/badge/serde__axon-1.2.0-dea584)](https://crates.io/crates/serde_axon/1.2.0)
[![licence GPL-3.0-only](https://img.shields.io/badge/licence-GPL--3.0--only-blue)](LICENSE)

This is KinoChest for Windows. [KinoChest for Linux](https://github.com/axonnext/KCLinux) has its own repository.

</div>

You know the movie is on one of your drives. You remember the poster and half the cast, but the folder shows three hundred file names, and none of them looks familiar. The show you started last month is on another drive, and File Explorer can’t tell you which episode comes next.

KinoChest reads those folders and gives you shelves of covers. Open a movie to see its plot, ratings and technical details. Open a show to see its seasons and what you’ve watched so far. When you’re ready, **Play** opens the file in the player you already use.

Your videos stay where they are. KinoChest keeps a separate catalogue for each library, in text you can read. When you rename or move a video, it recognises the file and keeps your match and your watched mark.

## About the project

KinoChest is a free, open-source catalogue of movies and television shows for 64-bit Windows 10 and 11. It organises your videos and leaves playing them to your media player. Its desktop interface is built with [Slint](https://slint.dev/). Settings, service keys and catalogues use [AXON Next](https://github.com/axonnext/AXONNext).

Windows builds use an NSIS installer. See [Install on Windows](#install-on-windows) for downloads and setup. Setup and the uninstaller require Windows.

## Your movies and shows on shelves

Open **Movies** or **Television** in the sidebar and choose one genre, or **All** for a shelf per genre. **List** shows the same titles as compact rows. Search looks through the whole library, whatever you had open.

[![Shelf view with movies grouped by genre, a green bar on watched covers and the library’s size at the bottom](Help/pic-main.png)](Help/pic-main.png)

*Shelf view with invented titles. [Browse all 62 screenshots](docs/SCREENSHOTS.md).*

## What to watch next

Suppose you’re three episodes into a series and haven’t opened it for a month. **Continue Watching** lists every show you’ve started, each with the next episode you haven’t seen. A show’s page has a tab for each season, with a watched button on every episode.

| Pick up a series | Open a season |
| --- | --- |
| [![Continue Watching lists six shows, each with its next unwatched episode](Help/pic-resume-show.png)](Help/pic-resume-show.png) | [![A show’s page with season tabs, episode ratings, watched buttons and the selected file’s technical details](Help/pic-show.png)](Help/pic-show.png) |
| **Continue Watching** names the next episode of each show. | Mark one episode or the whole season as watched. |

## From file names to titles

* **Add Library…** looks through a folder first. It shows how many movies and episodes it found and how much space they take before it adds anything.
* **TMDB, TVDb and OMDb** supply titles, plots, genres and posters, using your own keys. IMDb ratings need no key.
* **Find Unmatched…** checks what the services missed against IMDb’s public lists. The comparison runs on your computer. You review the suggestions, and only the ones you tick are saved.
* **Fix Match** corrects one movie or a whole show. Search by title or paste an address or ID from IMDb, TVDb or TMDB.

| Review suggested matches | Correct one yourself |
| --- | --- |
| [![Review Matches with a movie and two episodes ticked, ready to apply](Help/pic-review-selected.png)](Help/pic-review-selected.png) | [![Fix Match offers the 1982 and 2011 versions of The Thing](Help/pic-fix-match.png)](Help/pic-fix-match.png) |

> [!IMPORTANT]
> **Delete…**, in a right-click menu, sends your video files to the Recycle Bin. If their folder holds no other videos to protect, the whole folder goes, with its subtitles and artwork. Read the question before you choose **Proceed**. Nothing else in KinoChest moves, renames or deletes your videos.

## Find it in KinoChest

| Question | Where to look |
| --- | --- |
| What should I watch tonight? | [Surprise Me](Help/pic-main.png) |
| Which episode comes next? | [Continue Watching](Help/pic-resume-show.png) |
| What did I add this month? | [Recently Added](Help/pic-recent-movies.png) |
| Which files did no service recognise? | [Unmatched](Help/pic-unmatched.png) |
| Which episodes have no rating? | [Missing Ratings](Help/pic-episode-gaps.png) |
| Is this copy HDR, and how large is it? | [Info → Technical Details](Help/pic-info.png) |
| What happened to a video I renamed? | [Check library drive](Help/pic-rename-question.png) |

## Install on Windows

Look for `KinoChest-1.1.4-Windows-x64-Setup.exe` under **Assets** on the [Releases page](https://github.com/axonnext/KinoChest/releases). If a release has yet to be published, signed-in testers can download `kinochest-windows-x64-setup` under **Artifacts** on a successful [Windows workflow run](https://github.com/axonnext/KinoChest/actions/workflows/windows.yml). Extract the workflow download and run the setup executable inside. Ordinary workflow builds are unsigned.

Sign in to the Windows account that will use KinoChest, run Setup and approve the administrator prompt. Setup checks the computer and installs KinoChest, its offline Help and its uninstaller in `%ProgramFiles%\KinoChest`. It creates a desktop shortcut and a **KinoChest** folder on the Start menu with **KinoChest**, **Uninstall KinoChest** and **Help**. Select **Open KinoChest** on the last page to start the app straight away. The box starts unchecked.

Then open **Settings**, enter your keys for [TMDB](https://www.themoviedb.org), [OMDb](https://www.omdbapi.com/apikey.aspx) and [TVDb](https://www.thetvdb.com/dashboard/account/apikey), and add a folder with **Library → Add Library…** on the menu bar. TMDB or OMDb is enough for movies. TVDb helps with television. Without any keys, KinoChest lists your videos by file name, and **Find Unmatched…** can still look them up on IMDb. **Help → KinoChest Help** explains how to get each key.

To update, run a newer Setup. Your settings, keys, catalogues and posters stay in place. Run the same Setup again to open **Maintain KinoChest**.

* **Repair program and Help** replaces missing or changed program files and restores shortcuts.
* **Check installed files** compares every installed program file, including Help and the uninstaller, with this Setup. It changes nothing.
* **Restore shortcuts only** checks the program before recreating the desktop and Start menu links.

To uninstall, close KinoChest and choose **Uninstall KinoChest** on the Start menu, or uninstall it from **Settings → Apps**. The [uninstaller](uninstaller/README.md) removes everything related to KinoChest: the application and its folders, settings and API keys, library catalogues and watched history, cached posters and other application data, shortcuts, registry entries and installation records. Your movie and television files remain untouched. To keep your catalogues or keys, [back them up](REFERENCE.md#backups-and-pending-changes) in another folder first.

See the [Setup guide](installer/README.md) for unattended installation and exit codes.

## Storage and privacy

An installed copy keeps its own files in `%ProgramFiles%\KinoChest`. It belongs to the Windows account that was signed in when you ran Setup. Other standard accounts can’t open its settings, keys or catalogues.

| File or folder | What it holds |
| --- | --- |
| `settings.axn2` | Your libraries and preferences |
| `data\catalogue` | One readable catalogue per library, with matches and watched marks |
| `data\keys.axn2` | Your service keys, in plain text |
| `data\posters` | Downloaded covers |

KinoChest sends a service only what it needs to look a title up, such as a title taken from a file name, a release year, an episode number or a title ID. Each service receives its own key. Your video files stay on your drives, and **Find Unmatched…** compares IMDb’s lists on your computer without sending any file names.

Choose **Library → Export Catalogue…** to back up the open library. An export includes folder names and viewing history, so keep it private. To back up every library, close KinoChest and copy `data\catalogue`. The application guide shows [what a catalogue looks like](REFERENCE.md#how-data-is-stored) and how to [restore a backup](REFERENCE.md#backups-and-pending-changes).

## Source layout

```text
src/KinoChest/
  Core/         Scanning, title lookups, catalogues, settings, posters and file checks
  ViewModels/   Screen state, selections, background jobs and user actions
  Controls/     Shared buttons, fields, dialogs, tabs, ratings and colours
  MainWindow/   Slint window, page layouts, splash screen, event loop and prompts
  main.rs       Application entry point and startup checks
Help/           The offline guide, together with KCW_Help.html
installer/      KinoChest Setup and the Windows packaging scripts
uninstaller/    The uninstaller, which Setup installs with KinoChest
tests/          Checks of the libraries, Help, Setup and the packaging scripts
```

[main.rs](src/KinoChest/main.rs) declares four Rust modules, one for each folder. The [core](src/KinoChest/Core/mod.rs) does the work on files, catalogues and services without using Slint. The [view models](src/KinoChest/ViewModels/mod.rs) keep the state behind each screen and pass slow work to the core. The [main window](src/KinoChest/MainWindow/mod.rs) opens the splash screen, runs the event loop and shows the prompts that appear outside the window. The [controls](src/KinoChest/Controls/common.slint) are shared by every page. The [application guide](REFERENCE.md#architecture) describes the files in each folder.

## Build from source

KinoChest uses Rust 2024 and [Slint](https://slint.dev/). On 64-bit Windows, install stable Rust 1.96 or newer with the MSVC toolchain, the Visual Studio C++ build tools and the Windows SDK. Run these commands in PowerShell from the repository root.

```powershell
cargo test --locked --all-targets
cargo build --release --locked
```

The repository’s `.cargo/config.toml` links the C runtime statically, so KinoChest runs on Windows without the Visual C++ Redistributable. Cargo downloads the [libraries](DEPENDENCIES.md) in the versions that `Cargo.lock` names. A Cargo build keeps its settings, keys, catalogues and posters beside its own executable in `target`, apart from an installed copy.

To build Setup from a clean checkout, use PowerShell 7 and install 7-Zip in its default location. `prepare-nsis.ps1` downloads and verifies the pinned NSIS compiler and its 64-bit resources. `build.ps1` builds KinoChest and its uninstaller, then packs both into Setup.

```powershell
$compiler = ./.github/workflows/prepare-nsis.ps1
./installer/build.ps1 -CompilerPath $compiler
```

If NSIS 3.12 or later is already on your PATH with the amd64 Unicode stubs and plug-ins, run `./installer/build.ps1` directly.

The setup executable is written to `target\installer\KinoChest-1.1.4-Windows-x64-Setup.exe`.

## Guides and contributions

* [Screenshot gallery](docs/SCREENSHOTS.md) · [Application guide](REFERENCE.md) · [Windows checks](docs/WINDOWS-VERIFICATION.md)
* [Contributing](CONTRIBUTING.md) · [Version history](CHANGELOG.md) · [Dependencies](DEPENDENCIES.md) · [Build and signing notes](packaging/SIGNING.md)

The illustrated [user guide](KCW_Help.html) opens in a web browser and works offline. After downloading the source, keep it beside the `Help` folder.

## Licence

KinoChest is free software under the [GNU General Public License, version 3 only](LICENSE) (`GPL-3.0-only`). Copyright © 2026 Michael Lauzon. Third-party components retain their own licences. See the [third-party notices](THIRD-PARTY-NOTICES.txt).

Movie and television information comes from [TMDB](https://www.themoviedb.org), [TVDb](https://www.thetvdb.com) and [OMDb](https://www.omdbapi.com). This product uses the TMDB API but is not endorsed or certified by TMDB. Information courtesy of IMDb ([https://www.imdb.com](https://www.imdb.com)). Used with permission.
