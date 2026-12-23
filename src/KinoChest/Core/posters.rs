//! Poster images for the shelf view, fetched and decoded off the UI thread.
//!
//! The shelf asks for the posters of the covers in view. A few worker threads then, for each
//! request (newest first, since those are the covers on screen):
//!
//! 1. look up the poster URL by IMDb ID when no URL was saved or its image is gone (404/410
//!    or a complete response containing a text page),
//!    on TMDB when it has a token, else on OMDb
//!    (see [`PosterLookup`]). When no source can be asked any more (refused keys, a used-up daily
//!    limit), lookups stop until the keys change;
//! 2. download the image once into the poster cache: a movie's into
//!    its `movies` folder, a TV show's into `tvshows` (see [`PosterKind`]). Posters are a cache:
//!    they are not part of the catalog, which stays small, and can be deleted at any time;
//! 3. decode the image, scale it to the cover's pixel size and hand the pixels to the UI.
//!
//! Covers with the same source, fallback IMDb ID, folder and size share one job. Outcomes
//! carry the library and key generations so a delayed reply cannot change the next catalogue.
//! Decoded posters are kept in a memory-bounded [`PosterLru`] on the UI side.

use crate::Core::{
    models::PosterKind,
    omdb::{OmdbClient, OmdbError},
    parallel, resources,
    tmdb::{TmdbClient, TmdbError, TmdbToken},
};
use image::{GenericImageView, ImageDecoder, RgbaImage, metadata::Orientation};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{Read, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

/// The provider ceiling still applies even on machines with many free cores.
const MAX_WORKERS: usize = 3;
/// Share each CPU and memory sample across a burst of cover requests.
const RESOURCE_INTERVAL: Duration = Duration::from_millis(500);
/// Reuse workers while scrolling, then let the shelf go completely idle.
const WORKER_IDLE: Duration = Duration::from_secs(1);
/// Poster files larger than this are refused (posters are tens of kilobytes).
const MAX_POSTER_BYTES: u64 = 8 * 1024 * 1024;
/// A poster that could not be had is not asked for again for this long.
const RETRY_AFTER: Duration = Duration::from_secs(10 * 60);
/// At most this many requests wait; beyond it the oldest is dropped. Scrolling quickly through a
/// big library asks for every cover it passes, and only the latest ones are still on screen (a
/// dropped cover asks again when it is next shown).
const MAX_QUEUED: usize = 256;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(20);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
/// Largest poster side accepted, in pixels. OMDb posters are 300 px wide and TMDB's 342 px as
/// fetched; this leaves room for large artwork while refusing an image that would decode to
/// hundreds of megabytes (a small, highly compressed file can describe a huge image).
const MAX_POSTER_SIDE: u32 = 4096;
/// Most memory one decode may use, the decoded image included.
const MAX_DECODE_BYTES: u64 = 96 * 1024 * 1024;
/// The floating-point resampling buffer and both copies of the output pixels combined.
const MAX_RESIZE_BYTES: u64 = 64 * 1024 * 1024;
/// A temporary file left by a write that was cut short (the app closed mid-download) is removed
/// once it is this old.
const STALE_TEMP_AGE: Duration = Duration::from_secs(60 * 60);
/// Bound the number of open handles held for ordered cache cleanup.
const CACHE_BATCH: usize = 64;

/// Installed copies keep the cache beside the catalogue under data.
/// A portable copy stores posters next to settings.axn2.
pub fn posters_dir(config_path: &Path) -> PathBuf {
    if config_path
        .file_name()
        .is_some_and(|n| n == crate::Core::axon_store::CONFIG_AXN2_FILE)
        && config_path.with_file_name("KinoChest.install").is_file()
    {
        return config_path.with_file_name("data").join("posters");
    }
    config_path.with_file_name("posters")
}

/// The posters folder of the copy whose catalogue folder is `catalogue` (`data/catalogue`): the
/// one [`posters_dir`] gives for that copy's settings, `data/posters` when it is installed and
/// `posters` beside the program when it is not. A catalogue folder anywhere else keeps its
/// posters beside it.
pub fn catalogue_posters_dir(catalogue: &Path) -> PathBuf {
    let program = catalogue
        .parent()
        .filter(|data| data.file_name().is_some_and(|name| name == "data"))
        .and_then(Path::parent)
        .filter(|program| !program.as_os_str().is_empty());
    match program {
        Some(program) => posters_dir(&program.join(crate::Core::axon_store::CONFIG_AXN2_FILE)),
        None => catalogue.with_file_name("posters"),
    }
}

/// Use the same missing-address rule for cache keys and download jobs.
pub(crate) fn poster_address(url: &str) -> &str {
    if crate::Core::scores::missing(url) {
        ""
    } else {
        url.trim()
    }
}

/// What a poster is known by: its URL, or `imdb:<id>` while the URL is not known yet. Empty when
/// there is no way to a poster at all (no URL and no IMDb ID).
pub fn poster_identity(url: &str, imdb_id: &str) -> String {
    let url = poster_address(url);
    let imdb_id = imdb_id.trim();
    if !url.is_empty() {
        url.to_string()
    } else if !imdb_id.is_empty() {
        format!("imdb:{imdb_id}")
    } else {
        String::new()
    }
}

/// 64-bit FNV-1a: a stable, dependency-free name for a cached poster or a library's catalogue
/// file.
pub(crate) fn fnv1a64(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

/// The cache file name for a poster URL (the same URL always maps to the same file).
pub(crate) fn cache_file_name(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let png = path
        .as_bytes()
        .last_chunk::<4>()
        .is_some_and(|ext| ext.eq_ignore_ascii_case(b".png"));
    let extension = if png { "png" } else { "jpg" };
    format!("{:016x}.{extension}", fnv1a64(url))
}

/// Where the poster at `url` is kept in the posters folder `dir`: in its kind's folder (see
/// [`PosterKind::folder`]), under its [cache file name](cache_file_name).
pub(crate) fn cache_path(dir: &Path, kind: PosterKind, url: &str) -> PathBuf {
    dir.join(kind.folder()).join(cache_file_name(url))
}

// All cache operations, including the startup sweep and downloads, use
// these checks. Neither the cache root nor a kind directory may redirect
// access to another installation or to a media folder.
fn plain_entry(path: &Path, directory: bool) -> std::io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err(std::io::Error::other("Linked poster cache entry"));
        }
    }
    if (directory && meta.is_dir()) || (!directory && meta.is_file()) {
        Ok(())
    } else {
        Err(std::io::Error::other("Unexpected poster cache entry"))
    }
}

fn cache_dirs(dir: &Path, create: bool) -> std::io::Result<()> {
    let root = dir
        .parent()
        .ok_or_else(|| std::io::Error::other("Missing poster cache root"))?;
    for path in [root, dir] {
        if create {
            match fs::create_dir(path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        plain_entry(path, true)?;
    }
    Ok(())
}

fn same_cache_file(path: &Path, file: &fs::File) -> bool {
    use crate::Core::media_identity::{file_key, object_key, single_link};
    path.parent()
        .is_some_and(|dir| cache_dirs(dir, false).is_ok())
        && plain_entry(path, false).is_ok()
        && single_link(file).unwrap_or(false)
        && file_key(file).is_ok_and(|opened| object_key(path).ok() == Some(opened))
}

// Opening is only the first step. Check identity at the point of use,
// after any wait for earlier entries in a cleanup batch.
fn open_candidate(path: &Path) -> std::io::Result<fs::File> {
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::other("Missing poster folder"))?;
    cache_dirs(dir, false)?;
    plain_entry(path, false)?;
    crate::Core::media_identity::read_options().open(path)
}

fn cache_file(path: &Path) -> std::io::Result<fs::File> {
    let file = open_candidate(path)?;
    if !same_cache_file(path, &file) {
        return Err(std::io::Error::other(
            "Poster path changed or has another name",
        ));
    }
    Ok(file)
}

fn cache_readers(dir: &Path, count: usize, limit: &mut Option<usize>) -> usize {
    if count < 32 {
        1
    } else {
        *limit.get_or_insert_with(|| resources::io_limit(dir))
    }
}

fn remove_checked(path: &Path, file: &fs::File) -> bool {
    same_cache_file(path, file) && fs::remove_file(path).is_ok()
}

fn forget_batch<'a>(
    dir: &Path,
    batch: &[((PosterKind, &'a str), PathBuf)],
    limit: &mut Option<usize>,
    forgotten: &mut BTreeSet<(PosterKind, &'a str)>,
) {
    let workers = cache_readers(dir, batch.len(), limit);
    let cancel = AtomicBool::new(false);
    let open = |(_, path): &(_, PathBuf)| open_candidate(path);
    let files = parallel::ordered(batch, workers, &cancel, &open);
    for ((poster, path), result) in batch.iter().zip(files) {
        if !forgotten.contains(poster)
            && let Ok(file) = result
            && remove_checked(path, &file)
        {
            forgotten.insert(*poster);
        }
    }
}

/// Deletes from the posters folder `dir` the posters (`gone`: each one's kind and URL) that no
/// video wants any more (`wanted`: the candidates with references in any library), as for videos just deleted: a poster another video shows, an episode of the same
/// show or the same movie in another library, stays. Returns how many were deleted. One that
/// cannot be deleted stays, as posters are only a cache.
pub fn forget_unwanted(
    dir: &Path,
    gone: &[(PosterKind, String)],
    wanted: &BTreeSet<(PosterKind, String)>,
) -> usize {
    // Normalise addresses and prepare paths on the shared workers.
    // Readers can open independent files. Only the lane owner rechecks
    // identities and removes them, in order. Failures remain retryable.
    let mut forgotten = BTreeSet::new();
    let mut limit = None;
    let mut batch = Vec::new();
    parallel::select(
        gone.iter(),
        128,
        |poster| {
            let (kind, raw) = poster;
            let url = raw.trim();
            if url.is_empty() {
                return None;
            }
            let shared = if url.len() == raw.len() {
                wanted.contains(poster)
            } else {
                wanted.contains(&(*kind, url.to_owned()))
            };
            (!shared).then(|| ((*kind, url), cache_path(dir, *kind, url)))
        },
        |entry| {
            if !forgotten.contains(&entry.0) {
                batch.push(entry);
                if batch.len() == CACHE_BATCH {
                    forget_batch(dir, &batch, &mut limit, &mut forgotten);
                    batch.clear();
                }
            }
        },
    );
    forget_batch(dir, &batch, &mut limit, &mut forgotten);
    forgotten.len()
}

/// Decodes a poster and scales it to fill `width` × `height` pixels (overflow is cropped, so
/// every cover has the same shape).
pub fn fit_poster(bytes: &[u8], width: u32, height: u32) -> Result<RgbaImage, String> {
    let image = decode_poster(bytes)?;
    resize_poster(&image, width, height)
}

// Some decoders return the pixels they could recover when the end of the
// file is missing. A cached file or an HTTP 200 body can be cut short even
// when its byte count matches the advertised length. Check the frame, too.
fn complete_png(bytes: &[u8]) -> bool {
    let Some(mut chunks) = bytes.get(8..) else {
        return false;
    };
    while chunks.len() >= 12 {
        let size = u32::from_be_bytes(chunks[..4].try_into().unwrap()) as usize;
        if size > chunks.len() - 12 {
            return false;
        }
        if &chunks[4..8] == b"IEND" {
            return size == 0 && chunks[8..12] == [0xae, 0x42, 0x60, 0x82];
        }
        chunks = &chunks[12 + size..];
    }
    false
}

fn complete_jpeg(bytes: &[u8]) -> bool {
    // Walk marker boundaries so an EXIF thumbnail's own end marker cannot
    // stand in for the outer image's. Allow trailing bytes after the image.
    let Some(mut data) = bytes.strip_prefix(&[0xff, 0xd8]) else {
        return false;
    };
    while let Some(pos) = data.iter().position(|&byte| byte == 0xff) {
        data = &data[pos + 1..];
        while let Some(rest) = data.strip_prefix(&[0xff]) {
            data = rest;
        }
        let Some((&marker, rest)) = data.split_first() else {
            return false;
        };
        match marker {
            0xd9 => return true,
            // Escaped 0xff in a scan, TEM and restart markers carry no length.
            0x00 | 0x01 | 0xd0..=0xd7 => data = rest,
            _ => {
                let Some(&[hi, lo]) = rest.first_chunk::<2>() else {
                    return false;
                };
                let len = usize::from(u16::from_be_bytes([hi, lo]));
                if len < 2 || len > rest.len() {
                    return false;
                }
                data = &rest[len..];
            }
        }
    }
    false
}

struct DecodedPoster {
    image: image::DynamicImage,
    orientation: Orientation,
}

fn decode_poster(bytes: &[u8]) -> Result<DecodedPoster, String> {
    if bytes.len() as u64 > MAX_POSTER_BYTES {
        return Err("poster too large".to_string());
    }
    let unreadable = |e: &dyn std::fmt::Display| format!("not a readable image: {e}");
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| unreadable(&e))?;
    match reader.format() {
        Some(image::ImageFormat::Png) if !complete_png(bytes) => {
            return Err("incomplete PNG".into());
        }
        Some(image::ImageFormat::Jpeg) if !complete_jpeg(bytes) => {
            return Err("incomplete JPEG".into());
        }
        _ => {}
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_POSTER_SIDE);
    limits.max_image_height = Some(MAX_POSTER_SIDE);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().map_err(|e| unreadable(&e))?;
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 || w > MAX_POSTER_SIDE || h > MAX_POSTER_SIDE {
        return Err("invalid poster dimensions".to_string());
    }
    // Preserve ImageReader::decode's output allocation check when extracting
    // orientation separately. Bad metadata need not spoil readable artwork.
    limits
        .reserve(decoder.total_bytes())
        .map_err(|e| unreadable(&e))?;
    decoder.set_limits(limits).map_err(|e| unreadable(&e))?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let image = image::DynamicImage::from_decoder(decoder).map_err(|e| unreadable(&e))?;
    Ok(DecodedPoster { image, orientation })
}

fn resize_poster(poster: &DecodedPoster, width: u32, height: u32) -> Result<RgbaImage, String> {
    let (width, height) = (width.max(1), height.max(1));
    if width > MAX_POSTER_SIDE || height > MAX_POSTER_SIDE {
        return Err("cover size too large".to_string());
    }
    // Work in the stored image's axes until we have a cover-sized buffer.
    // This avoids a second full-resolution allocation for quarter turns.
    let image = &poster.image;
    let (width, height) = match poster.orientation {
        Orientation::Rotate90
        | Orientation::Rotate270
        | Orientation::Rotate90FlipH
        | Orientation::Rotate270FlipH => (height, width),
        _ => (width, height),
    };
    // Crop a borrowed view before resampling. Expanding a panoramic image to the full
    // cover height before cropping could otherwise require gigabytes of temporary pixels.
    let (w, h) = image.dimensions();
    // All four dimensions are bounded by 4096 before these products.
    let cw = ((h * width + height / 2) / height).clamp(1, w);
    let ch = ((w * height + width / 2) / width).clamp(1, h);
    let temporary = u64::from(cw) * u64::from(height) * 16;
    let output = u64::from(width) * u64::from(height) * 4;
    if temporary + output * 2 > MAX_RESIZE_BYTES {
        return Err("cover exceeds the resampling budget".to_string());
    }
    let cropped = image.view((w - cw) / 2, (h - ch) / 2, cw, ch);
    let fitted = image::imageops::resize(
        &*cropped,
        width,
        height,
        image::imageops::FilterType::Triangle,
    );
    let mut oriented = image::DynamicImage::ImageRgba8(fitted);
    oriented.apply_orientation(poster.orientation);
    Ok(oriented.into_rgba8())
}

struct LruEntry<V> {
    value: V,
    bytes: usize,
    stamp: u64,
}

/// A least-recently-used cache with a byte budget, for decoded posters on the UI side.
pub struct PosterLru<V> {
    budget: usize,
    used: usize,
    clock: u64,
    entries: HashMap<String, LruEntry<V>>,
    /// Use stamp → key, oldest first.
    order: BTreeMap<u64, String>,
}

impl<V> PosterLru<V> {
    pub fn new(budget_bytes: usize) -> Self {
        Self {
            budget: budget_bytes,
            used: 0,
            clock: 0,
            entries: HashMap::new(),
            order: BTreeMap::new(),
        }
    }

    /// The cached value, without marking it as used (for rebuilding views).
    pub fn peek(&self, key: &str) -> Option<&V> {
        self.entries.get(key).map(|entry| &entry.value)
    }

    /// The cached value, marked as just used.
    pub fn get(&mut self, key: &str) -> Option<&V> {
        let entry = self.entries.get_mut(key)?;
        self.order.remove(&entry.stamp);
        self.clock += 1;
        entry.stamp = self.clock;
        self.order.insert(self.clock, key.to_string());
        Some(&entry.value)
    }

    /// Stores a value of `bytes` size and returns the keys evicted to stay within budget (never
    /// the one just stored, even if it alone exceeds the budget).
    pub fn insert(&mut self, key: String, value: V, bytes: usize) -> Vec<String> {
        if let Some(old) = self.entries.remove(&key) {
            self.used -= old.bytes;
            self.order.remove(&old.stamp);
        }
        self.clock += 1;
        self.used += bytes;
        self.order.insert(self.clock, key.clone());
        self.entries.insert(
            key,
            LruEntry {
                value,
                bytes,
                stamp: self.clock,
            },
        );
        let mut evicted = Vec::new();
        while self.used > self.budget && self.order.len() > 1 {
            let (_, oldest) = self.order.pop_first().expect("order is not empty");
            if let Some(entry) = self.entries.remove(&oldest) {
                self.used -= entry.bytes;
            }
            evicted.push(oldest);
        }
        evicted
    }

    #[cfg(test)]
    fn used(&self) -> usize {
        self.used
    }
}

/// A poster wanted at a cover's size in pixels.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PosterRequest {
    /// A movie's poster or a show's: which folder it is kept in.
    pub kind: PosterKind,
    /// The poster URL from the catalog (empty when not known yet).
    pub url: String,
    /// Where to look up a missing URL: the movie's or the series' IMDb ID.
    pub imdb_id: String,
    pub width: u32,
    pub height: u32,
}

impl PosterRequest {
    pub fn identity(&self) -> String {
        poster_identity(&self.url, &self.imdb_id)
    }

    // Different titles can share a saved URL. Let the first one populate the
    // cache, but keep the others' distinct fallback IDs if the URL has expired.
    fn same_source(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.url == other.url
            && (!self.url.is_empty() || self.imdb_id == other.imdb_id)
    }
}

/// What a request produced. Delivered on a worker thread. `P` is the form the poster is in: as
/// decoded here, or as the caller draws it.
pub enum PosterOutcome<P = RgbaImage> {
    /// Keep this working URL only if the title still has the previous URL (empty for
    /// a first lookup). Several different titles may have shared an expired URL.
    UrlFound {
        imdb_id: String,
        previous: String,
        url: String,
    },
    /// The decoded poster. For expired artwork use the verified replacement as the
    /// identity, so that unrelated records sharing the old URL keep their own image.
    Ready {
        identity: String,
        url: String,
        pixels: P,
    },
    /// No poster for now: none on TMDB or OMDb, no key, or the download failed. The covers keep
    /// their placeholder, and the poster is not asked for again for a while.
    Unavailable,
}

impl<P> PosterOutcome<P> {
    /// The same outcome, with its poster in another form.
    pub(crate) fn with_pixels<Q>(self, convert: impl FnOnce(P) -> Q) -> PosterOutcome<Q> {
        match self {
            Self::UrlFound {
                imdb_id,
                previous,
                url,
            } => PosterOutcome::UrlFound {
                imdb_id,
                previous,
                url,
            },
            Self::Ready {
                identity,
                url,
                pixels,
            } => PosterOutcome::Ready {
                identity,
                url,
                pixels: convert(pixels),
            },
            Self::Unavailable => PosterOutcome::Unavailable,
        }
    }
}

/// Why a poster URL could not be looked up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveError {
    /// No source can be asked until the keys change (none is set, every key was refused, or a
    /// daily limit is used up).
    Refused,
    /// Worth trying again later (network trouble, a busy service).
    Failed,
}

/// A provider address is only useful once its image has been decoded.
type LoadedPoster = (String, RgbaImage);
type LookupResult<T> = Result<Option<T>, ResolveError>;
type TryPoster<'a> = dyn FnMut(String) -> LookupResult<LoadedPoster> + 'a;
type Resolver = dyn Fn(&str, &mut TryPoster<'_>) -> LookupResult<LoadedPoster> + Send + Sync;

/// The keys poster lookups use. Deliberately not `Debug`: nothing should be able to print them.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct PosterKeys {
    pub omdb: String,
    pub tmdb: String,
    /// A key may be cleared and restored without an intervening lookup.
    pub revision: u64,
}

/// The clients for one set of keys, and the sources that refused them.
struct PosterClients {
    keys: PosterKeys,
    omdb: Option<OmdbClient>,
    tmdb: Option<TmdbClient>,
    omdb_off: AtomicBool,
    tmdb_off: AtomicBool,
}

/// Poster URL lookups for the workers, by IMDb ID: TMDB first when it has a token (it has no
/// daily limit), then OMDb. One client per key, shared by the workers; the keys are read for
/// every lookup, so a key changed in Settings applies at once. A source that refuses its key, or
/// whose daily limit is used up, is not asked again until the keys change.
pub struct PosterLookup {
    keys: Arc<Mutex<PosterKeys>>,
    clients: Mutex<Option<Arc<PosterClients>>>,
    /// OMDb's and TMDB's addresses, for tests talking to a local server.
    #[cfg(test)]
    endpoints: Option<(String, String)>,
}

impl PosterLookup {
    pub fn new(keys: Arc<Mutex<PosterKeys>>) -> Self {
        Self {
            keys,
            clients: Mutex::new(None),
            #[cfg(test)]
            endpoints: None,
        }
    }

    fn build(&self, keys: &PosterKeys) -> (Option<OmdbClient>, Option<TmdbClient>) {
        let omdb_key = keys.omdb.trim().to_string();
        let token = TmdbToken::new(&keys.tmdb);
        #[cfg(test)]
        if let Some((omdb, tmdb)) = &self.endpoints {
            return (
                (!omdb_key.is_empty())
                    .then(|| OmdbClient::with_endpoint(omdb_key, None, omdb.clone(), true)),
                token
                    .is_set()
                    .then(|| TmdbClient::with_endpoint(token, None, tmdb.clone(), true)),
            );
        }
        (
            (!omdb_key.is_empty()).then(|| OmdbClient::new(omdb_key, None)),
            token.is_set().then(|| TmdbClient::new(token, None)),
        )
    }

    fn clients(&self) -> Arc<PosterClients> {
        let mut slot = self.clients.lock().unwrap_or_else(|p| p.into_inner());
        // Read the current keys after gaining the client slot. A waiting worker
        // must not reinstall older clients and discard a newer refusal.
        let keys = self.keys.lock().unwrap_or_else(|p| p.into_inner()).clone();
        match slot.as_ref() {
            Some(clients) if clients.keys == keys => clients.clone(),
            _ => {
                let (omdb, tmdb) = self.build(&keys);
                let clients = Arc::new(PosterClients {
                    keys,
                    omdb,
                    tmdb,
                    omdb_off: AtomicBool::new(false),
                    tmdb_off: AtomicBool::new(false),
                });
                *slot = Some(clients.clone());
                clients
            }
        }
    }

    /// A provider can still advertise a poster that has been removed. Try its
    /// image before deciding whether an OMDb request is needed.
    fn resolve_with<T>(
        &self,
        imdb_id: &str,
        mut try_poster: impl FnMut(String) -> LookupResult<T>,
    ) -> LookupResult<T> {
        let clients = self.clients();
        if *self.keys.lock().unwrap_or_else(|p| p.into_inner()) != clients.keys {
            return Err(ResolveError::Failed);
        }
        let mut answered = false;
        let mut failed = false;
        if let Some(tmdb) = &clients.tmdb
            && !clients.tmdb_off.load(Ordering::Relaxed)
        {
            match tmdb.poster_for_imdb(imdb_id) {
                Ok(Some(url)) => match try_poster(url)? {
                    Some(poster) => return Ok(Some(poster)),
                    None => answered = true,
                },
                Ok(None) => answered = true,
                Err(TmdbError::Fatal(_)) => clients.tmdb_off.store(true, Ordering::Relaxed),
                Err(_) => failed = true,
            }
        }
        // Credentials may have been removed while TMDB was answering. In that
        // case do not start a fallback request with a retired OMDb key.
        if *self.keys.lock().unwrap_or_else(|p| p.into_inner()) != clients.keys {
            return Err(ResolveError::Failed);
        }
        if let Some(omdb) = &clients.omdb
            && !clients.omdb_off.load(Ordering::Relaxed)
        {
            match omdb.fetch_poster_url(imdb_id) {
                Ok(Some(url)) => return try_poster(url),
                Ok(None) => answered = true,
                Err(OmdbError::Fatal(_)) => clients.omdb_off.store(true, Ordering::Relaxed),
                Err(_) => failed = true,
            }
        }
        if failed {
            Err(ResolveError::Failed)
        } else if answered {
            Ok(None)
        } else {
            Err(ResolveError::Refused)
        }
    }

    #[cfg(test)]
    fn resolve(&self, imdb_id: &str) -> LookupResult<String> {
        self.resolve_with(imdb_id, |url| Ok(Some(url)))
    }
}

/// Identifies the catalogue and credentials active when a worker took a job.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PosterGeneration {
    library: u64,
    keys: u64,
}

// A provider outage can produce thousands of failures in quick succession.
// Keep one copy of each request and expire the oldest entries in small steps
// on the workers. The UI checks the exact retry time even if cleanup lags.
#[derive(Default)]
struct RecentFailures {
    by_request: HashMap<Arc<PosterRequest>, Instant>,
    order: VecDeque<(Instant, Arc<PosterRequest>)>,
}

impl RecentFailures {
    const CLEANUP_STEP: usize = 16;

    fn blocks(&self, request: &PosterRequest, now: Instant) -> bool {
        self.by_request
            .get(request)
            .is_some_and(|&at| now.saturating_duration_since(at) < RETRY_AFTER)
    }

    fn insert(&mut self, request: PosterRequest, now: Instant) {
        let request = Arc::new(request);
        self.by_request.insert(request.clone(), now);
        self.order.push_back((now, request));
    }

    fn expire(&mut self, now: Instant) {
        for _ in 0..Self::CLEANUP_STEP {
            let Some(&(at, _)) = self.order.front() else {
                break;
            };
            if now.saturating_duration_since(at) < RETRY_AFTER {
                break;
            }
            let (_, request) = self.order.pop_front().unwrap();
            // A retry may have failed again before this entry reached the front.
            if let std::collections::hash_map::Entry::Occupied(entry) =
                self.by_request.entry(request)
                && *entry.get() == at
            {
                entry.remove();
            }
        }
    }
}

#[derive(Default)]
struct Queue {
    /// Includes newly started and idle threads. Only claimed requests use capacity.
    workers: usize,
    /// At most one waiter needs to recheck the budget during a long download.
    sampling: bool,
    /// Pending requests; the newest is served first.
    jobs: Vec<PosterRequest>,
    in_flight: HashSet<PosterRequest>,
    // Old requests no longer satisfy new callers, but their workers can still
    // be reading or replacing a cache file until they hand the request back.
    retiring: HashSet<PosterRequest>,
    capacity: Option<(Instant, usize)>,
    failed: RecentFailures,
    /// No source can be asked (refused keys, a used-up quota): no more lookups until the keys
    /// change.
    lookups_off: bool,
    generation: PosterGeneration,
    closed: bool,
}

impl Queue {
    fn active(&self) -> usize {
        // A retired download still uses memory and a connection until it returns.
        self.in_flight.len() + self.retiring.len()
    }

    fn has_capacity(&self, limit: usize) -> bool {
        self.active() < limit.clamp(1, MAX_WORKERS)
    }

    fn ready_index(&self) -> Option<usize> {
        self.jobs.iter().rposition(|job| {
            !self
                .in_flight
                .iter()
                .chain(&self.retiring)
                .any(|active| active.same_source(job))
        })
    }

    // Start at most one thread ahead of the active downloads. It samples
    // capacity before taking a job and can start the next reader in turn.
    // Keep the lock through startup so a concurrent submission never counts
    // a failed thread as the last worker available to deliver its outcome.
    fn grow(&mut self, start: impl FnOnce() -> bool) {
        if self.workers < MAX_WORKERS
            && self.workers == self.active()
            && self.ready_index().is_some()
            && start()
        {
            self.workers += 1;
        }
    }

    fn submit(&mut self, request: PosterRequest, start: impl FnOnce() -> bool) -> Enqueued {
        let result = enqueue(self, request);
        if result == Enqueued::Queued {
            self.grow(start);
            if self.workers == 0 {
                // No existing worker can drain the queue. Refuse this request
                // without caching a failure or disabling future attempts.
                self.jobs.pop();
                return Enqueued::Refused;
            }
        }
        result
    }

    fn take_ready(&mut self, limit: usize) -> Option<PosterRequest> {
        if self.closed || !self.has_capacity(limit) {
            return None;
        }
        let index = self.ready_index()?;
        let job = self.jobs.remove(index);
        self.in_flight.insert(job.clone());
        Some(job)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Enqueued {
    /// Queued now (a worker must be woken).
    Queued,
    /// Already being fetched: its outcome is on the way.
    InFlight,
    /// Not asked for: no identity, failed a moment ago, or the service is closing.
    Refused,
}

/// Queues a request (newest last, served first). A poster already queued moves to the front;
/// one already being fetched, or that failed a moment ago, is not asked for again.
fn enqueue(queue: &mut Queue, mut request: PosterRequest) -> Enqueued {
    request.url = poster_address(&request.url).to_owned();
    request.imdb_id = request.imdb_id.trim().to_owned();
    if queue.closed || (request.url.is_empty() && request.imdb_id.is_empty()) {
        return Enqueued::Refused;
    }
    if queue.in_flight.contains(&request) {
        return Enqueued::InFlight;
    }
    if queue.failed.blocks(&request, Instant::now()) {
        return Enqueued::Refused;
    }
    queue.jobs.retain(|job| job != &request);
    queue.jobs.push(request);
    if queue.jobs.len() > MAX_QUEUED {
        queue.jobs.remove(0);
    }
    Enqueued::Queued
}

struct Shared {
    queue: Mutex<Queue>,
    ready: Condvar,
    cache_dir: PathBuf,
    // Distinct provider lookups can resolve to the very same cache path.
    cache_writers: Mutex<HashMap<PathBuf, std::sync::Weak<Mutex<()>>>>,
    http: Option<reqwest::blocking::Client>,
    resolver: Box<Resolver>,
    on_outcome: Box<dyn Fn(PosterGeneration, PosterOutcome) + Send + Sync>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn start_worker(self: &Arc<Self>) -> bool {
        let shared = Arc::clone(self);
        thread::Builder::new()
            .name("poster-worker".to_string())
            .spawn(move || work(&shared))
            .is_ok()
    }

    fn next_job(
        self: &Arc<Self>,
    ) -> Option<(PosterRequest, PosterGeneration, resources::Activity)> {
        let mut queue = self.lock();
        while !queue.closed {
            if queue.jobs.is_empty() {
                queue = self
                    .ready
                    .wait_timeout_while(queue, WORKER_IDLE, |q| !q.closed && q.jobs.is_empty())
                    .unwrap_or_else(|p| p.into_inner())
                    .0;
                if queue.jobs.is_empty() {
                    break;
                }
                continue;
            }
            let Some((_, limit)) = queue
                .capacity
                .filter(|(at, _)| at.elapsed() < RESOURCE_INTERVAL)
            else {
                // Never sample the OS while the UI is waiting to add or retire a cover.
                drop(queue);
                let limit = resources::worker_limit();
                queue = self.lock();
                queue.capacity = Some((Instant::now(), limit));
                continue;
            };
            let limit = resources::queue_limit(limit, queue.active());
            if let Some(job) = queue.take_ready(limit) {
                // Register this claim while it is still locked. The next
                // worker must see the same count here and in queue_limit.
                let activity = resources::activity();
                if !queue.jobs.is_empty() {
                    queue.grow(|| self.start_worker());
                    self.ready.notify_one();
                }
                return Some((job, queue.generation, activity));
            }
            if !queue.has_capacity(limit) && !queue.sampling && queue.ready_index().is_some() {
                // Only one standby samples a blocked queue. A request
                // waiting on its own source needs no capacity checks.
                queue.sampling = true;
                queue = self
                    .ready
                    .wait_timeout_while(queue, RESOURCE_INTERVAL, |q| {
                        !q.closed && !q.jobs.is_empty() && !q.has_capacity(limit)
                    })
                    .unwrap_or_else(|p| p.into_inner())
                    .0;
                queue.sampling = false;
                continue;
            }
            break;
        }
        // Retire under the submission lock. A request racing this timeout
        // either reaches a live worker or starts a new one.
        queue.workers -= 1;
        None
    }

    fn is_current(&self, generation: PosterGeneration) -> bool {
        let queue = self.lock();
        !queue.closed && queue.generation == generation
    }

    fn writer_for(&self, path: &Path) -> Arc<Mutex<()>> {
        let mut writers = self.cache_writers.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(writer) = writers.get(path).and_then(std::sync::Weak::upgrade) {
            return writer;
        }
        writers.retain(|_, writer| writer.strong_count() != 0);
        let writer = Arc::new(Mutex::new(()));
        writers.insert(path.to_owned(), Arc::downgrade(&writer));
        writer
    }
}

/// Handle to the poster workers. Owned by the UI thread; dropping it stops the workers once
/// their current job is done.
pub struct PosterService {
    shared: Arc<Shared>,
}

impl PosterService {
    /// Starts poster workers on demand. `on_outcome` runs on a worker thread.
    pub fn start<F>(cache_dir: PathBuf, lookup: PosterLookup, on_outcome: F) -> Self
    where
        F: Fn(PosterGeneration, PosterOutcome) + Send + Sync + 'static,
    {
        Self::start_with(
            cache_dir,
            move |id, try_poster| lookup.resolve_with(id, try_poster),
            on_outcome,
            false,
        )
    }

    /// `direct` bypasses system proxies (tests talk to a local server).
    fn start_with<R, F>(cache_dir: PathBuf, resolver: R, on_outcome: F, direct: bool) -> Self
    where
        R: Fn(&str, &mut TryPoster<'_>) -> LookupResult<LoadedPoster> + Send + Sync + 'static,
        F: Fn(PosterGeneration, PosterOutcome) + Send + Sync + 'static,
    {
        let mut builder = reqwest::blocking::Client::builder()
            .referer(false)
            .timeout(DOWNLOAD_TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT);
        if direct {
            builder = builder.no_proxy();
        }
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue::default()),
            ready: Condvar::new(),
            cache_dir,
            cache_writers: Mutex::new(HashMap::new()),
            http: builder.build().ok(),
            resolver: Box::new(resolver),
            on_outcome: Box::new(on_outcome),
        });
        let dir = shared.cache_dir.clone();
        let _ = thread::Builder::new()
            .name("poster-sweep".to_string())
            .spawn(move || {
                for kind in PosterKind::ALL {
                    sweep_stale_temp_files(&dir.join(kind.folder()));
                }
            });
        Self { shared }
    }

    /// Asks for a poster (see [`enqueue`] for how requests are ordered and repeated). Returns
    /// whether an outcome for it is on the way.
    pub fn request(&self, request: PosterRequest) -> bool {
        let enqueued = self
            .shared
            .lock()
            .submit(request, || self.shared.start_worker());
        if enqueued == Enqueued::Queued {
            self.shared.ready.notify_one();
        }
        enqueued != Enqueued::Refused
    }

    /// Check again on the UI thread in case the catalogue or keys changed
    /// while the completion callback was waiting in the event queue.
    pub fn is_current(&self, generation: PosterGeneration) -> bool {
        self.shared.is_current(generation)
    }

    /// Retire the previous library or cover size, including requests in progress.
    pub fn forget_queued(&self) {
        let mut queue = self.shared.lock();
        queue.generation.library = queue.generation.library.wrapping_add(1);
        queue.jobs.clear();
        let previous = std::mem::take(&mut queue.in_flight);
        queue.retiring.extend(previous);
        let failed = std::mem::take(&mut queue.failed);
        drop(queue);
        drop(failed);
    }

    /// Forgets failures and re-enables lookups (after a key changed).
    pub fn reset_failures(&self) {
        let mut queue = self.shared.lock();
        queue.generation.keys = queue.generation.keys.wrapping_add(1);
        queue.lookups_off = false;
        let failed = std::mem::take(&mut queue.failed);
        drop(queue);
        drop(failed);
    }
}

impl Drop for PosterService {
    fn drop(&mut self) {
        let mut queue = self.shared.lock();
        queue.closed = true;
        queue.jobs.clear();
        drop(queue);
        self.shared.ready.notify_all();
    }
}

fn work(shared: &Arc<Shared>) {
    while let Some((job, generation, activity)) = shared.next_job() {
        // A panic in a decoder must not take the worker (and the poster's in-flight mark) down.
        let outcomes = catch_unwind(AssertUnwindSafe(|| serve(shared, &job, generation)))
            .unwrap_or_else(|_| vec![PosterOutcome::Unavailable]);
        {
            let mut queue = shared.lock();
            let retired = generation.library != queue.generation.library;
            if retired {
                queue.retiring.remove(&job);
            } else {
                queue.in_flight.remove(&job);
            }
            drop(activity);
            if queue.closed {
                continue;
            }
            if retired {
                shared.ready.notify_one();
                continue;
            }
            if generation.keys != queue.generation.keys {
                // This also covers a successful response with superseded keys.
                // The refreshed shelf may already have asked for it while busy.
                enqueue(&mut queue, job);
                shared.ready.notify_one();
                continue;
            }
            if !queue.jobs.is_empty() {
                shared.ready.notify_one();
            }
            let now = Instant::now();
            queue.failed.expire(now);
            if outcomes
                .iter()
                .any(|o| matches!(o, PosterOutcome::Unavailable))
            {
                queue.failed.insert(job, now);
            }
        }
        for outcome in outcomes {
            let _ = catch_unwind(AssertUnwindSafe(|| {
                (shared.on_outcome)(generation, outcome)
            }));
        }
    }
}

/// Check the generation both before and after a lookup. A rotated key may have
/// been saved while the old request was waiting for a response.
fn resolve_image(
    shared: &Shared,
    job: &PosterRequest,
    generation: PosterGeneration,
) -> Option<LoadedPoster> {
    let id = job.imdb_id.trim();
    {
        let queue = shared.lock();
        if id.is_empty() || queue.closed || queue.lookups_off || queue.generation != generation {
            return None;
        }
    }
    let mut attempted = HashSet::from([job.url.trim().to_owned()]);
    let result = (shared.resolver)(id, &mut |url| {
        if !shared.is_current(generation) {
            return Err(ResolveError::Failed);
        }
        let url = url.trim().to_owned();
        if url.is_empty() || !attempted.insert(url.clone()) {
            return Ok(None);
        }
        match load_image(shared, job, &url, generation) {
            Ok(pixels) => Ok(Some((url, pixels))),
            Err(ImageFailure::Retired) if shared.is_current(generation) => Ok(None),
            // Do not spend another provider request for a temporary outage.
            Err(_) => Err(ResolveError::Failed),
        }
    });
    let mut queue = shared.lock();
    if queue.closed || queue.generation != generation {
        return None;
    }
    match result {
        Ok(Some(poster)) => Some(poster),
        Err(ResolveError::Refused) => {
            queue.lookups_off = true;
            None
        }
        Ok(None) | Err(ResolveError::Failed) => None,
    }
}

fn serve(shared: &Shared, job: &PosterRequest, generation: PosterGeneration) -> Vec<PosterOutcome> {
    let previous = job.url.trim();
    let imdb_id = job.imdb_id.trim();
    let unavailable = || vec![PosterOutcome::Unavailable];
    let saved = if previous.is_empty() {
        None
    } else {
        match load_image(shared, job, previous, generation) {
            Ok(pixels) => Some((previous.to_owned(), pixels)),
            Err(ImageFailure::Retired) => None,
            Err(ImageFailure::Unavailable) => return unavailable(),
        }
    };
    let Some((url, pixels)) = saved.or_else(|| resolve_image(shared, job, generation)) else {
        return unavailable();
    };
    let mut outcomes = Vec::new();
    if url != previous {
        outcomes.push(PosterOutcome::UrlFound {
            imdb_id: imdb_id.to_string(),
            previous: previous.to_string(),
            url: url.clone(),
        });
    }
    // An expired URL can belong to more than one IMDb ID. Do not redirect every
    // other title sharing it to the image we resolved for this specific ID.
    let identity = if previous.is_empty() {
        job.identity()
    } else {
        url.clone()
    };
    outcomes.push(PosterOutcome::Ready {
        identity,
        url,
        pixels,
    });
    outcomes
}

enum ImageFailure {
    Retired,
    Unavailable,
}

fn load_image(
    shared: &Shared,
    job: &PosterRequest,
    url: &str,
    generation: PosterGeneration,
) -> Result<RgbaImage, ImageFailure> {
    use ImageFailure::Unavailable;
    if !shared.is_current(generation) || job.width > MAX_POSTER_SIDE || job.height > MAX_POSTER_SIDE
    {
        return Err(Unavailable);
    }
    // A malformed saved address will never become usable by retrying it.
    // Recover by title, and publish only a replacement that actually decodes.
    let (scheme, _) = url.split_once("://").ok_or(ImageFailure::Retired)?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(ImageFailure::Retired);
    }
    let address = reqwest::Url::parse(url).map_err(|_| ImageFailure::Retired)?;
    let path = cache_path(&shared.cache_dir, job.kind, url);
    // Serialise only this file. A waiter reads the completed download from
    // disk, or tries again if the previous writer had to abandon the request.
    let writer = shared.writer_for(&path);
    let _guard = writer.lock().unwrap_or_else(|p| p.into_inner());
    if !shared.is_current(generation) {
        return Err(Unavailable);
    }
    if let Ok(file) = cache_file(&path) {
        let len = file.metadata().ok().map(|meta| meta.len());
        if let Ok(bytes) = read_bounded(file, len)
            && let Ok(image) = decode_poster(&bytes)
        {
            // A display-size limit says nothing about the cached source file.
            return resize_poster(&image, job.width, job.height).map_err(|_| Unavailable);
        }
        // Attempt one normal download now. Atomic replacement leaves an existing
        // file untouched on a transient read error or a failed download.
    }
    if !shared.is_current(generation) {
        return Err(Unavailable);
    }
    let http = shared.http.as_ref().ok_or(Unavailable)?;
    let response = http.get(address).send().map_err(|_| Unavailable)?;
    let status = response.status();
    if matches!(status.as_u16(), 404 | 410) {
        return Err(ImageFailure::Retired);
    }
    // No byte range was requested. Decoders can accept an incomplete JPEG,
    // so require a complete transfer before replacing a cache file.
    if status != reqwest::StatusCode::OK
        || response
            .headers()
            .contains_key(reqwest::header::CONTENT_RANGE)
    {
        return Err(Unavailable);
    }
    let len = response.content_length();
    let bytes = read_bounded(response, len)?;
    if !shared.is_current(generation) {
        return Err(Unavailable);
    }
    // Some retired addresses serve a complete error page with status 200.
    // Try the next source for a non-image, but keep treating a transport
    // failure or an incomplete JPEG/PNG as a temporary download problem.
    let pixels = fit_poster(&bytes, job.width, job.height).map_err(|_| {
        if image::guess_format(&bytes).is_err()
            && std::str::from_utf8(&bytes).is_ok_and(|text| !text.trim().is_empty())
        {
            ImageFailure::Retired
        } else {
            Unavailable
        }
    })?;
    // Keep only images that decoded, even if the server labelled a text response as an image.
    if shared.is_current(generation) {
        let _ = store(&path, &bytes);
    }
    Ok(pixels)
}

/// Bound the actual read even if the length was missing, wrong or changed.
fn read_bounded(input: impl Read, length: Option<u64>) -> Result<Vec<u8>, ImageFailure> {
    if length.is_some_and(|len| len > MAX_POSTER_BYTES) {
        return Err(ImageFailure::Unavailable);
    }
    let mut bytes = Vec::new();
    input
        .take(MAX_POSTER_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ImageFailure::Unavailable)?;
    if bytes.len() as u64 > MAX_POSTER_BYTES || length.is_some_and(|len| len != bytes.len() as u64)
    {
        return Err(ImageFailure::Unavailable);
    }
    Ok(bytes)
}

/// Only a temporary file name produced by store belongs to the poster cache.
fn poster_temp_name(name: &str) -> bool {
    let Some(stem) = name.strip_prefix('.').and_then(|s| s.strip_suffix(".tmp")) else {
        return false;
    };
    let mut parts = stem.split('.');
    let hash = parts.next().unwrap_or_default();
    // Match the exact formatting used by store. Integer parsing alone also
    // accepts a leading plus sign or padded numbers from unrelated files.
    hash.len() == 16
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
        && matches!(parts.next(), Some("jpg" | "png"))
        && parts
            .next()
            .is_some_and(|s| s.parse::<u32>().is_ok_and(|n| n.to_string() == s))
        && parts
            .next()
            .is_some_and(|s| s.parse::<u64>().is_ok_and(|n| n.to_string() == s))
        && parts.next().is_none()
}

/// Removes temporary files that writes cut short left in the cache (see [`store`]). Recent ones
/// are left alone: another copy of the app may be writing them.
fn sweep_stale_temp_files(dir: &Path) {
    if cache_dirs(dir, false).is_err() {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths = entries.flatten().filter_map(|entry| {
        entry
            .file_name()
            .to_str()
            .is_some_and(poster_temp_name)
            .then(|| entry.path())
    });
    // Limit outstanding file handles even when the cache holds many
    // interrupted writes. Only the sweep thread may remove a stale file.
    let _activity = resources::activity();
    let mut limit = None;
    let cancel = AtomicBool::new(false);
    loop {
        let batch: Vec<_> = paths.by_ref().take(CACHE_BATCH).collect();
        if batch.is_empty() {
            return;
        }
        let workers = cache_readers(dir, batch.len(), &mut limit);
        let open = |path: &PathBuf| cache_file(path);
        let files = parallel::ordered(&batch, workers, &cancel, &open);
        for (path, result) in batch.iter().zip(files) {
            let Ok(file) = result else { continue };
            let stale = file
                .metadata()
                .ok()
                .and_then(|meta| meta.modified().ok())
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|age| age >= STALE_TEMP_AGE);
            if stale {
                remove_checked(path, &file);
            }
        }
    }
}

/// Writes a poster into the cache atomically: a uniquely named temporary file (two workers may
/// store the same poster at once) renamed into place.
fn store(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static NEXT_TMP: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    cache_dirs(dir, true)?;
    // Skip caching on a volume whose entries we cannot verify. The
    // decoded poster remains available to the in-memory shelf.
    crate::Core::media_identity::object_key(dir)?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    // A previous process may have left a file with the same process ID.
    let (tmp, mut file) = loop {
        let tmp = dir.join(format!(
            ".{name}.{}.{}.tmp",
            std::process::id(),
            NEXT_TMP.fetch_add(1, Ordering::Relaxed)
        ));
        match fs::File::create_new(&tmp) {
            Ok(file) => break (tmp, file),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    };
    let written = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        // Keep the temporary handle until publication. Reject a linked
        // destination and never publish or clean up a substituted stage.
        match cache_file(path) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        if !same_cache_file(&tmp, &file) {
            return Err(std::io::Error::other("Temporary poster was replaced"));
        }
        fs::rename(&tmp, path)
    })();
    if written.is_err() && same_cache_file(&tmp, &file) {
        let _ = fs::remove_file(&tmp);
    }
    written
}

#[cfg(test)]
mod tests {
    #[test]
    fn placeholder_posters_use_the_imdb_cache_key() {
        assert_eq!(poster_identity(" n/a ", "tt0133093"), "imdb:tt0133093");
        assert!(poster_identity(" N/A ", "").is_empty());
    }

    #[test]
    fn missing_artwork_is_not_queued_as_a_literal_address() {
        let mut q = Queue::default();
        assert_eq!(enqueue(&mut q, request("", "N/A")), Enqueued::Refused);
        assert_eq!(
            enqueue(&mut q, request("tt0133093", "N/A")),
            Enqueued::Queued
        );
        assert!(q.jobs[0].url.is_empty());
    }

    use super::*;
    use crate::Core::test_server::{self, TestServer};
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;

    fn scratch_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "kinochest-posters-{name}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn png(width: u32, height: u32, colour: [u8; 4]) -> Vec<u8> {
        let image = image::RgbaImage::from_pixel(width, height, image::Rgba(colour));
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(image)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        bytes
    }

    /// A 300×450 poster with a recognisable colour.
    fn poster_png() -> Vec<u8> {
        png(300, 450, [200, 30, 60, 255])
    }

    fn serve_bytes(body: Vec<u8>, path: &'static str) -> (String, TestServer) {
        let (base, server) = test_server::serve_bytes(vec![("GET", path, 200, body)]);
        (format!("{base}/{path}"), server)
    }

    fn serve_poster(body: Vec<u8>) -> (String, TestServer) {
        serve_bytes(body, "poster.png")
    }

    fn request(imdb_id: &str, url: &str) -> PosterRequest {
        PosterRequest {
            kind: PosterKind::Movie,
            url: url.into(),
            imdb_id: imdb_id.into(),
            width: 120,
            height: 180,
        }
    }

    fn service<R>(cache: &Path, resolver: R) -> (PosterService, mpsc::Receiver<PosterOutcome>)
    where
        R: Fn(&str) -> Result<Option<String>, ResolveError> + Send + Sync + 'static,
    {
        let (tx, rx) = mpsc::channel();
        let service = PosterService::start_with(
            cache.to_path_buf(),
            move |id, try_poster| match resolver(id)? {
                Some(url) => try_poster(url),
                None => Ok(None),
            },
            move |_, outcome| {
                let _ = tx.send(outcome);
            },
            true,
        );
        (service, rx)
    }

    fn next(rx: &mpsc::Receiver<PosterOutcome>) -> PosterOutcome {
        rx.recv_timeout(Duration::from_secs(20))
            .expect("an outcome")
    }

    #[test]
    fn identities_prefer_the_url_and_fall_back_to_the_imdb_id() {
        assert_eq!(
            poster_identity(" https://x/p.jpg ", "tt1"),
            "https://x/p.jpg"
        );
        assert_eq!(poster_identity("", " tt0133093 "), "imdb:tt0133093");
        assert_eq!(poster_identity("  ", ""), "");
        assert_eq!(request("tt1", "").identity(), "imdb:tt1");
    }

    #[test]
    fn cache_names_are_stable_and_keep_the_format() {
        let a = "https://m.media-amazon.com/images/M/abc._V1_SX300.jpg";
        assert_eq!(cache_file_name(a), cache_file_name(a));
        assert_ne!(cache_file_name(a), cache_file_name("https://x/other.jpg"));
        assert!(cache_file_name(a).ends_with(".jpg"));
        assert!(cache_file_name("https://x/p.PNG?size=2").ends_with(".png"));
        assert_eq!(cache_file_name(a).len(), 16 + 4);
    }

    #[test]
    fn a_movies_poster_and_a_shows_are_kept_in_their_own_folders() {
        let dir = Path::new("posters");
        let url = "https://image.tmdb.org/t/p/w342/p.jpg";
        assert_eq!(
            cache_path(dir, PosterKind::Movie, url),
            dir.join("movies").join(cache_file_name(url))
        );
        assert_eq!(
            cache_path(dir, PosterKind::Show, url),
            dir.join("tvshows").join(cache_file_name(url))
        );
    }

    #[test]
    fn bulk_cleanup_keeps_shared_posters_across_batch_boundaries() {
        let dir = scratch_dir("bulk-forget");
        let url = "https://example.invalid/été.PnG?file=x.jpg";
        let movie = cache_path(&dir, PosterKind::Movie, url);
        let show = cache_path(&dir, PosterKind::Show, url);
        assert_eq!(movie.extension().unwrap(), "png");
        assert!(cache_file_name("https://example.invalid/été").ends_with(".jpg"));
        for path in [&movie, &show] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"poster").unwrap();
        }
        let shared = (PosterKind::Movie, url.to_owned());
        let mut gone = vec![shared.clone(); parallel::ROW_BATCH + 3];
        gone[0] = (PosterKind::Show, format!(" {url} "));
        gone[parallel::ROW_BATCH] = (PosterKind::Movie, format!(" {url} "));
        gone.push((PosterKind::Show, url.to_owned()));
        assert_eq!(forget_unwanted(&dir, &gone, &BTreeSet::from([shared])), 1);
        assert!(movie.is_file());
        assert!(!show.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ordered_poster_cleanup_keeps_referenced_files_and_retries_missing_entries() {
        let cache = scratch_dir("bulk-cleanup");
        let _activity = resources::activity();
        let mut gone = Vec::new();
        let mut wanted = BTreeSet::new();
        let mut paths = Vec::new();
        let mut removed = 0;
        for i in 0..CACHE_BATCH * 3 + 13 {
            let kind = if i % 2 == 0 {
                PosterKind::Movie
            } else {
                PosterKind::Show
            };
            let url = format!("https://example.invalid/{i}.png");
            let path = cache_path(&cache, kind, &url);
            let shared = i % 11 == 0;
            let missing = i == 9;
            if !missing {
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(&path, b"poster").unwrap();
            }
            if shared {
                wanted.insert((kind, url.clone()));
            } else if !missing {
                removed += 1;
            }
            gone.push((kind, format!(" {url} ")));
            if i % 3 == 0 {
                gone.push((kind, url));
            }
            paths.push((path, shared));
        }
        assert_eq!(forget_unwanted(&cache, &gone, &wanted), removed);
        for (path, shared) in &paths {
            assert_eq!(path.exists(), *shared);
        }
        fs::write(&paths[9].0, b"later").unwrap();
        assert_eq!(forget_unwanted(&cache, &gone, &wanted), 1);
        assert!(!paths[9].0.exists());
        fs::remove_dir_all(cache).unwrap();
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn a_replaced_poster_survives_a_delayed_removal() {
        let cache = scratch_dir("replaced-cleanup");
        let path = cache_path(&cache, PosterKind::Movie, "https://example.invalid/a.jpg");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"old").unwrap();
        let old = open_candidate(&path).unwrap();
        fs::rename(&path, cache.join("old")).unwrap();
        fs::write(&path, b"replacement").unwrap();
        assert!(!remove_checked(&path, &old));
        assert_eq!(fs::read(&path).unwrap(), b"replacement");
        drop(old);
        fs::remove_dir_all(cache).unwrap();
    }

    #[test]
    fn deleted_videos_take_their_posters_unless_another_video_shows_them() {
        let dir = scratch_dir("forget");
        let gone = "https://image.tmdb.org/t/p/w342/gone.jpg";
        let shared = "https://image.tmdb.org/t/p/w342/show.jpg";
        let unrelated = "https://image.tmdb.org/t/p/w342/other.png";
        let movie = |url: &str| (PosterKind::Movie, url.to_string());
        let show = |url: &str| (PosterKind::Show, url.to_string());
        for (kind, url) in [movie(gone), show(shared), movie(unrelated), show(unrelated)] {
            let path = cache_path(&dir, kind, &url);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"poster").unwrap();
        }
        // The show's other episodes still show its poster, and a movie still shows the poster
        // a deleted show's was; nothing was ever cached for the last.
        let wanted: BTreeSet<(PosterKind, String)> = [show(shared), movie(unrelated)].into();
        let gone_posters = [
            movie(&format!(" {gone} ")),
            movie(gone),
            show(shared),
            show(unrelated),
            movie(""),
            movie("https://image.tmdb.org/t/p/w342/never-cached.jpg"),
        ];
        assert_eq!(forget_unwanted(&dir, &gone_posters, &wanted), 2);
        assert!(!cache_path(&dir, PosterKind::Movie, gone).exists());
        assert!(cache_path(&dir, PosterKind::Show, shared).is_file());
        assert!(cache_path(&dir, PosterKind::Movie, unrelated).is_file());
        assert!(
            !cache_path(&dir, PosterKind::Show, unrelated).exists(),
            "the show's copy goes; the movie keeps its own"
        );
        fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_cache_root_or_kind_cannot_redirect_reads_writes_or_sweeps() {
        use std::os::unix::fs::symlink;
        for linked_root in [true, false] {
            let app = scratch_dir("linked-folders");
            let cache = app.join("posters");
            let outside = app.join("elsewhere");
            let url = "https://example.invalid/poster.png";
            let path = cache_path(&cache, PosterKind::Movie, url);
            let original = cache_path(&outside, PosterKind::Movie, url);
            fs::create_dir_all(original.parent().unwrap()).unwrap();
            fs::write(&original, b"original").unwrap();
            let temp = original.with_file_name(".0123456789abcdef.png.123.0.tmp");
            fs::File::create_new(&temp)
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH)
                .unwrap();
            if linked_root {
                symlink(&outside, &cache).unwrap();
            } else {
                fs::create_dir(&cache).unwrap();
                symlink(original.parent().unwrap(), path.parent().unwrap()).unwrap();
            }
            assert!(cache_file(&path).is_err());
            assert!(store(&path, b"wrong").is_err());
            assert_eq!(
                forget_unwanted(&cache, &[(PosterKind::Movie, url.into())], &BTreeSet::new()),
                0
            );
            sweep_stale_temp_files(path.parent().unwrap());
            assert!(temp.exists());
            assert_eq!(fs::read(&original).unwrap(), b"original");
            fs::remove_dir_all(app).unwrap();
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn a_multiply_named_poster_is_left_alone() {
        let cache = scratch_dir("linked-file");
        let url = "https://example.invalid/poster.png";
        let path = cache_path(&cache, PosterKind::Movie, url);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let other = cache.join("unrelated");
        fs::write(&other, b"unrelated").unwrap();
        fs::hard_link(&other, &path).unwrap();
        assert!(cache_file(&path).is_err());
        assert!(store(&path, b"other").is_err());
        assert_eq!(
            forget_unwanted(&cache, &[(PosterKind::Movie, url.into())], &BTreeSet::new()),
            0
        );
        assert_eq!(fs::read(&path).unwrap(), b"unrelated");
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        fs::remove_dir_all(cache).unwrap();
    }

    #[test]
    fn posters_are_scaled_to_fill_the_cover() {
        let pixels = fit_poster(&poster_png(), 120, 180).unwrap();
        assert_eq!((pixels.width(), pixels.height()), (120, 180));
        assert_eq!(pixels.get_pixel(0, 0).0, [200, 30, 60, 255]);
        // A wider image is cropped to the cover's shape, not squashed.
        let fitted = fit_poster(&png(600, 300, [1, 2, 3, 255]), 100, 150).unwrap();
        assert_eq!((fitted.width(), fitted.height()), (100, 150));
        assert!(fit_poster(b"not an image", 10, 10).is_err());
    }

    #[test]
    fn images_too_large_to_be_posters_are_refused() {
        assert!(fit_poster(&png(MAX_POSTER_SIDE, 2, [9, 9, 9, 255]), 10, 15).is_ok());
        let wide = fit_poster(&png(MAX_POSTER_SIDE + 1, 2, [9, 9, 9, 255]), 10, 15);
        assert!(wide.is_err(), "wider than any poster");
        let tall = fit_poster(&png(2, MAX_POSTER_SIDE + 1, [9, 9, 9, 255]), 10, 15);
        assert!(tall.is_err(), "taller than any poster");
    }

    #[test]
    fn temporary_file_cleanup_only_matches_names_the_cache_writes() {
        assert!(poster_temp_name(".0123456789abcdef.jpg.1234.0.tmp"));
        for other in [
            ".0123456789ABCDEF.jpg.1234.0.tmp",
            ".0123456789abcdef.jpg.+1234.0.tmp",
            ".0123456789abcdef.jpg.1234.00.tmp",
        ] {
            assert!(!poster_temp_name(other), "{other}");
        }
    }

    #[test]
    fn sweep_checks_stale_and_fresh_files_across_multiple_batches() {
        let cache = scratch_dir("bulk-sweep");
        let path = |i: usize| cache.join(format!(".{i:016x}.jpg.77.{i}.tmp"));
        let long_ago = std::time::SystemTime::now() - STALE_TEMP_AGE - Duration::from_secs(60);
        for i in 0..137 {
            let file = fs::File::create_new(path(i)).unwrap();
            if i % 3 != 0 {
                file.set_modified(long_ago).unwrap();
            }
        }
        sweep_stale_temp_files(&cache);
        for i in 0..137 {
            assert_eq!(path(i).exists(), i % 3 == 0);
        }
        fs::remove_dir_all(cache).unwrap();
    }

    #[test]
    fn stale_temporary_files_are_swept_and_fresh_ones_kept() {
        let cache = scratch_dir("sweep");
        let old = cache.join(".0123456789abcdef.jpg.1.0.tmp");
        let fresh = cache.join(".0123456789abcdef.png.1.1.tmp");
        let unrelated = cache.join(".unrelated.tmp");
        let poster = cache.join("0123456789abcdef.jpg");
        for path in [&old, &fresh, &poster, &unrelated] {
            fs::write(path, b"x").unwrap();
        }
        let long_ago = std::time::SystemTime::now() - STALE_TEMP_AGE - Duration::from_secs(60);
        fs::File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(long_ago)
            .unwrap();
        for path in [&poster, &unrelated] {
            fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(long_ago)
                .unwrap();
        }
        sweep_stale_temp_files(&cache);
        assert!(!old.exists(), "a write cut short long ago is removed");
        assert!(fresh.exists(), "a write that may still be running is kept");
        assert!(
            unrelated.exists(),
            "unrelated temporary files must be left alone"
        );
        assert!(
            poster.exists(),
            "cached posters are never swept, however old"
        );
        sweep_stale_temp_files(&cache.join("missing"));
        fs::remove_dir_all(&cache).ok();
    }

    #[test]
    fn jpeg_posters_decode() {
        let image = image::RgbImage::from_pixel(60, 90, image::Rgb([10, 120, 240]));
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgb8(image)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        let pixels = fit_poster(&bytes, 30, 45).unwrap();
        assert_eq!((pixels.width(), pixels.height()), (30, 45));
        let [red, _, blue, _] = pixels.get_pixel(0, 0).0;
        assert!(blue > 200 && red < 40, "colour survives: {red}, {blue}");
    }

    #[test]
    fn an_exif_quarter_turn_keeps_both_ends_of_the_upright_cover() {
        use image::ImageEncoder;
        let source = image::RgbImage::from_fn(96, 64, |x, _| {
            // The outer bands would be lost by cropping to portrait first.
            image::Rgb(match x {
                0..16 => [245, 0, 0],
                80.. => [0, 0, 245],
                _ => [0, 245, 0],
            })
        });
        let mut bytes = Vec::new();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new(&mut bytes);
        // Little-endian TIFF, one SHORT orientation tag (6 = 90° clockwise).
        encoder
            .set_exif_metadata(vec![
                b'I', b'I', 42, 0, 8, 0, 0, 0, 1, 0, 0x12, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0,
                0, 0,
            ])
            .unwrap();
        encoder.encode_image(&source).unwrap();
        let pixels = fit_poster(&bytes, 32, 48).unwrap();
        assert_eq!((pixels.width(), pixels.height()), (32, 48));
        let centre = |y| pixels.get_pixel(16, y).0;
        assert!(centre(2)[0] > 200);
        assert!(centre(24)[1] > 200);
        assert!(centre(45)[2] > 200);
    }

    #[test]
    fn poster_end_markers_must_belong_to_the_full_image() {
        let image = image::RgbImage::from_pixel(16, 24, image::Rgb([20, 40, 60]));
        let mut jpeg = Vec::new();
        image::DynamicImage::ImageRgb8(image)
            .write_to(
                &mut std::io::Cursor::new(&mut jpeg),
                image::ImageFormat::Jpeg,
            )
            .unwrap();
        // A metadata segment whose payload contains a separate end marker.
        jpeg.splice(2..2, [0xff, 0xe2, 0, 4, 0xff, 0xd9]);
        assert!(complete_jpeg(&jpeg));
        jpeg.truncate(jpeg.len() - 2);
        assert!(!complete_jpeg(&jpeg));
        assert!(decode_poster(&jpeg).is_err());
        let mut png = poster_png();
        png.pop();
        assert!(decode_poster(&png).is_err());
        png.push(0);
        assert!(decode_poster(&png).is_err());
    }

    #[test]
    fn a_cut_short_poster_is_never_cached_and_a_damaged_copy_is_replaced() {
        let cache = scratch_dir("cut-short");
        let valid = poster_png();
        let cut = valid[..valid.len() - 1].to_vec();
        let (url, _server) = serve_poster(cut.clone());
        let (posters, rx) = service(&cache, |_| Ok(None));
        assert!(posters.request(request("", &url)));
        assert!(matches!(next(&rx), PosterOutcome::Unavailable));
        assert!(!cache_path(&cache, PosterKind::Movie, &url).exists());

        let (other, hits) = serve_poster(valid.clone());
        let damaged = cache_path(&cache, PosterKind::Movie, &other);
        fs::create_dir_all(damaged.parent().unwrap()).unwrap();
        fs::write(&damaged, cut).unwrap();
        assert!(posters.request(request("", &other)));
        assert!(matches!(next(&rx), PosterOutcome::Ready { .. }));
        assert_eq!(hits.lock().unwrap().len(), 1);
        assert_eq!(fs::read(damaged).unwrap(), valid);
        fs::remove_dir_all(&cache).ok();
    }

    #[test]
    fn the_lru_keeps_within_its_budget_and_evicts_the_oldest() {
        let mut lru = PosterLru::new(100);
        assert!(lru.insert("a".into(), 1, 40).is_empty());
        assert!(lru.insert("b".into(), 2, 40).is_empty());
        assert_eq!(lru.get("a"), Some(&1)); // a is now the most recent
        assert_eq!(lru.insert("c".into(), 3, 40), ["b"]);
        assert_eq!(lru.used(), 80);
        assert_eq!(lru.get("b"), None);
        // Replacing a value updates its size.
        assert!(lru.insert("a".into(), 9, 10).is_empty());
        assert_eq!(lru.used(), 50);
        // An entry bigger than the budget is kept on its own.
        assert_eq!(lru.insert("huge".into(), 0, 500), ["c", "a"]);
        assert_eq!(lru.get("huge"), Some(&0));
        assert_eq!(lru.used(), 500);
    }

    #[test]
    fn peeking_does_not_count_as_use() {
        let mut lru = PosterLru::new(100);
        lru.insert("old".into(), 1, 40);
        lru.insert("new".into(), 2, 40);
        // Peeking at the oldest leaves it the oldest...
        assert_eq!(lru.peek("old"), Some(&1));
        assert_eq!(lru.peek("absent"), None);
        assert_eq!(lru.insert("third".into(), 3, 40), ["old"]);
        // ...while getting it makes it the newest.
        assert_eq!(lru.get("new"), Some(&2));
        assert_eq!(lru.insert("fourth".into(), 4, 40), ["third"]);
        assert_eq!(lru.peek("new"), Some(&2));
    }

    #[test]
    fn poster_workers_start_only_for_usable_requests_and_restart_after_idle() {
        let dir = scratch_dir("poster-workers");
        let (posters, outcomes) = service(&dir, |_| Ok(None));
        assert_eq!(posters.shared.lock().workers, 0);
        assert!(!posters.request(request("", "N/A")));
        assert_eq!(posters.shared.lock().workers, 0);
        assert!(posters.request(request("tt0000001", "")));
        assert!(matches!(next(&outcomes), PosterOutcome::Unavailable));

        let deadline = Instant::now() + Duration::from_secs(10);
        while posters.shared.lock().workers != 0 {
            assert!(Instant::now() < deadline, "an idle worker did not retire");
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!posters.request(request("tt0000001", "")));
        assert_eq!(posters.shared.lock().workers, 0);
        assert!(posters.request(request("tt0000002", "")));
        assert!(matches!(next(&outcomes), PosterOutcome::Unavailable));
        drop(posters);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_failed_poster_thread_start_neither_loses_work_nor_disables_retries() {
        let mut queue = Queue::default();
        let first = request("first", "");
        assert_eq!(queue.submit(first.clone(), || false), Enqueued::Refused);
        assert!(queue.jobs.is_empty());
        assert_eq!(queue.workers, 0);
        assert_eq!(queue.submit(first.clone(), || true), Enqueued::Queued);
        assert_eq!(queue.take_ready(1), Some(first.clone()));
        let second = request("second", "");
        assert_eq!(queue.submit(second.clone(), || false), Enqueued::Queued);
        assert_eq!(queue.workers, 1);
        assert!(queue.in_flight.remove(&first));
        assert_eq!(queue.take_ready(1), Some(second));
    }

    #[test]
    fn poster_worker_growth_waits_for_independent_sources_and_respects_the_ceiling() {
        let mut queue = Queue::default();
        let url = "https://x/shared.jpg";
        assert_eq!(queue.submit(request("one", url), || true), Enqueued::Queued);
        assert!(queue.take_ready(1).is_some());
        assert_eq!(
            queue.submit(request("alias", url), || panic!("same source")),
            Enqueued::Queued
        );
        assert_eq!(queue.workers, 1);
        assert_eq!(queue.submit(request("two", ""), || true), Enqueued::Queued);
        assert_eq!(queue.workers, 2);
        assert!(queue.take_ready(1).is_none());
        assert_eq!(
            queue.submit(request("three", ""), || panic!("one standby is enough")),
            Enqueued::Queued
        );
        // Capacity returns without a new submission. The standby can take
        // the next job, then bring in another worker before its own lookup.
        assert!(queue.take_ready(3).is_some());
        queue.grow(|| true);
        assert_eq!(queue.workers, MAX_WORKERS);
        assert!(queue.take_ready(3).is_some());
        assert_eq!(
            queue.submit(request("four", ""), || panic!("past provider ceiling")),
            Enqueued::Queued
        );
    }

    #[test]
    fn poster_admission_scales_with_capacity_without_exceeding_the_provider_limit() {
        let mut queue = Queue::default();
        for id in ["one", "two", "three", "four"] {
            enqueue(&mut queue, request(id, ""));
        }
        let first = queue.take_ready(1).unwrap();
        assert_eq!(first.imdb_id, "four");
        assert!(queue.take_ready(1).is_none());
        let second = queue.take_ready(2).unwrap();
        assert!(queue.take_ready(2).is_none());
        let third = queue.take_ready(8).unwrap();
        assert_eq!(queue.in_flight.len(), 3);
        assert!(queue.take_ready(8).is_none());
        // Under pressure, let current jobs finish and keep the waiting request.
        for done in [first, second, third] {
            assert!(queue.take_ready(1).is_none());
            assert!(queue.in_flight.remove(&done));
        }
        assert_eq!(queue.take_ready(1).unwrap().imdb_id, "one");
        assert!(queue.take_ready(8).is_none());
    }

    #[test]
    fn retiring_posters_keep_their_slot_and_block_only_their_own_source() {
        let mut queue = Queue::default();
        let old = request("old", "https://x/shared.jpg");
        let same_source = request("new", &old.url);
        let other = request("other", "");
        queue.retiring.insert(old.clone());
        enqueue(&mut queue, other.clone());
        enqueue(&mut queue, same_source.clone());
        assert!(queue.take_ready(1).is_none());
        assert_eq!(queue.take_ready(2), Some(other));
        assert!(queue.take_ready(3).is_none());
        queue.retiring.remove(&old);
        assert_eq!(queue.take_ready(2), Some(same_source));
    }

    #[test]
    fn the_newest_request_is_served_first_and_a_repeat_moves_to_the_front() {
        let mut queue = Queue::default();
        let queued = Enqueued::Queued;
        assert_eq!(
            enqueue(&mut queue, request("", "https://x/old.jpg")),
            queued
        );
        assert_eq!(
            enqueue(&mut queue, request("", "https://x/new.jpg")),
            queued
        );
        assert_eq!(queue.jobs.last().unwrap().url, "https://x/new.jpg");
        // Asked for again (it came back into view): now the newest, and still queued once.
        assert_eq!(
            enqueue(&mut queue, request("", "https://x/old.jpg")),
            queued
        );
        assert_eq!(queue.jobs.len(), 2);
        assert_eq!(queue.jobs.pop().unwrap().url, "https://x/old.jpg");
        assert_eq!(queue.jobs.pop().unwrap().url, "https://x/new.jpg");
        // A poster being fetched is on its way already; one that failed a moment ago, or
        // without any identity, is refused.
        queue.in_flight.insert(request("", "https://x/busy.jpg"));
        assert_eq!(
            enqueue(&mut queue, request("", "https://x/busy.jpg")),
            Enqueued::InFlight
        );
        queue.failed.insert(request("tt9", ""), Instant::now());
        assert_eq!(enqueue(&mut queue, request("tt9", "")), Enqueued::Refused);
        assert_eq!(enqueue(&mut queue, request("", "")), Enqueued::Refused);
        assert!(queue.jobs.is_empty());
        // A failure long ago no longer holds a poster back.
        queue.failed.insert(
            request("tt8", ""),
            Instant::now()
                .checked_sub(RETRY_AFTER + Duration::from_secs(1))
                .unwrap(),
        );
        assert_eq!(enqueue(&mut queue, request("tt8", "")), queued);
        queue.closed = true;
        assert_eq!(
            enqueue(&mut queue, request("", "https://x/late.jpg")),
            Enqueued::Refused
        );
    }

    #[test]
    fn a_burst_of_failed_posters_expires_in_steps_without_delaying_or_losing_a_retry() {
        let mut failed = RecentFailures::default();
        let start = Instant::now();
        let deadline = start + RETRY_AFTER;
        let count = MAX_QUEUED * 4;
        for i in 0..count {
            failed.insert(request(&format!("tt{i:07}"), ""), start);
        }
        let last = request(&format!("tt{:07}", count - 1), "");
        assert!(failed.blocks(&last, deadline - Duration::from_millis(1)));
        failed.expire(deadline);
        assert_eq!(failed.order.len(), count - RecentFailures::CLEANUP_STEP);
        assert_eq!(failed.by_request.len(), failed.order.len());
        // The last request has not reached the head yet. It can still be
        // retried immediately, and the old timestamp cannot clear a new one.
        assert!(!failed.blocks(&last, deadline));
        failed.insert(last.clone(), deadline);
        for _ in 0..count.div_ceil(RecentFailures::CLEANUP_STEP) {
            failed.expire(deadline);
        }
        assert_eq!(failed.order.len(), 1);
        assert_eq!(failed.by_request.len(), 1);
        assert!(failed.blocks(&last, deadline));
        failed.expire(deadline + RETRY_AFTER);
        assert!(failed.order.is_empty() && failed.by_request.is_empty());
    }

    #[test]
    fn changing_a_key_or_library_discards_both_poster_failure_indexes() {
        let dir = scratch_dir("poster-retry");
        let (posters, _) = service(&dir, |_| Ok(None));
        let req = request("tt1111111", "");
        for change_key in [true, false] {
            posters
                .shared
                .lock()
                .failed
                .insert(req.clone(), Instant::now());
            assert!(!posters.request(req.clone()));
            if change_key {
                posters.reset_failures();
            } else {
                posters.forget_queued();
            }
            let queue = posters.shared.lock();
            assert!(queue.failed.by_request.is_empty());
            assert!(queue.failed.order.is_empty());
        }
        drop(posters);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn the_queue_keeps_only_the_latest_requests() {
        let mut queue = Queue::default();
        for i in 0..MAX_QUEUED + 10 {
            enqueue(&mut queue, request("", &format!("https://x/{i}.jpg")));
        }
        assert_eq!(queue.jobs.len(), MAX_QUEUED);
        assert_eq!(
            queue.jobs[0].url, "https://x/10.jpg",
            "the oldest were dropped"
        );
        assert_eq!(
            queue.jobs.last().unwrap().url,
            format!("https://x/{}.jpg", MAX_QUEUED + 9)
        );
    }

    #[test]
    fn a_poster_is_downloaded_once_then_served_from_the_cache() {
        let cache = scratch_dir("download");
        let (url, hits) = serve_poster(poster_png());
        let (posters, rx) = service(&cache, |_| Ok(None));
        posters.request(request("", &url));
        match next(&rx) {
            PosterOutcome::Ready {
                identity,
                url: from,
                pixels,
            } => {
                assert_eq!(identity, url);
                assert_eq!(from, url);
                assert_eq!((pixels.width(), pixels.height()), (120, 180));
            }
            _ => panic!("expected a poster"),
        }
        assert!(cache_path(&cache, PosterKind::Movie, &url).is_file());
        assert!(
            !cache.join(cache_file_name(&url)).exists(),
            "only in its kind's folder"
        );
        // At a new size (another display scale), from the cache: no second download.
        posters.request(PosterRequest {
            width: 240,
            height: 360,
            ..request("", &url)
        });
        match next(&rx) {
            PosterOutcome::Ready { pixels, .. } => {
                assert_eq!((pixels.width(), pixels.height()), (240, 360))
            }
            _ => panic!("expected a poster"),
        }
        assert_eq!(hits.lock().unwrap().len(), 1);
        // A show's poster goes into the shows' folder.
        let (show_url, _show) = serve_bytes(poster_png(), "show.png");
        posters.request(PosterRequest {
            kind: PosterKind::Show,
            ..request("", &show_url)
        });
        assert!(matches!(next(&rx), PosterOutcome::Ready { .. }));
        assert!(cache_path(&cache, PosterKind::Show, &show_url).is_file());
        assert!(!cache_path(&cache, PosterKind::Movie, &show_url).exists());
        fs::remove_dir_all(&cache).ok();
    }

    #[test]
    fn something_that_is_not_an_image_is_not_cached() {
        let cache = scratch_dir("not-image");
        let (url, _server) = serve_bytes(b"<html>Not found</html>".to_vec(), "poster.jpg");
        let (posters, rx) = service(&cache, |_| Ok(None));
        posters.request(request("", &url));
        assert!(matches!(next(&rx), PosterOutcome::Unavailable));
        assert!(!cache_path(&cache, PosterKind::Movie, &url).exists());
        // A damaged cache entry is replaced on this request, without a retry delay.
        let valid = poster_png();
        let (other, _other) = serve_poster(valid.clone());
        let damaged = cache_path(&cache, PosterKind::Movie, &other);
        fs::create_dir_all(damaged.parent().unwrap()).unwrap();
        fs::write(&damaged, b"garbage").unwrap();
        posters.request(request("", &other));
        assert!(matches!(next(&rx), PosterOutcome::Ready { .. }));
        assert_eq!(fs::read(damaged).unwrap(), valid);
        fs::remove_dir_all(&cache).ok();
    }

    #[test]
    fn a_bad_saved_address_is_repaired_only_with_readable_cover_art() {
        let cache = scratch_dir("bad-address");
        const REPLACEMENT: &str = "HTTPS://example.invalid/cover.png";
        let cached = cache_path(&cache, PosterKind::Movie, REPLACEMENT);
        fs::create_dir_all(cached.parent().unwrap()).unwrap();
        fs::write(&cached, poster_png()).unwrap();
        let (posters, rx) = service(&cache, |id| {
            Ok(Some(
                if id == "tt0133093" {
                    REPLACEMENT
                } else {
                    "invalid"
                }
                .into(),
            ))
        });
        assert!(posters.request(request("tt0133093", "old invalid address")));
        assert!(matches!(next(&rx),
            PosterOutcome::UrlFound { imdb_id, previous, url }
            if imdb_id == "tt0133093" && previous == "old invalid address" && url == REPLACEMENT
        ));
        assert!(matches!(next(&rx),
            PosterOutcome::Ready { identity, url, .. }
            if identity == REPLACEMENT && url == REPLACEMENT
        ));
        assert!(posters.request(request("tt0000001", "old invalid address")));
        assert!(matches!(next(&rx), PosterOutcome::Unavailable));
        assert!(cached.is_file());
        fs::remove_dir_all(&cache).ok();
    }

    #[test]
    fn a_poster_address_serving_an_error_page_can_be_repaired() {
        let cache = scratch_dir("soft-miss");
        let (base, hits) = test_server::serve_bytes(vec![
            ("GET", "/busy", 503, b"Try again".to_vec()),
            ("GET", "/gone", 200, b"<html>Image removed</html>".to_vec()),
            ("GET", "/art.png", 200, poster_png()),
        ]);
        let live = format!("{base}/art.png");
        let gone = format!("{base}/gone");
        let replacement = live.clone();
        let lookups = Arc::new(AtomicUsize::new(0));
        let counter = lookups.clone();
        let (posters, rx) = service(&cache, move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(Some(replacement.clone()))
        });
        assert!(posters.request(request("tt0000001", &format!("{base}/busy"))));
        assert!(matches!(next(&rx), PosterOutcome::Unavailable));
        assert_eq!(lookups.load(Ordering::SeqCst), 0);
        assert!(posters.request(request("tt0000001", &gone)));
        assert!(
            matches!(next(&rx), PosterOutcome::UrlFound { previous, url, .. }
            if previous == gone && url == live)
        );
        assert!(matches!(next(&rx), PosterOutcome::Ready { identity, .. } if identity == live));
        assert_eq!(lookups.load(Ordering::SeqCst), 1);
        assert_eq!(hits.lock().unwrap().len(), 3);
        assert!(!cache_path(&cache, PosterKind::Movie, &gone).exists());
        assert!(cache_path(&cache, PosterKind::Movie, &live).is_file());
        fs::remove_dir_all(&cache).ok();
    }

    #[test]
    fn an_expired_provider_image_is_tried_once_before_the_next_source() {
        let cache = scratch_dir("expired-fallback");
        let (base, seen) = test_server::serve_bytes(vec![
            ("GET", "/gone.png", 410, Vec::new()),
            ("GET", "/other.png", 404, Vec::new()),
            ("GET", "/live.png", 200, poster_png()),
        ]);
        let gone = format!("{base}/gone.png");
        let live = format!("{base}/live.png");
        let (tx, rx) = mpsc::channel();
        let posters = PosterService::start_with(
            cache.clone(),
            move |_, try_poster| {
                for file in ["gone", "other", "other", "live"] {
                    if let Some(image) = try_poster(format!("{base}/{file}.png"))? {
                        return Ok(Some(image));
                    }
                }
                Ok(None)
            },
            move |_, outcome| {
                let _ = tx.send(outcome);
            },
            true,
        );
        assert!(posters.request(request("tt0133093", &gone)));
        assert!(
            matches!(next(&rx), PosterOutcome::UrlFound { previous, url, .. }
            if previous == gone && url == live)
        );
        assert!(matches!(next(&rx), PosterOutcome::Ready { identity, .. } if identity == live));
        assert_eq!(seen.lock().unwrap().len(), 3);
        assert!(cache_path(&cache, PosterKind::Movie, &live).is_file());
        assert!(!cache_path(&cache, PosterKind::Movie, &gone).exists());
        fs::remove_dir_all(&cache).ok();
    }

    #[test]
    fn a_missing_url_is_looked_up_and_reported_before_the_poster() {
        let cache = scratch_dir("lookup");
        let (url, _server) = serve_poster(poster_png());
        let found = url.clone();
        let (posters, rx) = service(&cache, move |id| {
            assert_eq!(id, "tt0133093");
            Ok(Some(found.clone()))
        });
        posters.request(request("tt0133093", ""));
        match next(&rx) {
            PosterOutcome::UrlFound {
                imdb_id,
                previous,
                url: got,
            } => {
                assert!(previous.is_empty());
                assert_eq!(imdb_id, "tt0133093");
                assert_eq!(got, url);
            }
            _ => panic!("expected the URL first"),
        }
        match next(&rx) {
            PosterOutcome::Ready {
                identity,
                url: from,
                ..
            } => {
                assert_eq!(identity, "imdb:tt0133093");
                assert_eq!(from, url);
            }
            _ => panic!("expected the poster"),
        }
        fs::remove_dir_all(&cache).ok();
    }

    #[test]
    fn a_refused_lookup_stops_lookups_until_reset() {
        let cache = scratch_dir("fatal");
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let (posters, rx) = service(&cache, move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            Err(ResolveError::Refused)
        });
        posters.request(request("tt0000001", ""));
        assert!(matches!(next(&rx), PosterOutcome::Unavailable));
        posters.request(request("tt0000002", ""));
        assert!(matches!(next(&rx), PosterOutcome::Unavailable));
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "no lookup after a fatal answer"
        );
        // A failed poster is not asked for again right away...
        posters.request(request("tt0000001", ""));
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
        // ...until failures are reset (a new key).
        posters.reset_failures();
        posters.request(request("tt0000001", ""));
        assert!(matches!(next(&rx), PosterOutcome::Unavailable));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        fs::remove_dir_all(&cache).ok();
    }

    #[test]
    fn posters_without_a_usable_source_are_unavailable() {
        let cache = scratch_dir("none");
        let (posters, rx) = service(&cache, |_| Ok(None));
        posters.request(request("", "file:///etc/passwd"));
        assert!(matches!(next(&rx), PosterOutcome::Unavailable));
        posters.request(request("tt0000009", ""));
        assert!(matches!(next(&rx), PosterOutcome::Unavailable));
        // Nothing to go on at all: not even queued.
        posters.request(request("", ""));
        assert!(rx.recv_timeout(Duration::from_millis(300)).is_err());
        fs::remove_dir_all(&cache).ok();
    }

    #[test]
    fn a_panicking_lookup_is_reported_and_the_workers_carry_on() {
        let cache = scratch_dir("panic");
        let (url, _server) = serve_poster(poster_png());
        let (posters, rx) = service(&cache, |_| panic!("decoder bug"));
        for i in 0..MAX_WORKERS + 1 {
            posters.request(request(&format!("tt000000{i}"), ""));
            assert!(matches!(next(&rx), PosterOutcome::Unavailable));
        }
        // Every worker survived its panic.
        posters.request(request("", &url));
        assert!(matches!(next(&rx), PosterOutcome::Ready { .. }));
        fs::remove_dir_all(&cache).ok();
    }

    #[test]
    fn an_expired_tmdb_cover_allows_omdb_but_a_temporary_outage_does_not() {
        let tmdb_reply = r#"{"movie_results":[{"id":1,"poster_path":"/gone.jpg"}],"tv_results":[],"tv_episode_results":[]}"#;
        let (tmdb, tmdb_seen) = test_server::serve(vec![
            ("GET", "/3/find/tt0000001", 200, tmdb_reply.into()),
            ("GET", "/3/find/tt0000002", 200, tmdb_reply.into()),
        ]);
        let (omdb, omdb_seen) = test_server::serve(vec![(
            "GET",
            "i=tt0000001",
            200,
            r#"{"Title":"T","Poster":"https://example.invalid/live.jpg","Response":"True"}"#.into(),
        )]);
        let lookup = PosterLookup {
            endpoints: Some((format!("{omdb}/"), format!("{tmdb}/3"))),
            ..PosterLookup::new(Arc::new(Mutex::new(PosterKeys {
                omdb: "key".into(),
                tmdb: "token".into(),
                revision: 0,
            })))
        };
        let replacement = lookup.resolve_with("tt0000001", |url| {
            Ok((!url.ends_with("/gone.jpg")).then_some(url))
        });
        assert_eq!(
            replacement,
            Ok(Some("https://example.invalid/live.jpg".into()))
        );
        let outage = lookup.resolve_with::<String>("tt0000002", |_| Err(ResolveError::Failed));
        assert_eq!(outage, Err(ResolveError::Failed));
        assert_eq!(tmdb_seen.lock().unwrap().len(), 2);
        assert_eq!(omdb_seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn poster_lookups_ask_tmdb_first_then_omdb_until_both_refuse() {
        let found = |id: &str, path: &str| {
            format!(
                r#"{{"movie_results":[{{"id":{id},"poster_path":"{path}"}}],"tv_results":[],"tv_episode_results":[]}}"#
            )
        };
        let (tmdb_base, tmdb_seen) = test_server::serve(vec![
            ("GET", "/3/find/tt0000001", 200, found("1", "/one.jpg")),
            (
                "GET",
                "/3/find/tt0000002",
                200,
                r#"{"movie_results":[],"tv_results":[],"tv_episode_results":[]}"#.to_string(),
            ),
            (
                "GET",
                "/3/find/tt0000003",
                401,
                r#"{"status_code":7}"#.to_string(),
            ),
            ("GET", "/3/find/tt0000005", 200, found("5", "/five.jpg")),
        ]);
        let poster = |url: &str| format!(r#"{{"Title":"T","Poster":"{url}","Response":"True"}}"#);
        let (omdb_base, omdb_seen) = test_server::serve(vec![
            (
                "GET",
                "i=tt0000002",
                200,
                poster("https://m.media-amazon.com/two.jpg"),
            ),
            (
                "GET",
                "i=tt0000003",
                200,
                poster("https://m.media-amazon.com/three.jpg"),
            ),
            (
                "GET",
                "i=tt0000004",
                401,
                r#"{"Response":"False","Error":"Request limit reached!"}"#.to_string(),
            ),
        ]);
        let keys = Arc::new(Mutex::new(PosterKeys {
            omdb: "key".into(),
            tmdb: "token".into(),
            revision: 0,
        }));
        let lookup = PosterLookup {
            endpoints: Some((format!("{omdb_base}/"), format!("{tmdb_base}/3"))),
            ..PosterLookup::new(keys.clone())
        };
        assert_eq!(
            lookup.resolve("tt0000001"),
            Ok(Some("https://image.tmdb.org/t/p/w342/one.jpg".into()))
        );
        // TMDB has no poster: OMDb's.
        assert_eq!(
            lookup.resolve("tt0000002"),
            Ok(Some("https://m.media-amazon.com/two.jpg".into()))
        );
        // TMDB refuses its token: OMDb's, and TMDB is not asked again...
        assert_eq!(
            lookup.resolve("tt0000003"),
            Ok(Some("https://m.media-amazon.com/three.jpg".into()))
        );
        // ...and once OMDb's daily limit is used up too, nothing can be asked.
        assert_eq!(lookup.resolve("tt0000004"), Err(ResolveError::Refused));
        assert_eq!(lookup.resolve("tt0000009"), Err(ResolveError::Refused));
        assert_eq!(tmdb_seen.lock().unwrap().len(), 3);
        assert_eq!(omdb_seen.lock().unwrap().len(), 3);
        // A new token is asked at once.
        keys.lock().unwrap().tmdb = "new-token".into();
        assert_eq!(
            lookup.resolve("tt0000005"),
            Ok(Some("https://image.tmdb.org/t/p/w342/five.jpg".into()))
        );
        // Without any key there is nothing to ask.
        *keys.lock().unwrap() = PosterKeys::default();
        assert_eq!(lookup.resolve("tt0000001"), Err(ResolveError::Refused));
    }
}
