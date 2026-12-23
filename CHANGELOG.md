# KinoChest release notes

## [1.0.0] — 2026-12-23

KinoChest is a Windows x64 desktop application for organising movie and television libraries. It opens videos in your usual media player and keeps a separate AXON Next catalogue for each library.

### Organise and browse

* Add video folders from your computer, an external drive or a network share. Review the scan before saving the catalogue.
* Browse poster shelves or a compact list, search for titles and switch between seasons on a show’s page.
* Mark movies, episodes and seasons as watched. Use Continue Watching to resume a series or Surprise Me to choose an unwatched title.

### Manage matches and ratings

* Use TMDB, TVDb and OMDb to identify titles. Review proposed matches, correct individual entries and choose a shelf genre.
* Check missing episode ratings and inspect the titles that still need attention.
* Rescan after moving or renaming files. KinoChest checks file identities before transferring saved matches and watched status.

### Store and maintain your library

* Setup installs, updates, checks and repairs KinoChest. **Uninstall KinoChest** removes everything related to it and leaves your movie and television files untouched.
* Export a catalogue for backup and restore matching entries after a rescan.
* Share available processors and memory across scans, catalogue checks and browsing. Drive read timings guide the number of simultaneous readers.
* Open the offline [user guide](KCW_Help.html) for instructions and a walkthrough of Find Unmatched.

KinoChest is written in Rust with [Slint](https://slint.dev/) and uses [AXON Next](https://github.com/axonnext/AXONNext) for readable data files. It is released under the [GNU General Public License, version 3 only](LICENSE).
