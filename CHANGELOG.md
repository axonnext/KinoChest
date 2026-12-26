# KinoChest release notes

## [1.1.4] — 2026-12-26

* The README links to [KinoChest for Linux](https://github.com/axonnext/KCLinux), which has its own repository.

## [1.1.3] — 2026-12-26

### Window

* **Large** in Settings, on the **View** tab, now makes List view bigger as well. The rows, their text and their buttons grow by half, as the covers on the shelves do. The setting is called **Size** instead of **Covers**.
* In Large, a title that is too long for its line in List view continues on the next line. In Normal it still ends in “…”.
* Episodes no longer have tooltips, neither in List view nor on a show’s page nor on their own page.
* Messages that appear before the window opens, such as the one that KinoChest is already open, are sharp on displays scaled above 100%.

## [1.1.2] — 2026-12-25

### Matching

* **Fix Series Match…** on a show’s page corrects a show that has the wrong information. The show you choose replaces the title, years, rating, plot, poster, genre and web link on that page. Until now this was only in the right-click menu of the show’s cover or row.
* The page stays open with the corrected show, even if one of its files could not be looked up.
* A rating or an IMDb link from the wrong show no longer stays behind when the right show has none of its own.

## [1.1.1] — 2026-12-25

### Playing and keeping track

* If Windows has no program for a kind of video, it asks you to choose one. KinoChest then leaves the watched mark as it is. 1.1.0 marked the video as watched even if you closed that window.
* Play opens a video with the same command as a double-click in File Explorer.

## [1.1.0] — 2026-12-25

### Matching

* A movie without a year in its filename takes the year of its own folder. `The Thing (2011)\The Thing.mkv` no longer gets the details of the 1982 film.
* Episodes numbered without a season are recognised in more names: `[Group] Show - 05 (1080p).mkv`, `Show - 05 - Title.mkv`, `Show E05.mkv`, `One Piece - 1001.mkv`, and `05 - Title.mkv` in the folder of one dated show.
* Season folders can say more than their season, as in `Season 1 (1080p)`, `Season 1 (2011)`, `Show Season 1` and `Show.S01.1080p.WEB-DL`. In `Season 2`, a file called `205` is episode 5, unless the season counts past a hundred.
* Daily shows named by date, such as `The.Daily.Show.2024.03.15.Guest.mkv`, are looked up by the day the episode aired.
* The show *Extras* appears in the library. Its folder is no longer taken for a folder of extras.
* The next scan looks up videos again whose names earlier versions read differently. Matches you chose yourself stay in place.
* If TMDB, TVDb or OMDb contradicts itself about one title, only that title is skipped. A scan gives a service up after three failures in a row over at least two titles.
* OMDb’s “N/A” in place of a series ID no longer costs an episode its IMDb link and rating.
* The checks for critics’ scores and movie series continue after a title that fails.

### Playing and keeping track

* Windows itself opens videos, folders, web pages and Help. A video is marked as watched only when a player has started with it. If Windows has no program for that kind of file, KinoChest says so.
* On FAT32 and exFAT drives, such as USB sticks and memory cards, moved and renamed videos keep their watched marks, matches and dates.

### Deleting

* The question tells you how many other files are in the folder that goes with a video. On network and removable drives it also says that Windows normally has no Recycle Bin there. KinoChest still deletes nothing outright.
* If the drive goes away while files are moved to the Recycle Bin, KinoChest says that it could not check them.
* The command in the right-click menu is now called **Delete…**, because it asks first.

### Export, import and settings

* A finished export is checked by its content. A backup on a USB stick or a network share is no longer reported as changed.
* Export Catalogue keeps out of `data\catalogue`, where KinoChest stores the libraries.
* An import that has to ask about watched marks waits until other file windows are closed. A queued rescan waits for your answer.
* Saving Settings no longer cancels an IMDb search or empties Review Matches. The rescan waits for both. Only a changed key stops a search that uses it.
* A second copy of `media_catalog.axn2` no longer keeps KinoChest from starting, and exports saved beside the program stay there.

### Window and Help

* On a show’s page, the reason for a missing rating shares the filename’s line. The filename is no longer cut off.
* The × buttons sit in the middle, and library names turn grey behind an open window.
* Help shows the questions as Windows does. Four captions that fell apart are whole again. Two new entries explain `KinoChest.install` and what to do when a video has no player.
* Copies of the guide that other versions left in `data` are removed.

### Source

* `.cargo/config.toml` is the same with and without the bundled libraries, so an upload of the complete source builds on GitHub.
* The notices include the licence text of `taffy`. A check now finds every library that lacks its text, and a test compares the notices with the lockfiles.
* The macOS part of `notify` is gone, together with one library that nothing else needed.
* `cargo clippy` passes again, and a test compares the list of source files in REFERENCE.md with the folder.

## [1.0.9] — 2026-12-24

* Movie searches reuse each cleaned provider title. A partial phrase must have a space and matching letters in the right positions before the full comparison. Accents, typographic apostrophes and repeated words remain searchable.
* Shelf and List resolve consecutive episodes with a valid IMDb series ID together. Local links still receive individual checks. When no show matches, the shelf skips the year checks used to distinguish remakes.

## [1.0.8] — 2026-12-24

* Shelf and List check the search text for a closing date bracket once per search. They skip fields where a match cannot fit and avoid comparing the same series name again for its episodes.
* Searches still recognise alternate show names, accents, typographic apostrophes, dotted titles and complete release dates. An exact episode title still takes priority over a partial show match.

## [1.0.7] — 2026-12-24

* Searching for “24” finds the series and movies such as “24 Hours” without picking up the year 2024 or a 24fps tag. A full movie year remains searchable. A series called “E:60” can be found by its complete name.
* Continue Watching skips trailers with release tags after their names. A confirmed episode called “The Trailer” can still be the next episode, whether it sits in the show folder or a season folder.
* Search recognises full series dates with different dashes and spacing. “North Shore [2019–2022]” finds “North Shore (2019 - 2022)” and leaves out a remake. Dotted numeric titles also accept a premiere in square brackets after an offline scan.
* A verified move out of hidden extras keeps the original date and watched mark when a directory occupies the old filename. If the old path is an unreadable link, the scanner defers the move.
* Export Catalogue checks that the finished backup still belongs to the file it verified. It leaves existing files untouched and flags modification times outside the supported range.

## [1.0.6] — 2026-12-24

* Import Catalogue asks before clearing watched marks. Cancel leaves the library alone. After confirmation, KinoChest verifies the proposed changes again and stops if different videos would be affected.
* Export Catalogue warns when a video lacks a usable modification time. Import Catalogue reports how many skipped videos carried a watched mark.
* Find Missing Episode Ratings can now use the season listing when an episode has a saved IMDb ID but no number in the IMDb data. OMDb must confirm the episode, series and position.
* Import and export report movie, TV episode and watched totals. An episode that only inherits its series genre stays out of the match count.

## [1.0.5] — 2026-12-24

* A full episode with a confirmed title ending in “Trailer” stays in the playback order. Companion trailers still stay out of Continue Watching.
* Shelf and List defer genre ranking and playback checks when a title search can exclude a movie or show first. Results keep their normal genre labels and episode progress.
* Import Catalogue checks both saved path fields before restoring a watched mark. A filename that points to a different video in the library or the backup is reported as a path conflict. Separate seasons can still use the same filename.

## [1.0.4] — 2026-12-24

* Fix Match accepts a pasted title and year such as “River [2004]” or “River (2004)”. A year entered separately takes precedence.
* Find Unmatched checks the suggested title and year before selecting a dated result. A different production no longer qualifies just because its old folder name matches.
* If a different video takes over the same path while the player opens, KinoChest leaves the watched mark and Continue Watching position alone.
* Import Catalogue restores a manual series genre or a reset to Automatic across verified episodes added since the backup. It reports these extra changes separately and keeps each episode’s watched mark and rating.

## [1.0.3] — 2026-12-24

* Searching for “River [2004]” still finds the correct series after a refresh stores the premiere year separately. The year distinguishes shows with the same name.
* Ratings lookups recognise “Episode #02.07” and “Episode #2.7” as the same position when the saved episode and filename agree.
* Import Catalogue distinguishes videos missing from the library, conflicting paths and files that could not be verified. The status keeps filenames private.
* A drive that cannot be confirmed no longer causes a previously reviewed recording to disappear when another file occupies its path.
* Import Catalogue reports how many watched marks it added or cleared. Importing the same backup again only counts new changes.

## [1.0.2] — 2026-12-24

* When a provider includes the start year in a TV title, searching for the show by name keeps the whole series together, even if a watched episode shares that name.
* Search recognises a complete provider title such as “River [2004]” as well as the displayed “River (2004).”
* Import Catalogue now checks a shortened filename in its original folder. This prevents a watched mark moving to another episode when both files have the same size and modification time.
* Movie titles that already include their release year no longer show it twice.

## [1.0.1] — 2026-12-24

* Opening a dialogue or closing a drop-down no longer leaves a white focus outline on the selected control.
* Import Catalogue skips entries with a parent folder step in the saved video path. A matched file can still restore its watched mark if its path uses repeated separators or a leading dot.
* The packaging script now reads the exact Windows file and product version fields. This fixes a build check that could reject a valid 1.0.1 executable.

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
