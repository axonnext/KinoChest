# KinoChest v1.1.4 (Rust + Slint + AXON Next `.axn2`)

KinoChest organises movies and television shows on your computer, external drives and network shares. Each library has its own catalogue. Browse the shelves, open a season or search for a title, then play the video in your usual media player.

The Windows desktop interface is built with [Slint](https://slint.dev/). KinoChest uses [AXON Next](https://github.com/axonnext/AXONNext) for readable catalogue, settings and key files. The Rust library `serde_axon` reads and writes these documents.

[Install KinoChest](#install-update-repair-or-uninstall-kinochest-on-windows-x64) · [Browse a library](#browsing) · [Back up a catalogue](#exporting-and-importing-one-library) · [Build from source](#requirements--running) · [Release notes](CHANGELOG.md) · [GPLv3](LICENSE)

## Offline Help

Open **Help → KinoChest Help** or choose **KinoChest → Help** on the Windows Start menu. [Help Home](KCW_Help.html) links to the full guide, including [Mouse and Keyboard](Help/keyboard.html), [Find Unmatched](Help/find-unmatched.html) and its [walkthrough](Help/walkthrough.html). **Help → About KinoChest** shows the application version, licence and credits.

Keep `KCW_Help.html` beside the `Help` folder. The application checks the guide before opening it. If any file is missing or has changed, KinoChest opens a complete copy of its built-in guide under `data`. Run Setup again to repair the installed files. The sidebar and topic links also work without JavaScript.

## Install, update, repair or uninstall KinoChest on Windows x64

Close KinoChest and run Setup from the Windows account that will use the library. Approve the administrator prompt. The program goes in `%ProgramFiles%\KinoChest`, normally `C:\Program Files\KinoChest`. Setup creates a desktop shortcut and a KinoChest folder on the Start menu with **KinoChest**, **Uninstall KinoChest** and **Help**. You can run the program without administrator privileges.

Setup gives the signed-in account access to one [catalogue and its settings](#how-data-is-stored). Windows administrators and SYSTEM also have access. The executable and reference files stay protected. To update the program in place, check the version numbers on **Update KinoChest** and choose **Update**. Your settings and data stay in place. Run the same installer again to check files, repair damaged files or restore shortcuts. See the [Setup guide](installer/README.md) for maintenance and silent checks.

Setup installs an [uninstaller](uninstaller/README.md) with KinoChest. It removes everything related to KinoChest: the application, settings, API keys, catalogues, watched history, posters, shortcuts and registry entries. Your movie and television files remain untouched.

### First installation

If Setup cannot identify the signed-in Windows desktop account, it stops before creating a new installation. Sign in as the person who will use KinoChest and run Setup again from that desktop.

Select **Open KinoChest** on the last page of Setup to launch it when you choose **Finish**. The box starts unchecked. You can also open KinoChest from the desktop or Start menu. Click **Settings** and enter your provider keys on the **Keys** tab. Choose **Save**, then **Library → Add Library…** to scan your first video folder. The program opens your last library on subsequent launches.

**Play** asks Windows to open the video in your default media player. KinoChest marks the video as watched once Windows has started the player with it. If Windows has no program for that kind of file, it asks you to choose one, and the mark stays as it was.

## Title regions and file locations

KinoChest reads `resources/region-codes.axn2` beside the executable in both installed and development builds. This AXON Next document maps standard two-letter territory codes and their unambiguous aliases from Unicode CLDR 46. The source files are common/validity/region.xml and common/supplemental/supplementalMetadata.xml. The installed licence and attribution are in `resources/LICENSE-UNICODE.txt`.

KinoChest uses `serde_axon` to read the table at startup. It checks the declared entry count, code syntax, uniqueness and alias targets. If the file is missing or damaged, close KinoChest and run the same version of Setup to repair it. Direct two-letter codes can still match a provider’s response. KinoChest keeps possible suffixes and leaves unknown aliases unresolved.

Country suffixes describe individual titles. KinoChest compares them with the provider’s origin codes for each result. It does not infer a viewer’s location. A date in a document can refer to any supported time zone. Library paths come from the catalogue and the folder picker. If KinoChest cannot resolve the executable’s directory, startup stops before KinoChest opens the catalogue, settings or keys.

## Browsing

The sidebar's **Browse** list chooses what is shown. However large the library, only the shelves and lines on screen are built and drawn, even for **All**.

```text
Browse
  Movies ›                 opens its genres
    All          4600      every movie, a shelf per genre
    Action        270
    Comedy        541
    …
  Television ›
    All            86
    Comedy          3
    …
  Unwatched ›              only what is left to watch
    Movies ›
      All        2100
      Action      180
      …
    Television ›
      …
  Watched ›                only what is watched
    Movies ›
      All        2500
      …
    Television ›
      …
  Continue Watching        shows partway through
  Recently Added ›         added in the last 30 days
    Movies ›
      All          16
      Adventure     6
      …
    Television ›
      All          15
      Comedy        5
      …
  Unmatched                videos no service could identify
  Missing Ratings          episodes without an IMDb rating
```

- **Movies** and **Television** open to their genres, in alphabetical order (**Unsorted**, for titles without genres, last), with how many movies or series each has. Choosing a genre shows it, and the title above the view names it: "Movies › Action". Only one of Movies, Television, Unwatched, Watched and Recently Added can be open at once. A section that closes, either way, takes the genre (or All) it was showing with it. With nothing chosen, the view says **Choose Movies or Television** while neither is open (they are not genres), and **Choose a genre** once one is.
- **All**, the first entry under Movies and under Television (including those under Unwatched, Watched and Recently Added), shows every movie or every series: on the shelf, one shelf per genre, each with its genre's name and count over it ("Movies › All"); in the list, every title.
- **Unwatched** opens to Movies and Television, and those to the genres that still have something to watch: the movies not watched yet, and the series with episodes still to watch (a series is one cover on the shelf and one line in the list, counting all of its episodes). Its Movies and Television work as the others do, and Unwatched, when it closes, takes the genre it was showing with it too.
- **Watched** opens to Movies and Television the same way, and those to the genres with something watched: the movies watched, and the series with an episode watched (a series partway through is under both Unwatched and Watched). It closes as Unwatched does, taking the genre it was showing with it.
- **Unmatched** lists videos without a saved match. Use [Find Unmatched](#finding-unmatched) to review suggestions for movies and TV episodes together or **Fix Match** to choose a title for one video. A movie with a known title but no usable genre appears under **Unsorted**.
- **Missing Ratings** lists the episodes that have no IMDb rating, by series. See [Find missing episode ratings](#finding-missing-episode-ratings).
- **Search** reaches the whole library, whatever is chosen, and groups its results under Movies and Television by genre; clearing it goes back to the genre chosen. Search ignores letter case: a title is found however its letters are capitalised, in the search box or in the catalogue, in any alphabet (`ß` and `SS` alike). Search also recognises equivalent Unicode spellings, including accents encoded with separate combining marks. The original titles and filenames stay as supplied.
- **A series of movies stays together.** Sorted by title, A to Z or Z to A, the movies of a series (a TMDB collection, such as the five *Pirates of the Caribbean* movies) sit together in release order, oldest first, where the series' first title alphabetically would be, on the shelf and in the list; movies with the same title (*Dune*, 1984 and 2021) go in release order too. Movies whose files are numbered under one name in one folder (`Pirates of the Caribbean 1.mkv` to `5.mkv`, `StarWars.1.mkv`, `StarWars.Part2.mkv`: up to three digits after a dot, space, underscore, or dash) are a series of their own, in those numbers' order, with or without TMDB, as a story goes (*The Phantom Menace*, 1999, before *A New Hope*, 1977); a movie whose file has no number goes by its year, and a TMDB series whose files are all numbered, wherever they are, goes by the numbers too. By year or by rating, series play no part. TMDB says which series a movie is in (see [Where titles come from](#where-titles-come-from)).
- **Surprise Me** opens a randomly chosen unwatched movie or episode. A TV show contributes its first unwatched episode that meets the filter or episode search. A film collection contributes its first eligible unwatched movie in series order, even across genres. Searching for a complete filename limits the choice within its collection to that file. Recently Added and Unmatched limit both movies and episodes to the active filter. The button is disabled in Watched. Each series counts once and repeat choices are avoided when another title is available.
- **Continue Watching**, in the sidebar, lists the shows you are partway through, each with its next episode (the first one not watched, as a show's **Play** starts with): under the show's title on the shelf, before its counts in the list. Open a show to see that episode’s season. Right-click and choose **Play Next Episode** or **Reveal Episode in Folder** to act on the episode. The other commands name the entire series when they affect every episode. Completed shows leave this view.
- **Recently Added** lists movies and shows separately. A series appears once if a scan added at least one of its episodes in the past 30 days. Opening the series reveals its most recently added episode while keeping every season available. Episodes added together appear in season order. Rechecking, moving or renaming a file preserves the original date. A video leaves Recently Added after 30 days and stays in the library. The counts and results update automatically. Undated files stay out of this view. Files dated in the future appear when the clock reaches that time.
- **Every title has one shelf.** By default, KinoChest chooses the most specific genre. Formats (Documentary, Reality-TV, Animation, …) and settings or styles (Horror, Sci-Fi, Fantasy, Western, War, …) say more about a title than its pace or mood (Action, Comedy, Thriller, Drama), which so many titles share. *The Matrix* (Action, Sci-Fi) is under **Sci-Fi**, not Action; *The Godfather* (Crime, Drama) is under **Crime**.
- **A TV series counts once**, however many episodes you have. KinoChest considers all of them when choosing the shelf automatically.
- Use the genre chooser to set both the shelf and the genre shown on the info page. Changing **Series genre section** on a show or episode page applies your choice to the whole show and all its episodes. Choose **Automatic** to clear your choice. The info page then shows the first available genre from the provider, which may differ from the most specific genre used for the shelf.

The **Shelf / List** switch in the toolbar chooses how the titles are shown; the choice is remembered.

### Shelf

- **Small covers** (80 × 120) on shelves, or large ones (120 × 180) for big monitors, chosen with **Size** on Settings' **View** tab: the poster with the title under it, a solid green **WATCHED** bar across the top of a watched movie or a fully watched series, and a partly watched series' progress (`3/10`). As many covers fit on a shelf as the window is wide (8 at the default window size, 12 at 1400 pixels), on as many shelves as the genre needs, in the sort order chosen. Hover over a cover or a title in List view to see the title and year, such as “Winter Express (2018)”. For TV shows, KinoChest uses the year the series began. If the year is unknown, only the title appears.
- Click a cover to select it. Double-click it to open the movie’s overview or the show’s episode list. A right-click on a cover or an episode row opens its [menu](#key-features).
- Click a season tab above the episode list. If the tabs don’t all fit, use the arrows to reach the other seasons. **Specials** lists specials and **Episodes** lists files numbered without a season. The show opens at the first season, or at the next episode’s season under **Continue Watching**. Scroll through the episodes in the selected tab. The season tabs, controls and technical details stay in place.
- **Mark Season 1 as Watched** applies to the entire selected season, including episodes outside the visible area. The button names the current season and is greyed out once all its episodes are watched. Marking an episode leaves the season selected.
- Search results and Unmatched are grouped under **Movies** and **Television** headings, each genre under its heading; clicking a heading folds it away.
- Posters are TVDb's for TV shows it identified, TMDB's for movies and shows it identified, and OMDb's otherwise (see [Posters](#posters--dataposters)); a cover shows the title until its poster arrives, or for good when there is none.

### List

- **Movies**:
  `<movieName> (year)` — with **Play**, **Info**, **Fix**, and **IMDb** buttons. **Info** opens the movie's info page, as double-clicking its cover does. Right-clicking a row, a movie's or a series', opens its menu, as on the shelf.
- **TV Series**:
  One line per show, not its seasons or episodes: `<tvshowName> (year)` (single season) or `<tvshowName> (year - year)` (finished multi-season; ongoing shows read `year - Present`; the name alone while its years are unknown), with its episodes and how many are watched under it (`62 episodes · 12 watched`; a fully watched show is dimmed, as a watched movie is) — with **Episodes** and **Series Info** buttons. **Episodes** opens the show’s page. The selected season lists episodes as `episodeName · S02E05` or `episodeName: Episode 5` for an episode numbered without a season. Click an episode row to see its file details below the list. Use the separate **Watched** or **Unwatched** button to change its status. **Play** opens the file, **Fix** lets you choose its match and **Episode Info** opens its details in KinoChest. **Series Info** opens the show’s web page.

## How work is scheduled

* The scanner checks the logical processors available to this process and available memory. Above two logical processors it leaves one out of the calculation. Each 256 MiB of available memory allows another worker, with a minimum of one and a maximum of eight including the scan coordinator. If the memory reading is unavailable the ceiling is four. These are limits on local work, not allocations of RAM or a process-wide count of threads.
* On Windows, optical drives use a single reader. Network shares, removable drives and drives of unknown type use at most two. On Linux, recognised network mounts and optical media have similar limits. For runs of at least 48 files on eligible drives, KinoChest times 16 files with one reader before trying two. It compares the time per file across full batches, backs off if extra readers bring little benefit and tries again later. At most 128 prepared file results await the coordinator.
* A folder watch queues up to 4,096 pending arrival paths and 4,096 departure paths per handoff. If either list overflows, KinoChest checks the corresponding set of known videos. A lost registration still triggers recovery.
* Each scan keeps one ordered stream of progress updates and provider requests. A faster local scan cannot multiply the requests made for one title. The coordinator still checks moved videos, file links and replacements before using a result. A blocked operating system read can take time to return after Cancel.
* Large local searches, series grouping, genre counts, checks for missing metadata and AXON catalogue conversion share spare helpers. A small job or one that cannot acquire a helper runs on its caller. Only the interface thread updates Slint controls. Parallel conversion keeps document order, including which invalid row is reported first.
* Play, technical details and other direct actions run separately from routine background checks. A waiting network request leaves room for another action even on a single processor. If a queue fills, KinoChest reports the problem. Poster jobs run one to three at a time. Library disk jobs have two to eight slots, with one ordered queue per library. Settings have a separate slot. File publication and changes to a single catalogue remain ordered.
* Sorting fewer than 4,096 entries uses the standard stable sort. For longer lists, KinoChest checks whether the order is already correct, then requests one participant for every 2,048 entries, subject to the shared limit. Workers first check neighbouring entries in parallel after a short sequential check. If sorting is needed, they sort and merge positions using four bytes per position in each index table on Windows x64. Lists beyond the range of a 32-bit index use the standard stable sort. The caller moves the records into place, keeping equal entries in their original order. Small jobs can share spare workers. Nested work runs inline.
* Catalogue checks run in windows of up to 4,096 rows. Workers return the rows that need attention in catalogue order. On a single worker the caller can inspect and apply each row immediately. Each new window checks whether spare workers are available.
* For library documents of at least 32 KiB in the usual layout, the reader recognises the writer’s header and checks each complete movie or episode with the same AXON Next parser. Each batch ends after 256 entries or the entry that reaches 1 MiB. The reader checks for duplicate paths across the entire library. If the layout differs, a record fails validation or a boundary is unclear, it discards the provisional results and reads the whole document to preserve the original diagnostics.
* Local batches use a private Rayon pool, separate from the global pool. It grows when work needs more helpers, up to seven, and parks idle threads. Each batch includes its caller. Workers can take another piece as soon as they finish their first. Each helper releases its reservation when it finishes its last piece, even if the caller is still waiting on a file. A busy pool, unavailable helper or worker inside another local job can finish work inline. Long scans keep the storage ceiling separate from the changing memory and processor budget.
* The queues count active jobs and the helpers they have borrowed. When an independent job is waiting and all available workers are busy, one thread within the queue’s existing ceiling can wait to check capacity again. Sleeping threads hold no worker reservations in the shared pool. Existing jobs finish their current batch when resources become scarce. Independent queues retain enough capacity to make progress while a drive or service is slow.
* The IMDb reader decompresses each stream in sequence. Workers check rows and compare titles in windows of up to 32,768 rows or about 1 MiB, whichever comes first. The caller combines the results in file order. The per-row size check still applies to the final row and incomplete files cannot publish partial results.

When you confirm a scan, KinoChest prepares groups of up to 250 paths before checking the files on the drive. On Windows, a change in capitalisation can leave both spellings pointing to the same file. KinoChest checks the actual path before accepting that change.

When you open a library, the workers reading movies and episodes also check their paths. The catalogue receives the results in file order. When a search narrows the Shelf or List view, KinoChest builds sort positions for visible movies. It still uses other parts of a collection to determine the right order.

## Architecture

```text
KinoChest/
├── Cargo.toml                        # Rust 2024, slint 1.19.1, serde_axon 1.2.0, regex 1, image 0.25, trash 5.4.2, notify 9.0, flate2 1.1 (no JSON library)
├── Cargo.lock                        # Pinned dependency versions for reproducible builds
├── build.rs                          # Compiles MainWindow.slint and its pages via slint-build, and builds assets/kinochest.rc into the exe (embed-resource)
├── README.md                         # Getting started, source layout and build commands
├── REFERENCE.md                      # This guide
├── LICENSE                           # GNU General Public License, version 3
├── THIRD-PARTY-NOTICES.txt           # Component licences and acknowledgements
├── CHANGELOG.md                      # Release notes
├── CONTRIBUTING.md                   # Reporting a problem, finding the code and testing a change
├── DEPENDENCIES.md                   # What each library is for, and why some have several versions
├── docs/                             # Screenshot gallery and Windows checks
├── packaging/SIGNING.md              # Building and signing a Windows release
├── .github/                          # Workflows with their scripts, and forms for problems and changes
├── KCW_Help.html                     # Help Home
├── Help/                             # Topic pages, screenshots, styles and offline navigation
├── assets/
│   ├── kinochest.rc                  # The program's icon, which Explorer and the desktop show, its manifest and its Windows version details
│   ├── kinochest.ico                 # The program's icon, in ten sizes from 16 to 256 pixels
│   ├── kinochest.manifest            # Tells Windows that the program follows the display's scaling, its first messages included
│   ├── splash.jpg                    # The splash screen's picture
│   └── tmdb-logo.svg                 # TMDB's "Primary long (blue)" logo, unaltered, for Help → About
├── src/KinoChest/
│   ├── main.rs                       # Entry point: the four modules, the catalogue lock and the checks made before the window opens
│   ├── Controls/                     # What every page is built from
│   │   ├── common.slint              # The standard button, check box and text field, and the list box, framed so they show in light mode; dialogs, tabs, RatingBadge
│   │   ├── list_box.slint            # The list box and its list
│   │   ├── scrolling.slint           # Scrolling areas and lists, with the scroll bar of every page
│   │   ├── scroll-*.svg, list-open.svg # The arrows of scroll bars and list boxes
│   │   ├── theme.slint               # Centralised dark and light palettes & spacing tokens
│   │   ├── mod.rs                    # The folder's Rust module
│   │   └── paging.rs                 # Fit long plots and cover titles to the available space
│   ├── Core/                         # Files, catalogues and services. Nothing here uses Slint or shows a prompt
│   │   ├── mod.rs                    # The folder's Rust modules, the version and the clock
│   │   ├── air_date.rs               # The day an episode aired, by which a daily show's files are named
│   │   ├── axon_store/               # AXON settings and key files, validation, recovery and atomic writes
│   │   │   ├── changes.rs            # What KinoChest changed since the settings were read
│   │   │   ├── files.rs              # Reading files, and replacing them whole
│   │   │   ├── folders.rs            # Where the program, its settings and its data are
│   │   │   ├── installed_settings.rs # The installed copy's settings file, which is written in place
│   │   │   ├── keys.rs               # The keys document, and keys imported from another copy
│   │   │   ├── layout.rs             # How an AXON Next document is laid out for people to read
│   │   │   ├── preferences.rs        # The settings document
│   │   │   └── salvage.rs            # What can still be read of a damaged document
│   │   ├── background.rs             # Separate queues for interactive actions and routine checks
│   │   ├── catalogue/                # One readable AXON Next document per library: reading, checking and replacing it whole
│   │   │   ├── document.rs           # A library's document: the text written, and the records read back
│   │   │   ├── files.rs              # The documents' files, each replaced through a temporary one
│   │   │   ├── records.rs            # What a save or an export writes: visible, hidden and missing videos
│   │   │   └── tests.rs              # Document layout, hand edits, damaged or foreign documents, record isolation and large libraries
│   │   ├── collections.rs            # Which series of movies (TMDB collection) each movie is in, asked of TMDB monthly
│   │   ├── deletion/                 # Delete: what it covers (a video, or a whole show, with the folder that goes with it), its Proceed / Abort question, its messages
│   │   │   └── recycle.rs            # The move to the Recycle Bin
│   │   ├── disk_worker.rs            # Background work queues for each library and for settings
│   │   ├── exchange.rs               # Export and import of the open library
│   │   ├── fixtures.rs               # Records shared by the tests
│   │   ├── folder_watch.rs           # Watches the open library's folder and reports what left it, for a rescan
│   │   ├── help.rs                   # The offline guide: the installed pages, or a complete copy of the built-in ones
│   │   ├── imdb_data/                # IMDb ratings and episode IDs from the daily files
│   │   │   ├── missing.rs            # Episode title checks within the relevant series and season
│   │   │   ├── movies.rs             # IMDb suggestions for movies and split miniseries
│   │   │   ├── redirect_tests.rs     # Tests: downloads that are redirected or incomplete
│   │   │   ├── tv.rs                 # IMDb series and episode checks for unmatched TV files
│   │   │   └── unsorted.rs           # Missing genres of titles already matched, from IMDb
│   │   ├── lookup.rs                 # Which service identifies a file: TVDb then TMDB for TV, TMDB for movies, OMDb for IMDb data and the rest
│   │   ├── media_identity.rs         # Drive and file identity, media checks for Play and Delete
│   │   ├── merge/                    # Applies a finished scan to the live catalogue (UI thread)
│   │   │   ├── episodes.rs           # Episode numbers and identities recovered from the rest of the season
│   │   │   └── keep.rs               # What a fresh record keeps of the one it replaces
│   │   ├── metadata.rs               # What the open library still lacks from IMDb, TMDB and OMDb
│   │   ├── models/                   # AXON Next tagged nodes (Movie / TvSeriesEpisode), stats, safe paths
│   │   │   ├── config.rs             # The settings in use
│   │   │   ├── labels.rs             # Titles, sizes and links the way the window shows them
│   │   │   ├── links.rs              # Which episodes belong to one show
│   │   │   ├── paths.rs              # Paths inside a library, and paths pasted into the search box
│   │   │   └── record.rs             # One catalogued video
│   │   ├── omdb/                     # OMDb client: typed errors, cancellable requests, series cache, Fix Match
│   │   │   ├── records.rs            # Catalogue records made from a reply, or from the file alone
│   │   │   ├── reply.rs              # OMDb's replies, and what a failed one means
│   │   │   └── titles.rs             # Comparing titles: spelling, sequels and franchises
│   │   ├── parallel/                 # Ordered batches, shared helpers and scan timing
│   │   │   └── sort.rs               # Stable sorting of long lists
│   │   ├── parser.rs                 # Release names + season-folder rules, extras & system-folder filters
│   │   ├── playback.rs               # What the default player was asked to open, and when that marks a video as watched
│   │   ├── posters.rs                # Poster workers: TMDB or OMDb URL lookup, download & disk cache, decoding, memory LRU
│   │   ├── regions.rs                # Region suffixes in titles, from the reference table in resources
│   │   ├── release_name.rs           # What a file or folder name says: its title, year, season, and episode
│   │   ├── rematch/                  # Fix Match for a video or a whole show: what it covers, what a show takes, its messages
│   │   │   ├── review.rs             # Suggestions, checked before they are shown and again before they are saved
│   │   │   └── services.rs           # The services Fix Match searches
│   │   ├── replies.rs                # Reads OMDb's, TMDB's, and TVDb's replies with serde_axon
│   │   ├── resources.rs              # Processor, memory and drive limits
│   │   ├── scanner/                  # Snapshot-based scan: walk, fingerprint, move detection, lookups; a folder's look-through before it is added
│   │   │   ├── adaptive_tests.rs     # Tests: a scan finds the same with one worker and with several
│   │   │   ├── checks.rs             # Checks of catalogued paths against the drive
│   │   │   ├── mounts.rs             # Folders where a drive is usually mounted
│   │   │   ├── moves.rs              # Videos that moved, were renamed or changed places
│   │   │   ├── ratings.rs            # The episode ratings and IDs a scan asks for
│   │   │   ├── survey.rs             # The look through a folder before it is added
│   │   │   └── walk.rs               # Walking a library's folder
│   │   ├── scores.rs                 # Rotten Tomatoes and Metacritic scores from OMDb
│   │   ├── shelf/                    # Browse scopes & genre counts, genre ranking, one genre section per title, series covers, chooser
│   │   │   ├── genres.rs             # The genre each title is shelved under, and the shelves offered for it
│   │   │   ├── landing.rs            # Where a search, a filter or Continue Watching lands inside a show
│   │   │   ├── next_up.rs            # What is next to watch
│   │   │   ├── order.rs              # The order of covers, with a series of movies kept together
│   │   │   ├── scope.rs              # What the view covers: the sidebar's choice, the filter and the search
│   │   │   ├── search.rs             # The search box: titles, episodes, years, IDs and paths
│   │   │   ├── series.rs             # A show put together from its episodes
│   │   │   ├── sidebar.rs            # The sidebar's genres and counts, and the library's figures
│   │   │   └── totals.rs             # Tests: the library's figures counted a second way
│   │   ├── shell.rs                  # Hands a video, a folder or a web page to Windows, and says whether a program has it
│   │   ├── signature.rs              # Tells a video from another file with the same extension (.ts, .dat, .mod, .ogg) by its first bytes
│   │   ├── technical/                # Technical Details from the headers of a file
│   │   │   ├── asf.rs                # ASF
│   │   │   ├── avi.rs                # AVI
│   │   │   ├── matroska.rs           # MKV and WebM
│   │   │   ├── matroska/             # What needs more than their headers
│   │   │   │   ├── blocks.rs         # Duration and bitrate from the blocks of a short recording
│   │   │   │   ├── stats.rs          # The statistics tags of the video track
│   │   │   │   └── vpx.rs            # Colour depth of VP8 and VP9
│   │   │   ├── mp4.rs                # MP4, MOV, 3GP and 3G2
│   │   │   ├── mp4/fragments.rs      # Duration and bitrate of a fragmented file
│   │   │   ├── mpeg.rs               # MPEG programme streams and MPEG Video
│   │   │   ├── transport.rs          # TS and M2TS
│   │   │   └── colour.rs             # H.264 and H.265 picture size, colour depth and dynamic range
│   │   ├── test_server.rs            # A local server standing in for the services in tests
│   │   ├── tmdb.rs                   # TMDB v3 client: movie & show search and choice, details, seasons, IMDb IDs, Fix Match
│   │   ├── tvdb.rs                   # TVDb v4 client: login, show search, series & episode lists, Fix Match
│   │   ├── unsorted_providers.rs     # Missing genres of movies already matched, from TMDB and OMDb
│   │   ├── update/                   # Prepares the data folder and updates a copy in place
│   │   │   └── transfer.rs           # Copies a library into a fresh installation
│   │   ├── video_files.rs            # The kinds of video file, shared with the uninstaller
│   │   └── visibility.rs             # Videos whose files have left or returned, and the extras the filter hides
│   ├── MainWindow/                   # The Slint window. Each page has its own file and its own data
│   │   ├── MainWindow.slint          # The menu bar's entries, messages and the order of the dialogs
│   │   ├── mod.rs                    # Splash screen and Slint event loop
│   │   ├── prompts.rs                # Native prompts before the window opens and after it closes
│   │   ├── splash.rs, splash.slint   # The splash screen shown at startup
│   │   ├── offscreen.rs              # A window without a display, for tests
│   │   ├── browse.slint              # Toolbar & view switch, shelf and list
│   │   ├── sidebar.slint             # Sidebar: libraries, Browse and genres
│   │   ├── library.slint             # The sidebar's list of libraries
│   │   ├── covers.slint              # Shelf lines & covers
│   │   ├── rows.slint                # List rows: movies, shows and episodes
│   │   ├── statistics.slint          # Library Statistics
│   │   ├── series.slint              # Series panel
│   │   ├── details.slint             # InfoPage for a movie or an episode
│   │   ├── technical.slint           # Technical Details
│   │   ├── paging.slint              # Long plots, a page at a time
│   │   ├── menus.slint               # Context menus
│   │   ├── menu_bar.rs, menu_bar.slint # The menu bar: the window's own on Windows, drawn elsewhere
│   │   ├── focus.rs                  # Notices when no control has the keyboard focus
│   │   ├── scan.slint                # Scan popup, and Check library drive
│   │   ├── imdb_search.slint         # Buttons and progress of an IMDb search
│   │   ├── match_review.slint        # Review Matches, and the check of the files selected in it
│   │   ├── rematch.slint             # Fix Match
│   │   ├── deletion.slint            # The Proceed / Abort question of Delete
│   │   ├── saving.slint              # Unsaved changes, asked about before closing
│   │   ├── settings.slint            # Settings
│   │   └── about.slint               # Help → About
│   └── ViewModels/                   # UI-thread state and actions, one file per screen; hands disk, network & launch work to other threads
│       ├── mod.rs                    # What the screens share, and the start of the main window
│       ├── about.rs                  # Help and About
│       ├── add_library.rs            # Library → Add Library…
│       ├── browse.rs                 # Sidebar, search box, list and counts
│       ├── browse/rows.rs            # List rows
│       ├── covers.rs                 # Shelf and posters
│       ├── covers/layout.rs          # Shelf lines for the window
│       ├── deletion.rs               # Delete, checked before the question and again before anything moves
│       ├── details.rs                # Info for a movie or an episode
│       ├── details/page.rs           # The info page, filled from the catalogue
│       ├── imdb_search.rs            # Start, monitor or cancel an IMDb search
│       ├── library.rs                # Opening, switching, watching and closing libraries
│       ├── match_review.rs           # Review and apply individual movie and TV suggestions
│       ├── menus.rs                  # Context menus, and the folders and web pages they open
│       ├── metadata.rs               # Background checks for ratings, movie collections and scores
│       ├── paging.rs                 # Plots and cover titles, measured with the font in use
│       ├── playback.rs               # Play
│       ├── rematch.rs                # Fix Match
│       ├── saving.rs                 # Saves to the catalogue and the settings, and closing once they are done
│       ├── scan.rs                   # Scans, their review and their results
│       ├── scan/popup.rs             # What the Scan popup says: a folder's contents, a scan's progress, and what it found
│       ├── selection.rs              # What is selected and open, followed through moves and renames
│       ├── series.rs                 # A show's page
│       ├── series/page.rs            # The series panel, filled from the catalogue
│       ├── settings.rs               # Settings, and changes made to the file outside KinoChest
│       ├── session.rs                # Tests: the whole app behind a window without a display
│       ├── shelf_choice.rs           # Choosing the shelf of a movie or a show
│       ├── technical.rs              # Technical Details of the video shown
│       ├── tooltips.rs               # The name and year shown over a title
│       ├── transfer.rs               # Export and import
│       ├── visibility.rs             # Checks which files are still there
│       ├── watched.rs                # Watched marks
│       ├── agreement.rs              # Tests: the list, the shelves and the pages agree about the catalogue
│       ├── agreement/saved.rs        # The same after corrections and once the catalogue is reopened
│       ├── agreement/scans.rs        # The same after scans
│       ├── agreement/search.rs       # The same for searches
│       ├── interaction.rs            # Tests: the real interface, with clicks, keys and the wheel
│       ├── interaction/info_focus.rs # The same for opening Info and Episodes
│       ├── interaction/keyboard.rs   # The same with the keyboard alone
│       └── interaction/sizes.rs      # Normal and Large on the shelves and in the list, and tooltips
├── resources/                        # Region reference table and its licence
├── installer/                        # KinoChest Setup, its engine and the Windows packaging scripts
├── uninstaller/                      # The uninstaller, which Setup installs with KinoChest, and its engine
├── tests/
│   ├── help_guide.rs                 # Checks the links, pictures and text of the offline guide, and this list of files
│   ├── windows_setup.rs              # Checks what Setup and the uninstaller say and do
│   ├── libraries.rs                  # Checks where the libraries come from, and what KinoChest relies on in them
│   ├── check-release-inputs.ps1      # Checks the packaging scripts, versions and lists of files
│   └── check-dependencies.ps1        # Tests of the check for libraries that come in twice or lack their licence text
└── examples/
    └── sample_media_catalog.axn2     # Example of a single-library export, laid out as the catalogue keeps a library
```

The main part of a folder of modules is its `mod.rs`. Its tests are in `tests.rs` or a `tests` folder beside the module.

## Technical Details

Choose **Info** for a movie or **Episode Info** for an episode. **Technical Details** appears below the plot. All available fields fit on one screen. If the plot spans several pages, click **Previous** or **Next** to read it. The file details remain visible as you turn the page or resize the window.

A show opens with no episode selected. Click an episode’s number, title, filename, rating or an empty part of its row. The file size and technical details for that episode appear below the list. Clicking the same row again keeps it selected. Clicking another row moves the highlight and replaces the details. Scrolling keeps the episode selected. Changing seasons clears the selection. Selecting an episode leaves its watched status unchanged. Hover over a shortened value to see the full text.

KinoChest reads supported Matroska, WebM, MP4, QuickTime, 3GP, 3G2, AVI, ASF, TS, M2TS, MPEG-PS and MPEG Video headers on a background thread. The details can include duration, container, resolution, video and audio codecs, colour depth, dynamic range, audio channel counts and bitrate. For transport streams, KinoChest samples up to about 1 MiB at each end of the file. It reads H.264, H.265 and MPEG-2 video details and checks AAC, AC-3, E-AC-3, MPEG Audio and DTS headers for channel counts. It uses the first supported video programme and its own audio tracks. Duration depends on compatible video timestamps at both ends. Header coverage varies. Movies show a dash (—) for each unreported value. Episodes show only the values the file supplies. Overall bitrate includes every track and container overhead. Video Bitrate covers the video track alone. If an MP4 or MOV file lacks an explicit average, KinoChest can calculate it from the video sample sizes and track duration. These checks use no external utility and leave media, ratings and the catalogue unchanged.

For MPEG programme streams, including MPG, VOB and camcorder MOD files, KinoChest reads the first video stream and checks MP1, MP2, MP3, AC-3, DTS and DVD PCM audio headers. It skips navigation, subtitle and padding packets. For files up to 2 MiB, the reader can count MPEG-1 and MPEG-2 frames and measure the selected video stream’s average bitrate. This includes standalone M1V and M2V files. For larger programme streams, KinoChest reads 960 KiB at each end and 128 KiB near the middle to check for clock resets. It omits Video Bitrate. An edit outside those samples may go undetected. Large standalone streams have no packet clock and show only the available picture details.

Ordinary MP4 and MOV files use the movie duration when available. Otherwise KinoChest uses the selected video track’s media clock. The video bitrate comes from that track’s stated average or its sample sizes and exact timing. The reader accepts regular sample tables and compact tables with 4-, 8- or 16-bit entries.

For fragmented MP4 and MOV files, KinoChest combines any opening video samples with the selected track’s subsequent runs. Each measured fragment must point into its following media data box. Audio tracks and other video tracks do not contribute to Video Bitrate. The reader checks up to 32,768 top-level boxes after the movie header and up to 16 MiB of fragment headers in total. Unsupported layouts, a gap in the decode clock or an incomplete run can leave Duration and the two bitrate fields unavailable.

For MKV and WebM files, a valid Segment duration takes priority for display. The selected video track supplies its own bitrate. An explicit rate takes priority over a matching byte count and duration in the same track tag. KinoChest checks the track UID, language and field suffix before combining values. For short recordings it also checks that an indexed tag begins at a Segment element boundary.

If duration or video bitrate is missing and the area from the first Cluster to the end of the Segment fits within 8 MiB, KinoChest can check the video blocks directly. The limits are 262,144 elements and 65,536 selected frames. Reordered frames are timed by presentation timestamp. Explicit block durations take priority. If a progressive H.264 track lacks a default frame duration, KinoChest can check the timing from its sequence header against every available frame timestamp. A clock reset or incomplete data can leave measurements unavailable. For larger recordings, KinoChest uses track statistics and can inspect up to 128 KiB at the first Cluster to find a VP8 or VP9 key frame.

## Key Features

1. **Multi-library sidebar** — add, switch and remove video folders. The list grows with the number of folders and scrolls independently of Browse. Removing a folder leaves its files on disk. The sidebar extends to the bottom of the window. **Browse** shows the movie and TV show counts. **Library Statistics** below Shelf or List shows storage for the open library. **Movies Size** sits above **Television Size**, which includes each episode file once. **Total Size** spans both rows on the right. KinoChest adds the recorded sizes before rounding. A ≥ sign marks a partial total. A dash means the size is unavailable.
2. **Filename & folder parsing** — KinoChest's own reader of release names (`The.Matrix.1999.1080p.BluRay.x264`, `Show Name - S01E02 - Title [1080p]`, `[Group] Show - 05 (1080p)`, `1917.2019.1080p`, `Blade.Runner.2049.2017`: the title runs up to the year, season, episode, date, or first release tag; a movie without a year in its name takes the year of its own folder, `The Thing (2011)/The Thing.mkv`; a group of capitals in brackets after a title, such as `(CG)`, is a tag, and a film released again as an `Encore` gives its title without the year it came back, so `Avengers.Endgame.Encore.2026` is found as the 2019 film) plus explicit `S05E14` / `S05 E14` / `S5, E14` / `2x05` / `Season 05 Episode 14` / `Season 05, Episode 14` tokens, `Season NN` and `Specials` folders (`Show/Season 01/04 - Title.mkv`), and show names from the folder above. A season’s folder can say more than its season (`Season 1 (1080p)`, `Season 1 (2011)`, `Show Season 1`, `Show.S01.1080p.WEB-DL`). It then counts for the files that have an episode number. In a season’s folder, `205` is episode 5 of season 2, unless a file beside it has a number such as `199` or `301`, which shows that the season counts past a hundred. An episode numbered without a season (`1. Johnnie - Starship Troopers (1988) Episode 1.mkv`, or `Episode 3.mkv` in the show's folder) is kept without one: the part of its name beside the year is the show, the part before it the episode's title, and TVDb, TMDB, and OMDb are asked for the show's Nth episode rather than for any season. `Show E05`, `Show - 05 - Title`, `[Group] Show - 05 (1080p)` and `One Piece - 1001` are such episodes too, and so is `05 - Title.mkv` in the folder of one dated show (`Show (2019)`). After a dash, a single digit (`Show - 5 - Title`) or a number that ends the name (`Show - 05`) stays a movie’s place in its series, unless the name starts with a group in brackets. A daily show’s file gives the day the episode aired (`Show.2024.03.15.Guest`, or `2024-03-15 - Guest.mkv` in a season’s folder), and KinoChest looks the episode up by that day. Resolutions such as `1920x1080` are never mistaken for episode codes. A record made from a file's name alone is read from the name again on every scan, so it follows improvements to the parser without a key. Samples, trailers, featurettes and other extras are skipped when the setting is on. A folder `Extras` right in the library is the show of that name when its files have a season and an episode number.
3. **Safe, cancellable scanning** — a library can be a local folder or one on a NAS or network share (a mapped drive, a `\\NAS\Video` path, or a mounted share). Adding it, or Rescan, catalogues the videos in its folder and in every sub-folder, however deep: video files of every kind, from the earliest formats to 2026's, by 210 extensions (MP4, QuickTime, and 3GP; Matroska and WebM; AVI, DivX, and Xvid; Windows Media and recorded TV; RealMedia; MPEG-1 and MPEG-2, DVD, HD DVD, Video CD, and Blu-ray; AVCHD, HDV, and camcorders' `.mod` and `.tod`; TiVo, Topfield, and other recorders; Ogg, DV, MXF, and FLV; raw H.264, H.265, H.266, AV1, and APV streams, H.264, H.265 and H.266 also by their open-source encoders' names (`.x264`, `.x265`, `.x266`), which a release that lost its own extension still ends with; cameras' raw and 360° video, Apple Immersive Video, and security cameras' recordings; FLIC, Bink, and other animation and game formats). An extension video shares with other kinds of file (`.ts`, `.dat`, `.mod`, `.ogg`, `.ps`, and 36 more) counts only when the file's first bytes are a video's, so TypeScript, a program's data, tracker music, and Ogg audio are passed over; a changed file with a shared extension is checked again. Disc images, playlists, a disc's index files, pictures (animated or not), sound alone, and the small copies cameras record beside a clip are not videos to KinoChest. Only housekeeping folders are skipped: hidden ones, the recycle bin or trash (`$RECYCLE.BIN`, `.Trash-1000`, a NAS's `#recycle` or `@Recycle`, and the `Network Trash Folder` and `Temporary Items` a Mac leaves on a share), a NAS's snapshot copies of the share (`#snapshot`, `@Recently-Snapshot`, `~snapshot`) and thumbnail folders (`@eaDir`), and folders that are symbolic links, so deleted files and second copies are never catalogued and a scan never leaves the library. Unchanged files are skipped by size + modification time; each show's series record is fetched once per scan (misses included); unmatched files are retried at most weekly so scans stay inside OMDb's daily quota. **Cancel** interrupts even a request in flight. While a library is open, KinoChest watches its folder (Windows' own change notifications, which a network share's server sends too): when a catalogued video is deleted, moved, or renamed outside KinoChest, the library is rescanned by itself a moment after the last change (once the scan running then has ended), and asks before updating the catalogue for missing or renamed paths. A poster is removed only when no other saved entry uses it. A watch that cannot be set up (a share that does not send changes) is named in a message, and one that stops working (a drive asleep or disconnected) is set up again every 30 seconds, rescanning once it works again.
4. **Scan popup** — Library → Add Library… (or **+ Add**) opens the **Scan** popup. At its top are the chosen folder, a progress bar, and, just below the bar, what is being done: looking through the folder, ready to scan, the file being checked or looked up, or done. It first looks through the folder as a scan would, and shows what it holds: its video files, the folders holding them, their total size, how many read as movies and how many as TV episodes (and of how many shows) by their file names, the samples and trailers passed over, which services the videos will be looked up on (or that Settings has no keys yet), whether the folder is already in the sidebar, and the files and folders that could not be read, each named under their count by its path inside the library, in alphabetical order (the lines scroll when they are more than the popup has room for). Nothing is added until **Scan**; **Cancel** leaves everything as it was. The popup follows only the selected library. While KinoChest opens the folder, the progress bar moves without showing a percentage. Once its scan begins, the bar fills as the files are checked, and under it are the files checked out of how many, how many were looked up online, and the time so far, with **Cancel Scan** and **Hide** (which leaves the scan running). When it ends, the bar is full (or stops where a cancel left it), and the popup shows what the library holds (videos, movies, TV shows and their episodes, identified and not, new in this scan, looked up online, already catalogued, moved, removed, total size, how long it took, and the unreadable paths, named as before Scan) and anything to know (a service's trouble, files left for the next scan, a missing key), until it is closed. Other scans (at startup, Rescan, a library chosen in the sidebar) show in a thin progress bar under the toolbar, and only while they run; their message names up to five unreadable paths, and counts the rest.
5. **Messages that take no room** — nothing sits between the toolbar and the view: a message (an error, what an action did, how a scan that found something ended) appears over the bottom of the view for five to fifteen seconds by its length, and a click puts it away sooner. A scan that ended with nothing new, changed, or to know about says nothing.
6. **Background work** — disk operations, scans, metadata lookups and file launches run in the background. Each library has its own queue. The virtualised list draws only visible rows, and marking a video watched updates its row without moving the list. Search results update after a 150 ms pause in typing.
7. **Watched status** — KinoChest marks a video as watched when Windows has started the default media player with it. If the file is missing, no player takes it or Windows asks which program to use, its status stays the same and a message says why. On the info page for a movie or episode, choose **Mark as Watched** or **Mark as Unwatched** below **Play in Default Player**. In List view, use the **Watched** box beside a movie. On a show’s page, each episode has a button showing its current status. Click **Unwatched** to mark the episode as watched or **Watched** to clear the mark. The show’s progress updates with each episode you mark.
8. **Moves and renames** — KinoChest carries over watched status, dates added, shelf choices and manual matches when it can pair the old and new paths uniquely. It looks up renamed titles again when needed. Ambiguous matches are left unpaired. Folder monitoring checks both paths of a rename, including a file renamed over a catalogued video. KinoChest saves the volume and file number with the size and modification time where available. These values help detect a replacement even after a restart. A file moved to another drive can receive a new file number. FAT32 and exFAT, which USB sticks and memory cards use, make up the number from the file’s place in its folder. On those drives KinoChest leaves it out and knows a video by its size and modification time. KinoChest checks the destination again before applying a reviewed move. These checks do not compare the contents of entire videos. An info page or show page that is open when its files leave stays open and says that the file is not at its catalogued location. Once a scan has verified the move, the page continues with the files at their new location. If the files are gone and you approve their removal, the page closes.
9. **Interactive Fix Match** — for an episode, search TVDb by show title (using a saved correction first, then the filename or folder), then TMDB, then OMDb, each when the one before has no match or cannot be searched; for a movie, search TMDB, then OMDb (only the services with a key are searched). A TMDB page address (`https://www.themoviedb.org/movie/603-the-matrix`, a show's, or an episode's, which picks that episode) or ID (`tmdb:movie/603`, `tmdb:tv/1396`), a TVDb show's page address (`https://thetvdb.com/series/breaking-bad`) or ID (`tvdb:81189`), or an IMDb ID or URL for a movie, a series, or an individual episode, can also be pasted, in the box under the title search; with a TMDB token, an IMDb ID is identified on TMDB, as in a scan, before OMDb is asked. **Fix Series Match…**, on a show's page, and **Fix Match…** in a show's menu are for the show itself: the show chosen replaces the title, years, rating, plot, poster, genre and link on its page, which stays open, and each file is found in it by its season and episode number. An IMDb title of the old match that the show chosen does not confirm goes with it. Manual matches are kept by every later scan.
10. **Info pages** — a movie opens with its title and year. An episode opens with its name above the show, season, episode number and year. Without a season, the number reads **Episode 5**. If the episode has no name, the identifying line becomes the heading. On both pages, **File Size** sits at the right of the title. Below the heading, the IMDb rating and running time appear on the left and one genre on the right. Movies also show **RT** (Rotten Tomatoes) and **MC** (Metacritic) scores when available. The plot and technical details appear below. Movie, show and episode pages display your chosen genre. With **Automatic**, they display the first available genre from the provider. All saved genres remain searchable. KinoChest checks for outstanding scores when a library opens and after a scan. A title that OMDb does not list as a movie, or whose data contradicts itself, is passed over. A check that reaches OMDb’s daily limit resumes on the next pass. Use **Previous** and **Next** to read long plots. The controls stay in place. **Close** takes you back to the episode list or library.
11. **Readable catalogue** — each library's catalogue is an AXON Next document of its own in `data/catalogue`, laid out for people to read: a node for each video, its times as date-times in UTC. KinoChest uses `serde_axon` for every library document, settings, keys and single-library exports. See [How data is stored](#how-data-is-stored).
12. **Shelf view with posters** — small covers grouped by genre as described above, or large ones (**Size** on Settings' **View** tab, kept in `settings.axn2` as `covers: normal` or `large`; saving another size lays the shelves out again and decodes the posters anew at it). Only the headings and shelves on screen exist, and only their covers ask for posters; posters are downloaded once, decoded on worker threads at the size they are drawn, and kept in memory up to 96 MB. On the 5,000-video library (release build), choosing a genre costs the UI thread at most 7 ms (the largest has 541 covers), laying its covers out again for a new window width at most 2 ms, a search at most 13 ms even when all 4,600 movies match, and each arriving poster under 0.5 ms.
13. **Dark or light** — **Appearance**, on Settings' **View** tab, switches the app between dark (the default) and light: the sidebar, shelves, list, series page, info page, and dialogs change together, standard controls included. In light mode every button, check box, text field and chooser has a grey frame, so a white control stands out on a white row or dialog: an unchecked check box's is darker and twice as thick, a disabled control's is paler, a text field's turns blue while you type in it, and a filled blue button has none. Saving Settings applies it at once, and `settings.axn2` keeps it (`appearance: dark` or `light`) for the next start.

14. **Right-click menus** — right-clicking a cover, a row in the list, or an episode in the series panel opens the same menu for a movie, a series, and an episode: **Play**, **Info**, its page (**Open on IMDb** or **Open on TVDb**: a series' page for a series, an episode's own for an episode), **Reveal in Folder**, **Mark as Watched** (or **Unwatched**), **Fix Match…**, and **Delete…**. For an episode search or filtered TV result, **Play Matching Episode** and **Reveal Episode in Folder** act on the episode shown. Otherwise **Play** starts the first unwatched episode, or the first episode of a completed show. **Info** opens the series panel. For series actions, **Mark as Watched** marks every episode (**Mark as Unwatched**, once all are), **Fix Match…** matches every episode to the show chosen, keeping any season and episode corrections you saved, and **Delete…** takes every episode. **Delete…** touches nothing until it is answered: it asks *Delete this movie?* (or episode, or show), naming the title, its file and size (a show's episode count and their size), and where the files go, with the folder that goes with them and the number and size of the other files in it, with **Proceed** and **Abort** (clicking outside the question also cancels deletion). A video goes with its folder: the biggest folder that holds it and no other video in the catalogue, short of the library's folder, goes whole, with its subtitles, samples, and artwork, so a movie in a folder of its own takes that folder, a whole show the show's folder, and an episode its season's folder once it is the last one there; a video right in the library's folder, or in a folder that holds other videos, goes on its own. **Proceed** looks through each such folder first, as a scan would, and one that holds a video the catalogue does not have yet (or cannot be read whole, or holds a library's folder) stays, its videos going on their own; it then moves the folders and files to the Recycle Bin one after the other, where each can be restored, takes the videos out of the catalogue, and deletes their posters that no video in any library still shows (a show's goes with its last episode). The message names the folder that went or stayed. Nothing is ever deleted outright: a file or folder the Recycle Bin will not take (on a network share, say) stays where it is, stays catalogued, and the message says why. On a network or removable drive the question says beforehand that Windows normally has no Recycle Bin there. If the drive goes away while the files are being moved, the message says that KinoChest could not check them, and the videos stay in the catalogue until a rescan.
15. **Splash screen** — KinoChest starts with its picture in a frameless window in the middle of the screen, for three seconds, while the library opened last is read; the main window then opens in its place.

## How data is stored

Paths below start in `%ProgramFiles%\KinoChest`. The settings file sits beside `kinochest.exe`. The catalogue, keys, default export, lock file and poster cache are in the `data` subfolder.

### The catalogue — `data/catalogue`

Each library's catalogue is a readable AXON Next document of its own in `data/catalogue`. The document is named after the library's folder, kept to its letters and digits, and a hash of the folder's full path, for example `Videos-3f2a9c0d1e4b5a67.axn2`. On Windows, where a folder's name ignores case, the document's name is in lower case (`videos-3f2a9c0d1e4b5a67.axn2`), the same for every spelling of the folder. Two libraries can contain the same relative filename without sharing watched marks or matches. Video files stay in their original folders, including folders on removable drives and network shares.

```text
axon{edition:"2026"}

# KinoChest's catalogue of one library: every video in the folder below (path), what each
# was found to be, and which have been watched. Times are in UTC.
# KinoChest replaces this file whenever it saves the library, so edit it only while
# KinoChest is closed.

kinochest/library{
  schema:        1
  path:          "D:\\Videos"
  root_identity: "…"

  movie{
    file:         "Arc Light.mkv"
    title:        "Arc Light"
    year:         "2026"
    …
    watched:      true
    shelf_genre:  "Drama"
    added:        ^2026-10-02T08:00:00Z

    details{
      runtime:     "110 min"
      genre:       "Drama"
      plot:        "The final night of a travelling cinema."
      …
    }

    fingerprint{
      size_bytes: 2147483648
      modified:   ^2026-10-01T08:00:00.25Z
    }
  }
}
```

The `kinochest/library` node holds the layout's `schema`, the library's folder (`path`) and the identity of the drive it was last scanned on (`root_identity`). A `movie` or `episode` node follows for each video, in the order of their paths: where the video is in the library (`file`), its fields in the order KinoChest keeps them, then its `details` and its file's `fingerprint` as nodes of their own. Fields that are not set are left out. Times are AXON date-times in UTC: `added`, `last_lookup`, `imdb_rated`, `imdb_listed`, `collection_checked`, `scores_checked`, and the file's `modified`, to the nanosecond. A file whose modification time is unknown has `modified: null`. A time after the year 9999 is written as a number of seconds. The [sample export](examples/sample_media_catalog.axn2) is a complete document.

KinoChest reads a library's document whole when the library opens and replaces it whole when the library is saved. It writes the new text to a temporary file in the same folder, reads it back and checks it, then renames it over the document, so a save cut short leaves the previous document in place. A save never touches another library's document, and a document changes only where its library does: a watched mark changes one line. A watched mark or another edit saves only videos already in the document as the same files. A full scan replaces the library's videos. Fix Match and scans that update only metadata save the affected records together, including any other episodes whose shelf changed. Changes to paths, file fingerprints or library membership require a full comparison. Before deleting the poster of a video taken out, KinoChest reads every library's document. A poster that any video still shows stays, and so does one that a pending or failed save still needs. A document that cannot be read stops the cleanup.

A document is plain AXON Next: comments, blank lines and layout are free, a date-time can carry any offset, and a date alone stands for its first second in UTC. Edit a document only while KinoChest is closed. KinoChest replaces the file at the next save, and a scan writes over edits it did not read. KinoChest reads a document only as the library it was written for: the `path` inside must be the library's folder. A field that KinoChest does not know, a missing field or one of the wrong kind is never dropped or converted. A document that cannot be read stops its library from opening or saving until you correct the file or move it out of the folder. The message names the file and the line of an AXON mistake or the video concerned. A document moved out of the folder while its library is open is written again whole, from the open library, at the next save. Changes still waiting to be saved for a library that is not open are left out when it opens without its document, and KinoChest says so. A document written by a newer KinoChest, with a higher `schema`, is left alone in the same way.

A `movie` or `episode` node holds the file fingerprint, title information, watched status and date added. It can also hold a manual match, shelf choice, provider IDs, poster URL, lookup times and ratings. Movie records can include a collection name, a collection ID and critics’ scores. Episode records include show details and an episode number, with a season number when known. An episode known only by the day it aired has that day as its number, `20240315`, until a service names its season and number. The fingerprint combines file size and modification time, including fractional seconds where available, with the volume and file number (`object`) on drives that give files a lasting number. FAT32 and exFAT drives do not. When several moves share the same size and timestamp, a unique file identity takes precedence over a folder pattern. KinoChest does not hash video contents.

KinoChest recognises swaps, rotations and chains of renames. For example, you might rename Birch to Cedar and then rename Alpine to Birch. Each video keeps its own watched mark, date added, shelf choice and manual match. KinoChest needs a unique drive and file number for each video, with the same file size and modification time as before. It asks for confirmation and checks every affected path again before saving all the moves together. If a file becomes unreadable or has two hard links during a group of renames, KinoChest keeps the affected records until the group can be verified. Rescan once each file is accessible under one name. If a symbolic link or an extra hard link makes the group ambiguous, restore the direct paths before confirming the renames. KinoChest checks for changes to the hard link count during review. A cancelled scan can still add unrelated videos while keeping possible rename destinations available for the next scan.

### Check for gaps in episode ratings

Choose **Browse → Missing Ratings** to list episode files without a valid score in the open library. The sidebar count includes unmatched episodes. Each series has its own heading. The list shows your episode numbers and filenames. Returning to another section restores the shelf or list you were using.

Choose **Find Missing Ratings…** to check eligible episodes across this library. For unmatched files, choose **Find Unmatched…** or open **Fix Match**. If a provider lists episodes in another order, compare the episode titles with your filenames and rescan before searching. A series score never fills an episode gap. A confirmed episode can still lack a published IMDb score.

If a season has missing ratings, its tab shows how many. When a season has only unmatched episodes left to check, use **Find Unmatched…** where available. Use **Fix** beside a file that needs a manual correction.

If a rescan assigned the wrong episode ID, **Find Missing Ratings…** can also check the titles in the filenames. Two independent episodes in that season must confirm the series. A repair requires an unambiguous title and a published IMDb score. KinoChest removes a misplaced episode ID and details belonging to the other file when it cannot recover the correct details. Your local numbering, watched status and shelf choice stay with the file.

When both kinds of gaps are present, **Find Missing Ratings…** and **Find Unmatched…** appear together. The first checks eligible scores. The second opens a review of possible matches. A search started from a season covers the open library. You can cancel a combined search from the series panel.

A series lookup that returns no episode details can still update the show while keeping a verified episode on an unchanged file. For a missing link, keep the episode title in the filename where possible. KinoChest checks the series, season and title before using a written number such as “Episode Eight” to identify “Episode #1.8.” If titles conflict, use **Episode Info** and **Fix** to review that file.

The episode number stays beside the title even when space is tight. The filename remains visible in the row. Episodes have no tooltip. After **Find Missing Ratings…** finishes, check the note on any remaining file. **No score in IMDb data** means the search identified the episode but found no published score in the downloaded ratings. **Episode not listed**, **Title not verified** and **Episode link conflict** call for a closer look at the match. Open **Episode Info** and use **Fix** if needed. These notes last for the current library session.

### Finding matches and ratings together

Choose **Library → Find Matches and Ratings…** to [find unmatched movies and TV episodes](#finding-unmatched) and [fill missing ratings for episodes already matched](#finding-missing-episode-ratings) in a single search. KinoChest downloads each required IMDb file once, up to about 300 MB in total. To stop a search in progress, choose **Library → Cancel IMDb Search**.

When the search finishes, KinoChest automatically saves verified missing ratings for previously matched episodes. New matches still need your approval in **Review Matches**. Cancelling the review leaves those episode rating updates in place.

### Finding an episode

To find an episode, search for the show title, the episode title or the filename. For example, enter “Signal Ridge” to open the show, “North Shore” to find an episode by name, or “Signal Ridge.S02E05.mkv” to find that filename. Episode numbers are for organising the show. Entering a number or code alone does not list episodes from different shows. Enter the full title for shows like “24” or “9-1-1”. If the file itself is named “S02E05.mkv”, enter that complete filename. To find “Signal Ridge.S02E05.mkv”, include the show name. Within a show, KinoChest opens a matching filename first, then an exact episode title, then a partial match. For example, “North Shore” takes priority over “North Shore Revisited” even if it comes later in the season. Open a result in Shelf or List to bring the matching episode into view. Click its row to see the file’s technical details.

Paste a video path from File Explorer to find one copy. You can include the surrounding quotation marks. A path relative to the current library also works. If the file is missing, outside the library or ambiguous, the search returns no result. Enter just the filename to see copies in different folders. When two movie rows or two episodes in the same season share a filename, the rows show their folders. A complete show title still opens the series. If an episode title matches only part of the show name, KinoChest opens the episode with that title. With a pasted video path, Surprise Me can only choose that file, and only if it is unwatched.

### Finding unmatched

Choose **Unmatched** in the sidebar to clear the search box and see all files that need attention. The heading counts movies and TV episodes separately. In **List**, the show’s row gives the number of unmatched episodes. Choose **Episodes** to see which files carry the **Unmatched** label.

Once the scan and daily ratings check finish, click **Find Unmatched…** beside the heading in **Shelf** or **List**. You can also choose **Library → Find Unmatched…** from any view. KinoChest checks **Movies** and **Television** together in the open library, regardless of which category you are viewing. You can run this search immediately after a scan without waiting for the weekly retry.

The confirmation counts the movies and episode files KinoChest can check. Files with conflicting or protected information may need **Fix Match…**. If all remaining files need individual attention, KinoChest explains that before downloading anything.

Confirm the download of public IMDb data. A movie-only search uses about 240 MB. A search that includes TV episodes can use up to about 300 MB. KinoChest compares titles locally, sends no filenames or paths to IMDb and discards the downloads. When checking unmatched TV episodes, KinoChest keeps a temporary copy of the compressed title list in the data folder. It removes the copy when the check ends, even if you cancel. No API key is required. To stop the search, choose **Library → Cancel Match Search**.

In **Review Matches**, TV suggestions appear in series, season and episode order. Every box starts unticked. Compare the filename with the title and click **IMDb** to check it. Tick only the files you recognise. The footer counts selected movies and TV episodes separately.

Choose **All**, **Movies**, **Television** or **Selected** and search by show, movie or episode title, filename or IMDb ID. **Clear** removes the search text and keeps the current view. Neither searching nor switching views changes your ticks. If two files differ only in capitalisation, paste the path directly from File Explorer to select the right copy.

A **Possible match** needs your individual approval. Compare the title, year and episode information. Ticking another result for the same file replaces the previous choice, even if a filter hides it.

**Select Shown** ticks the clear suggestions in the current search and filter. It skips possible matches and keeps any you chose yourself. **Clear Shown** unticks all visible results. The footer counts selections across all views.

**Undo** restores the selection from immediately before the last group change. You can change the search or filter first. Ticking or unticking a row by hand clears Undo. Closing the review also clears it.

If any ticked files are out of view because of a filter, **Review Selected** clears the search and shows all your choices together. It saves nothing. Untick any file you want to leave for later. **Apply Selected** checks your choices again, applies eligible matches and reports how many files still need attention. **Cancel** discards the suggestions.

Approving one episode leaves the others unmatched. For a show with four episodes and one approval, **Unmatched** lists three files and the row reads **4 episodes · 3 unmatched**. Open **Episodes** to see all four together. KinoChest uses the show’s folder, local name and available year to keep the episodes together when one approved IMDb series fits. When an episode has no year, a folder named for the show can supply its year. Conflicting series identities or release years keep uncertain groups separate. The display grouping gives the other files no provider IDs or ratings. If the show appears twice, reopening the library rebuilds the grouping automatically.

| Files | How to review a suggestion |
|---|---|
| TV episodes | Check the show, season and episode number. KinoChest looks up the series or miniseries by title and, when available, its start year. It verifies the episode against IMDb’s listing. If the start year differs by one, KinoChest flags the difference and requires a matching episode title and number. The episode rating and the overall show rating are separate. |
| Individual films | Check the title and release year. Compare remakes or nearby release years individually. A missing genre does not prevent a match. |
| Numbered collections | Check that the file numbers follow the release order. For a complete sequence without an existing match, review the proposed films individually. KinoChest checks both the primary and original IMDb titles for conflicting film numbers. |
| A miniseries split across files | The parts must share a folder, title and release year, with consecutive part numbers starting at 1. If a file says “Part 2 of 3”, all three parts must be present. Approving a part under a translated title preserves the filename link for the next search. The suggestion refers to the whole miniseries. Each file remains separate under **Movies**. The rating, when available, belongs to the entire production. |

A **Check spelling** row needs a matching series title, start year and episode number. Two other episodes with distinct matching titles must confirm the same numbering, and a competing episode blocks the suggestion. The review checks the supporting files as well as your selection. It also checks for a conflicting saved episode before applying a match. This extra comparison is limited to **Find Unmatched…** and **Find Matches and Ratings…**. It never supplies a guessed ID to automatic rating checks.

Approved choices are saved as manual matches. Later scans keep them. Existing matches, paths, watched marks, shelf choices and dates added stay intact. Posters and detailed plots may require another service. For files left unresolved, use **Fix Match**.

### Fixing missing genres

If a file is both **Unmatched** and **Unsorted**, run **Find Unmatched…** first. If a matched movie or TV show still lacks a genre, choose [**Library → Fix Unsorted…**](Help/browsing.html#fix-unsorted). The check covers the open library and uses saved movie or series IDs. It skips unmatched files, manual shelves and titles that already have genres. You can also choose a genre on the info page.

### Finding missing episode ratings

Open a show and select a season. The score beside each episode belongs to that episode. The series score appears under the show’s title. **No rating** means the episode has no valid score in the catalogue. A rescan can correct episode order using the filenames. It does not run the full title search.

Select **Find Missing Ratings…** to check all eligible episodes in this library. The confirmation shows how many episodes KinoChest can check. The episode rows show any new scores when the search finishes.

Choose **Library → Find Missing Episode Ratings…** after the current scan and daily ratings check finish. KinoChest counts the episodes it can check and reports how many need more IMDb details. If no rating can be checked, it points you to **Fix Match** without starting a download. When it has to look up episode titles, it can read about 300 MB of compressed public IMDb files. It checks the series and episode title locally, keeps existing scores and leaves ambiguous matches alone. The larger title list is read as a stream and discarded. To stop, choose **Library → Cancel Episode Rating Search**. This action requires no provider key.

A saved episode page can identify the episode even if IMDb has no season or episode number. The manual search verifies that the page appears under a single series and agrees with any saved IMDb series ID. It leaves your local numbering alone. For a known series with neither an episode ID nor a usable title, it can use an unambiguous number if there is no TVDb or TMDB episode ID. It keeps conflicting records for review. Numbered assignments are checked against current and hidden files. Series scores and episode scores are verified separately.

Separated episode codes such as `S02.E05`, `S2 E5` and `Season 2 Episode 5` retain a following episode title. A range such as `S2 E5 and 6` supplies no title evidence for the first episode alone.

### Exporting and importing one library

1. Open the library, let its scan finish and choose **Library → Export Catalogue…**. An export requires a recorded root identity and at least one video with a usable modification time. It includes metadata for all catalogued videos, including hidden extras. Use the suggested `data/media_catalog.axn2` or another new `.axn2` filename. Existing files are never overwritten. KinoChest reserves the names `settings.axn2` and `data/keys.axn2` and writes no export into `data/catalogue`, where it keeps the libraries. It reads the finished file back and compares its content with what it wrote.
2. To restore metadata, open the same library and rescan it first. Choose **Library → Import Catalogue…** and select a saved catalogue export. KinoChest verifies the actual library root before and after checking the files. The folder and root identity must match the export. An empty or unverifiable identity stops the import.
3. KinoChest compares each relative path and fingerprint in the export with the catalogue and file on disk. On Windows, paths differing only in capitalisation can match if both identify the same file. Missing, changed or unreadable videos and those without usable timestamps are skipped. KinoChest reports the matched and skipped counts. A recorded date added in the export takes precedence. When the export has no date for a video, KinoChest keeps its current date added. Only metadata changes. The original folder watch stays active. If a video leaves the folder during import, KinoChest completes the import before rescanning. A change to the export document itself stops the import.

An import that would clear watched marks asks first. If another file or folder window is open, the question waits until that window is closed, and a rescan waits for the answer.

KinoChest handles one import or export at a time and keeps the window open until it finishes. An import makes no changes if the open library changes during the operation, no records match, or the export is incomplete, malformed, incompatible or contains duplicate or unsafe paths. Keep exports private because they contain file paths and viewing history.

An export is laid out as the catalogue keeps a library (see [The catalogue](#the-catalogue--datacatalogue)), under a comment saying what the file is, as in the [sample export](examples/sample_media_catalog.axn2).

### Backups and pending changes

To back up all libraries, finish pending saves, close KinoChest and copy the `data/catalogue` folder to a safe location. Copy `settings.axn2` and `data/keys.axn2` separately to keep settings and credentials too. Keep the keys private. To restore a backup, close KinoChest before replacing any files. Use the export command for a copy of one library.

- Only one running copy can write to the installed library. The operating system releases the lock on `data/kinochest.lock` when the process exits. Leave the lock file in place. When it opens the catalogue, KinoChest deletes the temporary files that saves cut short in an earlier session left in `data/catalogue`.
- KinoChest retains the newest unsaved copy of a library when you switch folders. On Windows, changing the capitalisation or slash direction of a path keeps the same save queue and sidebar entry.
- When you close the window during **Play** or **Fix Match**, KinoChest waits for the result and saves any changes. **Keep editing** cancels the close request. **Exit anyway** can discard the result.
- When Settings has unsaved edits, choose **Save** or **Cancel** before closing the window. **Unsaved changes** appears for failed or pending writes. **Keep editing** cancels a close request. If the keys were saved before a preferences write failed, a retry preserves any later edits to those keys. After a temporary catalogue read or write error clears, choose **Retry saves** to resubmit outstanding changes. **Exit anyway** allows queued writes to finish within the shutdown deadline. Changes still unsaved when the process ends can be lost.
- Video keys are relative to the library. Each library has a path and, where available, a `root_identity`. If a different drive or directory appears at the same path, continue only if it is the same collection after a move or restore. Otherwise cancel and reconnect the original drive. A library selected under a different path opens separately. A scan asks for confirmation before reconciling missing or renamed paths. Unreadable subfolders and cancelled walks do not authorise removals. Choosing Continue starts another check of the affected paths. If a missing file has returned, the drive has changed or a replacement no longer matches the scan, the catalogue stays as it was. If the folder watcher has already reported another change, KinoChest rescans automatically after rejecting the stale review. Otherwise check the drive and rescan. A recognised move can retain the existing title and viewing history while a provider is unavailable.

### Settings — `settings.axn2` and `data/keys.axn2`

Click **Settings** between **Library** and **Help** on the menu bar. The Settings window opens on the **Keys** tab, where you can enter or import your OMDb and TVDb keys, TVDb PIN and TMDB token. Use the **Scanning** tab to change startup rescans or the handling of extras. Use the **View** tab to change the appearance and cover size. You can switch tabs before choosing **Save** to apply your changes or **Cancel** to discard them.

KinoChest saves settings beside `kinochest.exe` and credentials in the `data` subfolder. `settings.axn2` contains the `kinochest/config` node for libraries and preferences. `data/keys.axn2` contains the `kinochest/keys` node for provider credentials. Both documents begin with `axon{edition:"2026"}`. Each group has a comment and each setting has its own line.

`settings.axn2` holds the libraries (`open`, the folder KinoChest opens at startup, or `null`, and a `library` node for each), the options on Settings' **Scanning** tab, how a library is shown (each choice a word: `layout: shelf` or `list`, `appearance: dark` or `light`, `covers: normal` or `large`), and when an OMDb key, a TMDB token and a TVDb key were added (date-times in UTC, `null` until then; videos left unmatched before then are looked up with them at the next scan):

```
axon{edition:"2026"}

# KinoChest's settings: its libraries, and what was chosen in Settings and on the toolbar.
# The keys are in data/keys.axn2.

kinochest/config{
  # The libraries, and the one KinoChest opens at startup (the last one open)
  libraries{
    open: "D:\\Videos"

    library{
      name: "Videos"
      path: "D:\\Videos"
    }

    library{
      name: "TV"
      path: "\\\\NAS\\TV"
    }
  }

  # From Settings: rescan the last library at startup, and ignore samples, trailers,
  # and other extras
  scanning{
    rescan_on_startup: true
    ignore_extras:     true
  }

  # How a library is shown: on shelves or as a list (the toolbar's Shelf and List), and
  # from Settings, dark or light (Appearance) with normal or large covers and rows (Size)
  view{
    layout:     shelf
    appearance: dark
    covers:     normal
  }

  # When an OMDb key, a TMDB token and a TVDb key were added (in UTC): the videos
  # left unmatched before then are looked up with them at the next scan
  lookups{
    omdb_key_added:   ^2026-11-24T23:08:20Z
    tmdb_token_added: ^2026-11-24T23:13:19Z
    tvdb_key_added:   ^2026-11-24T23:10:40Z
  }
}
```

`data/keys.axn2` holds a node for each service, each with a comment naming its key in Settings' words and the key itself on its own line, written even when empty so it has a line to fill in:

```
axon{edition:"2026"}

# The keys KinoChest looks titles and posters up with.
# They are kept here in plain text, so keep this file private.

kinochest/keys{
  # OMDb API Key, for movies and IMDb ratings (a free key from omdbapi.com)
  omdb{
    api_key: "…"
  }

  # TMDB API Read Access Token, for movies, TV shows and posters
  # (the long token on themoviedb.org, not the API Key)
  tmdb{
    read_access_token: "…"
  }

  # TVDb API Key and PIN, for TV shows
  # (the PIN only for a subscriber-supported key)
  tvdb{
    api_key: "…"
    pin:     ""
  }
}
```

When editing settings by hand, you can omit the header and comments and reorder groups and settings. A blank value such as `open:` or a `null` value leaves the setting unset. Choices then use their defaults. A choice can be a string such as `"list"`. Times can be dates (`^2026-11-24`), date-times with an offset (`^2026-11-24T16:10:40-07:00`), or Unix seconds. KinoChest skips libraries without a folder and ignores unknown groups, services and fields.

To restore provider credentials, choose **Import Keys…** and select a backup of `data/keys.axn2`. The Keys tab displays credentials in plain text. The file and any recovery copies containing credentials are plain text and should be kept private.

KinoChest creates `settings.axn2` on first use. It can recover unambiguous values from damaged settings after preserving the original. It avoids guessing between duplicate groups, discarded values and incompatible documents. A non-UTF-8 file can be preserved separately while the other file remains usable. New settings files and backups on Unix use owner-only permissions.

**Import Keys…** reads the chosen `data/keys.axn2` in the background. It skips a short TMDB API key while accepting other valid credentials in the same file. Use the long TMDB API Read Access Token. A successful import applies the credentials in the file and preserves unsaved changes to other settings. Closing Settings, starting another import or changing saved or unsaved credentials invalidates the earlier result. The source file stays unchanged.

To change preferences while KinoChest is running and keep the current sidebar, omit the entire `libraries` section. An explicit `libraries{ open:null }` with no library entries clears the sidebar and closes the open library. Removing a sidebar entry leaves both the videos and the library's document in `data/catalogue` intact. Equivalent ordinary and extended Windows drive or network paths use the same sidebar entry.

KinoChest checks for changes to the settings files every two seconds. It clears saved credentials only after repeated checks confirm that `data/keys.axn2` is missing. It updates untouched fields in an open Settings window and preserves edits still being typed. If the same field changed in both places, Save applies your edits and Cancel leaves the external value in force. Replacing or removing credentials stops the previous scan and refreshes the open library with the current settings. An IMDb search and an open **Review Matches** go on, ticks included, and the rescan waits for them. A search that asks the service whose key changed is cancelled.

The TVDb project key and subscriber PIN are treated as a pair. Editing either field keeps both together if the file changes before you save. Settings messages appear above the Save and Cancel buttons.

To edit `settings.axn2` by hand, use an editor that can save changes directly to the existing file. Windows protects the surrounding program folder. Windows line endings and tabs are fine. In an AXON string a backslash starts an escape, so a Windows path is written with doubled backslashes (`path: "D:\\Videos"`), as the app writes it. The keys are stored in `data/keys.axn2` in plain text; `settings.axn2` holds none.

### Posters — `data/posters`

- KinoChest creates `data/posters/movies` and `data/posters/tvshows` as it downloads covers. Episodes of the same show share a cover.
- KinoChest caches poster files under names derived from their URLs. Only images that decode are kept, at most 8 MB each and 4096 pixels a side. The app writes each file atomically. If you remove the cache, KinoChest downloads posters again as covers come into view. After a deletion or scan removes a video, KinoChest can remove its poster once the catalogue shows that no other entry in any library uses it. This works the same whether KinoChest is installed or run from its own folder.
- The poster URL (TVDb's or TMDB's for a title one of them identified, else OMDb's) is stored in the catalogue when a title is looked up; TMDB's posters are fetched 342 pixels wide, over four times a cover's width. If the URL is missing, KinoChest looks it up by IMDb ID the first time the cover comes into view, on TMDB when it has a token (it has no daily limit), else on OMDb (one request per title, counted against the daily quota), and a successful result is saved in the catalogue. If a poster is unavailable, the title can still appear without a cover. A source that refuses its key, or whose daily limit is used up, is not asked again until a key is changed in Settings; when neither can be asked, these lookups stop.
- KinoChest checks the requested cover dimensions again when display scaling changes. It reloads visible covers at the new size and can replace damaged cache entries after validating a new download.
- Decoded posters stay in memory up to 96 MB (about 2,500 covers at 100 % display scaling); beyond that the least recently shown ones are dropped and decoded again from the `data/posters` folder when they come back into view.

## Scanning and editing

The UI thread holds the open library in memory. Disk workers process requests in order for each library, so reopening a library waits for its pending saves. Settings have their own queue. A library still opening after 5 seconds, or a scan without progress for 15 seconds, gets a note in a message (or in the Scan popup while it follows the scan), and Cancel abandons a scan that has not stopped after 3 seconds. A scan works from a snapshot, looks up what changed, and hands its findings back to be merged. Because of that, marking videos watched or using Fix Match **during** a scan is safe: the merge keeps those newer edits. Entries are removed only after a complete scan, never beneath a folder that could not be read, and never when the scan was cancelled.

If a file has changed and a service is offline or reports no match, KinoChest asks before clearing the previous automatic match. **Continue** accepts the replacement, uses its filename and allows a later scan to look it up again. **Cancel** keeps the previous catalogue. Matches approved in **Review Matches** or chosen with **Fix Match** stay pinned. KinoChest pauses library changes while it moves files to the Recycle Bin.

OMDb, TVDb, and TMDB problems (a refused key, PIN, or token, OMDb's daily limit reached, no connection) are reported in a message; a service that refuses its key, or fails three times in a row over at least two titles, is not asked again for the rest of the scan, and files that could not be looked up are retried on the next scan, including those OMDb alone could not identify while TVDb or TMDB was unavailable (marked unmatched, they would wait a week). A service that answers but contradicts itself about a title has not failed. The title counts as not found there, and the others go on. Error messages never contain the OMDb request URL, which carries its API key, nor TVDb's key, PIN, or token, nor TMDB's token.

## Where titles come from

| | TV episodes | Movies |
|---|---|---|
| Identified by | **TVDb**, **TMDB** or OMDb during scans, or an IMDb suggestion you approve in [Find Unmatched](#finding-unmatched) | **TMDB** or OMDb during scans, or an IMDb suggestion you approve in [Find Unmatched](#finding-unmatched) |
| Titles, plots, runtimes | TVDb's or TMDB's (English where they have them) | TMDB's, else OMDb's |
| IMDb rating | IMDb's own (its daily ratings file), by the episode's IMDb ID and the show's; an episode's rating is its own, never the show's, which is shown on the show's page; else OMDb's | IMDb’s daily file, using an ID from TMDB, OMDb or your approved match. OMDb can also provide a rating. |
| IMDb links | TVDb, TMDB or OMDb data checked against IMDb listings, or a match you approve | OMDb, TMDB or the IMDb title you approve |
| Pages the buttons open | TVDb's (the episode's own, and its series'), else IMDb's, else TMDB's | IMDb's, else TMDB's |
| Genres | OMDb's (IMDb's), else TVDb's or TMDB's | OMDb's (IMDb's), else TMDB's |
| Director (catalogue only) | OMDb's (IMDb's), else TMDB's | OMDb's (IMDb's), else TMDB's |
| Poster | TVDb's or TMDB's show poster, else OMDb's | TMDB's, else OMDb's |
| Series of movies | — | TMDB's collection, by the movie's TMDB ID, else its IMDb ID |

- **TVDb** finds each show once per scan by name (and the year in a folder name, when there is one), with its whole episode list in aired order, the numbering release files use (or the show's default order when TVDb has no aired order for it), specials (season 0) included; a folder of 50 episodes costs one search, one series request, and one request per 500 episodes. Its genre names are spelt as IMDb spells them (Science Fiction → Sci-Fi, Reality → Reality-TV), so a show sits on the same genre shelf whichever service identified it.
- **TMDB** finds each movie and show once per scan by name and year, then its details, and for a show each season its files are in, all cached for the scan: a movie costs a search and a details request (and one for its directors when IMDb's are not to hand), a show a search, the show, and one request per season. A movie is the search hit with the same title or original title from the file's year or a year either side (the nearest), else the same title found by searching with the apostrophe a release name drops from a possessive first word, else, for a file with a year, TMDB's best match from that year that carries every word of the file's title (`Borat` (2006) for `Borat: Cultural Learnings of America…`), never a short, so `Vacation Footage (2015)` is not taken for `Vacation` (2015). A show is the hit with the same title from the file's year, else from any year (a release name's country picks that country's show: `The Office US`), else TMDB's best match carrying every word of the title. An episode without a season is the show's Nth, counted through its seasons, specials aside. TMDB's genre names are spelt as IMDb spells them (Science Fiction → Sci-Fi, Action & Adventure → Action, Adventure, Kids → Family), so a title sits on the same genre shelf whichever service identified it.
- **Daily shows.** The day in a file’s name is looked up in TVDb’s episode list, in the TMDB season that was on the air that day, or on OMDb. During a scan a show counts only if it lists that day. Otherwise the file stays unmatched, with the day in place of its number, and is asked about again after a week. In **Fix Match** the show you choose is kept.
- **OMDb** then adds IMDb's data: one request per movie TMDB identified, and one per show and one per episode, with up to one additional listing per season for missing scores after regular lookups. OMDb's own matching spends several requests on a movie, so with TMDB identifying movies a scan uses far less of OMDb's daily limit. When the limit runs out (or OMDb cannot be reached), titles TVDb or TMDB identified are still catalogued with their titles and plots, and their IMDb ratings and links are fetched on a later scan.
- **Episode ratings** come from IMDb for the individual episode. An episode without an IMDb rating shows no score. The show’s overall rating appears on its own page.
- **How OMDb is asked.** OMDb's title lookup is taken when it answers with the same title (titles compare without case, punctuation, or a leading "The": `Cutters Way` is `Cutter's Way`); it can miss a title that differs by punctuation or a year, and answer one it does not have with another (`The Wicker Man` (1973) with a talk show of that name). Otherwise OMDb's search is asked for the same title in the file's year, else a year either side (release names and IMDb often disagree by one), or for a file with no year, the first; a movie named after its franchise and a number (`Pirates of the Caribbean 3`) is that film of the franchise, counting its feature films in order of release, shorts aside (or the one whose title carries the number, as `Rocky III`); and a possessive first word written without its apostrophe is tried with it. A movie lookup never settles for a short or a talk show of another name. Release tags after the title (`Future Shock - CRB - CG`) are left out of it.
- **Automatic lookups** can fall back to OMDb when TVDb or TMDB has no match. If you add a TVDb key or TMDB token, the next scan checks the relevant unmatched videos with that service without waiting for the weekly retry.
- **TV opens TVDb's pages.** **Series Info**, in the list and on a show's page, opens the show's page on TVDb. **Open on TVDb**, on an episode's info page (which its **Episode Info** opens) and in its right-click menu, opens the episode's own page there, with more about it than its info page in the app shows. A show's page is taken from whichever of its episodes TVDb identified; a show or an episode TVDb did not identify opens its IMDb page instead (the button then reads **Open on IMDb**), else TMDB's, and an episode no site has a page for has nothing to open, never its show's page. A movie's **IMDb** button, and **Open on IMDb** on its info page, open its IMDb page, else TMDB's (**TMDB**, **Open on TMDB**).
- Choose **Plot** on a show’s page to read the description stored with its episodes. Choose **Show Episodes** to return to the list. KinoChest uses TVDb’s overview, TMDB’s overview or IMDb’s plot from OMDb. If the description is missing, opening the page prompts a background lookup when a relevant key is available.
- **A show’s rating** appears below its title, beside its years and episode count. KinoChest stores this rating with the episodes. If the series has no rating when you open its page, KinoChest asks OMDb for it along with any missing plot. A later rating from IMDb replaces the one from OMDb.
- **IMDb's ratings are IMDb's own.** OMDb's copy of IMDb's data misses ratings IMDb has (episodes OMDb knows without their ratings, a show too new for OMDb to have) and keeps others long after IMDb's have moved, so a title's rating is taken from the files IMDb publishes daily for personal and non-commercial use, at `https://datasets.imdbws.com/`, with no key: `title.ratings.tsv.gz` (about 9 MB, every rated title) when a rating is due, a new title's at once and every title's a day after they were last taken (`imdb_rated` in the catalogue), and `title.episode.tsv.gz` (about 56 MB) only when an episode OMDb gave no IMDb ID is to be looked for, found by its show and numbers (counted through the seasons for an `Episode N` file) and given its IMDb ID and page (`imdb_listed`; an episode IMDb does not list yet is looked for again a week later). The files are read as they download, gzip unpacked with flate2, keeping only what the library needs; a ratings file taken earlier in the session serves within its day, passes run one at a time in the background (when a library opens, after a scan, after Fix Match), and a title IMDb has not rated keeps OMDb's rating. A rating OMDb gives a scan makes IMDb's own due again. About KinoChest credits IMDb as IMDb asks; a download that fails is said once a session and tried again at the next pass.
- **A series of movies** is TMDB's collection. A movie TMDB identifies in a scan takes its series from the same details request. Every other movie is asked about in the background, while a TMDB token is set (when a library opens, after a scan, after Fix Match, one pass at a time): a new movie at once and every movie a month after it was last asked (`collection_checked`), by its TMDB ID, or for a movie OMDb identified, by its IMDb ID through TMDB's find, a request or two per movie. The answer is kept as `collection` and `collection_tmdb_id`, and the views sort again when a series changes; a movie a scan looks up again keeps its series while it is the same movie (the same IMDb ID). A pass TMDB stops (a refused token, no connection) keeps what it was told, says why once a session, and leaves the rest to the next pass. An error over a single movie does not stop it.
- **TVDb keys:** TVDb issues API keys to projects, not to individual users. Register this app on [TVDb's API key page](https://www.thetvdb.com/dashboard/account/apikey) and enter the key on the **Keys** tab of **Settings**; a subscriber-supported key also needs each user's TVDb subscriber PIN, entered next to it. The key and PIN are sent only in the body of TVDb's login request, and the token it returns only in a request header.
- **TMDB's token:** with a free account on [themoviedb.org](https://www.themoviedb.org), request an API key under your account's **Settings → API** (TMDB asks for an application name and URL; `https://localhost` does for the URL). Enter the **API Read Access Token** (the long one) on the **Keys** tab of **Settings** in KinoChest, not the API Key: the token is sent only in a request header, while the API Key works only in URLs, so KinoChest refuses it with a note saying which to paste.

Changes to the Add Library filter refresh the file count for the selected folder. Provider changes refresh the service advice without another folder walk. In Fix Match, changing the title, year or credentials clears outdated results. Search again to see the new matches.

## Release numbering

KinoChest uses `majorVersion.minorVersion.bugFix`. A major release resets the minor and bug-fix digits to zero. The bug-fix digit runs from 0 through 9. After 9, the minor version advances and the bug-fix digit returns to zero.

## Requirements & Running

Cargo downloads every library in the version that `Cargo.lock` names. The manifest pins `serde_axon` to `=1.2.0`, and Slint with its build tools to `=1.19.1`. The HTTP client uses the operating system’s TLS backend. [Dependencies](DEPENDENCIES.md) lists what each library is for.

- **Rust 1.96+** (Edition 2024; required by `serde_axon` 1.2.0)
- A [TMDB](https://www.themoviedb.org) API Read Access Token or a free [OMDb API Key](https://www.omdbapi.com/apikey.aspx), or both (TMDB identifies titles without a daily limit; OMDb adds IMDb ratings), entered on the **Keys** tab of **Settings**, and optionally a [TVDb](https://www.thetvdb.com/dashboard/account/apikey) API key (and PIN, for a subscriber-supported key) for TV shows. Saving a new or changed key scans the open library at once, so its titles are looked up without pressing Rescan
- **Linux build packages:** `pkg-config`, `libssl-dev` (reqwest uses the system TLS library), and `libfontconfig1-dev` (Slint's text stack). Windows needs nothing extra.
- Linux runtime: X11 or Wayland with `libxkbcommon`. Without working OpenGL, run with `SLINT_BACKEND=winit-software`.
- Windows: release builds are GUI-subsystem executables, so no console window opens next to the app (debug builds keep it for diagnostics).
- **Building for Windows** builds the program's icon into the exe with a resource compiler: the Windows SDK's `rc.exe` for MSVC builds (it comes with the Visual Studio Build Tools the MSVC toolchain already needs), MinGW's `windres` for GNU builds, and `x86_64-w64-mingw32-windres` when cross-building from Linux. Builds for other systems need none.

```bash
cargo test --locked
cargo run --locked --release
```

The executable is `kinochest` (`kinochest.exe` on Windows), in `target/release/`.

The tests cover title parsing, scans, file identity, matching, catalogue and settings documents, backups, service responses, sorting and the worker scheduler. The engines of Setup and the uninstaller have tests of their own for verification, repair and removal. See the [contribution guide](CONTRIBUTING.md#test-a-change) for the commands and the [Setup guide](installer/README.md#building) for packaging.

## Licence

Copyright © 2026 Michael Lauzon. KinoChest is free software under the [GNU General Public License, version 3 only](LICENSE) (`GPL-3.0-only`). The Windows installation includes the full text in `KinoChest-GPLv3.txt`. You can also [read the licence offline](Help/licence.html).

KinoChest uses [Slint](https://slint.dev/) for its desktop interface and [AXON Next](https://github.com/axonnext/AXONNext) for its data files. Third-party components retain their own licences and copyright notices. See [Third-party notices](THIRD-PARTY-NOTICES.txt) and [Dependencies](DEPENDENCIES.md) for details.

### Information providers

Movie and TV metadata comes from [TMDB](https://www.themoviedb.org), [TVDb](https://www.thetvdb.com) and [OMDb](https://www.omdbapi.com). You can contribute missing information to TMDB and TVDb or subscribe to TVDb.

This product uses the TMDB API but is not endorsed or certified by TMDB. The [TMDB logo](https://www.themoviedb.org/about/logos-attribution) in **Help → About KinoChest** is TMDB’s trademark and is used for attribution.

Information courtesy of IMDb ([https://www.imdb.com](https://www.imdb.com)). Used with permission.
