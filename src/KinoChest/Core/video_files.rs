//! The files KinoChest knows as videos. The uninstaller compiles this file too, and never deletes
//! one of them.
use std::path::Path;

/// The extensions of video files, from the earliest formats to 2026's (lower case, without the
/// dot): the containers, recordings, and streams that players, operating systems, and media
/// libraries know as video, or that cameras and recorders write, whose extension means nothing
/// else. Those that video shares with other kinds of file are in [`SHARED_VIDEO_EXTENSIONS`].
/// Left out: disc images (`.iso`), playlists and links (`.m3u`, `.strm`), a disc's or camera's
/// index files (`.ifo`, `.bdmv`), pictures, animated or not (`.gif`, `.webp`, `.heic`), sound
/// alone (`.mka`, `.m4a`), Flash programs (`.swf`), scripts (`.avs`), raw footage kept a frame to
/// a file (`.ari`, `.arx`), the small copies cameras record beside a clip (`.lrv`, `.lrf`), and
/// names other files use that a file's first bytes cannot settle (`.str`, `.txd`, `.cpk`).
#[rustfmt::skip]
pub const VIDEO_EXTENSIONS: &[&str] = &[
    // MPEG-4 and QuickTime (ISO base media), and their variants and phone formats.
    "mp4", "m4v", "mp4v", "mpv4", "mpeg4", "mov", "qt", "moov", "hdmov", "mqv", "3gp", "3gpp",
    "3g2", "3gp2", "3gpp2", "k3g", "skm", "svi", "f4v", "f4p", "ismv", "cmfv",
    // Matroska and WebM.
    "mkv", "mk3d", "webm",
    // AVI and its relatives.
    "avi", "divx", "xvid", "bivx", "avf", "amv", "mtv",
    // Windows Media, and Windows' recorded TV.
    "wmv", "wm", "asf", "dvr-ms", "wtv",
    // Flash Video.
    "flv", "fxm",
    // MPEG-1 and MPEG-2 program streams, and their video alone.
    "mpg", "mpeg", "mpe", "mpeg1", "mpeg2", "m1s", "m1v", "m2v", "mpv", "mp2v", "mpv2", "m2p",
    "pva",
    // DVD, HD DVD, DVD-VR, and Blu-ray 3D.
    "vob", "evo", "vro", "ssif",
    // MPEG transport streams, and the recorders and camcorders that write them.
    "m2t", "m2ts", "mts", "tts", "amrec", "tod", "vdr", "ty", "ty+", "tivo",
    // Ogg video.
    "ogv", "ogm", "axv",
    // RealMedia.
    "rm", "rmvb", "rmhd", "rv", "ivr",
    // Other containers, and screen recorders' own.
    "nsv", "nuv", "viv", "vivo", "dv", "mxf", "gxf", "lxf", "gvi", "xesc", "kux", "movie",
    "camrec", "trec",
    // Video streams on their own (raw bitstreams and uncompressed video). x264, x265 and x266
    // are the open-source encoders of H.264, H.265 and H.266, whose names their output is given,
    // or is left with when a release's own extension is lost (`Movie.2019.1080p.BluRay.x264`).
    "264", "h264", "x264", "h26l", "265", "h265", "x265", "hevc", "266", "h266", "x266", "vvc",
    "evc", "apv", "obu", "ivf", "vc1", "rcv", "261", "h261", "263", "h263", "cavs", "avs2",
    "avs3", "vc2", "dnxhd", "dnxhr", "mjpg", "mjpeg", "mj2", "mjp2", "y4m", "yuv", "yuv10",
    "v210", "vp3", "vp6", "vp7", "svq3",
    // Cameras: raw video, 360° video, and Apple Immersive Video.
    "r3d", "braw", "crm", "nev", "cine", "insv", "osv", "aivu",
    // Security cameras and video recorders.
    "dav", "crf", "ifv", "lvf", "mvr", "mxg",
    // Animation, games, consoles, and devices (media players, the Nintendo DS).
    "fli", "flc", "flic", "flm", "smk", "bik", "bik2", "bk2", "roq", "thp", "xmv", "usm", "vqa",
    "mve", "bmv", "yop", "moflex", "mods", "pss", "pmf", "ipu", "cdxl", "imx", "mvi", "pdv",
    "smv", "dpg",
];

/// Extensions video files share with other kinds of file: TypeScript and Qt translations
/// (`.ts`), tab-separated values (`.tsv`), PostScript (`.ps`), tracker music (`.mod`, `.dsm`), a
/// program's data (`.dat`), MPEG audio (`.mp2`), Ogg audio (`.ogg`), spreadsheets (`.dif`), Java's
/// serialized objects (`.ser`), Paint Shop Pro pictures (`.psp`), scripts (`.nut`), and more. A
/// file with one is a video only when its first bytes are a video's (see `Core/signature.rs`).
#[rustfmt::skip]
pub const SHARED_VIDEO_EXTENSIONS: &[&str] = &[
    // MPEG transport streams: Beyond TV, Topfield, and other recorders' names for them.
    "ts", "tsv", "tp", "trp", "tpr", "tps", "rec",
    // MPEG program streams: Video CD (`.dat`), camcorders (`.mod`), MPEG-1 streams.
    "ps", "mod", "mp2", "dat",
    // Ogg (and Annodex) with video in it.
    "ogg", "ogx", "anx",
    // RealMedia's rarer names.
    "rmm", "rmj", "rms", "rmx", "rmv", "rvx",
    // The Amiga's IFF animations (Unity's animation clips are `.anim` too).
    "anim", "anim1", "anim2", "anim3", "anim4", "anim5", "anim6", "anim7", "anim8", "anim9",
    "animj",
    // DV, raw H.264, Dirac, NUT, ARMovie, SER (astronomy cameras), DirectShow Media, and the
    // MP4s of the PSP and of GoPro's 360° cameras.
    "dif", "avc", "drc", "nut", "rpl", "ser", "dsm", "dsv", "psp", "360",
];

/// What a file's extension says of it being a video.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoExtension {
    /// Not a video file's extension.
    No,
    /// A video file's extension, and nothing else's.
    Video,
    /// An extension video shares with other kinds of file: the file's first bytes tell.
    Shared,
}

/// What `path`'s extension says of it being a video file, whatever its case (`.MKV`).
pub fn video_extension(path: &Path) -> VideoExtension {
    let Some(extension) = path.extension().and_then(|ext| ext.to_str()) else {
        return VideoExtension::No;
    };
    let extension = extension.to_ascii_lowercase();
    if VIDEO_EXTENSIONS.contains(&extension.as_str()) {
        VideoExtension::Video
    } else if SHARED_VIDEO_EXTENSIONS.contains(&extension.as_str()) {
        VideoExtension::Shared
    } else {
        VideoExtension::No
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_files_are_known_by_their_extensions_whatever_the_case() {
        for name in [
            "Movie.mp4",
            "Movie.MKV",
            "Movie.Avi",
            "Movie.webm",
            "Old.Film.rmvb",
            "Old.Film.divx",
            "Old.Film.3gp",
            "Old.Film.mpe",
            "Old.Film.VOB",
            "Old.Film.qt",
            "Show.S01E01.dvr-ms",
            "Show.S01E01.wtv",
            "Show.S01E01.ty+",
            "Clip.MTS",
            "Clip.m2ts",
            "Clip.264",
            "Clip.hevc",
            "Clip.vvc",
            "Clip.ivf",
            "Clip.y4m",
            "Clip.mxf",
            "Clip.r3d",
            "Clip.braw",
            "Clip.NEV",
            "Clip.insv",
            "Clip.OSV",
            "Concert.aivu",
            "Camera.dav",
            "Intro.bik",
            "Logo.flc",
            "Early.Film.m1s",
            "Lesson.trec",
            "Player.smv",
            "Homebrew.dpg",
            // x264, x265 and x266: H.264, H.265 and H.266 by their encoders' names.
            "Movie.2019.1080p.BluRay.x264",
            "Clip.X265",
            "Clip.x266",
        ] {
            assert_eq!(
                video_extension(Path::new(name)),
                VideoExtension::Video,
                "{name}"
            );
        }
        // Shared with other kinds of file: the first bytes tell.
        for name in [
            "Recording.ts",
            "Recording.TS",
            "Recording.rec",
            "Recording.tsv",
            "AVSEQ01.DAT",
            "Holiday.MOD",
            "Stream.ps",
            "Film.ogg",
            "Clip.dif",
            "Clip.avc",
            "Old.Film.rmm",
            "Panorama.360",
            "Video.psp",
            "Talk.anx",
            "Deluxe.anim",
            "Deluxe.ANIM5",
        ] {
            assert_eq!(
                video_extension(Path::new(name)),
                VideoExtension::Shared,
                "{name}"
            );
        }
        for name in [
            "Poster.jpg",
            "Song.mp3",
            "Track.mka",
            "Notes.txt",
            "Disc.iso",
            "List.m3u8",
            "Movie.strm",
            "VIDEO_TS.IFO",
            "index.bdmv",
            "Clip.lrv",
            "Frame.ari",
            "Frame.arx",
            "Animation.gif",
            "Intro.swf",
            "Script.avs",
            "Archive.zip",
            "Movie",
            "Movie.2019",
            ".hidden",
        ] {
            assert_eq!(
                video_extension(Path::new(name)),
                VideoExtension::No,
                "{name}"
            );
        }
    }

    #[test]
    fn the_extension_lists_are_lower_case_and_name_each_extension_once() {
        let mut seen = std::collections::HashSet::new();
        for extension in VIDEO_EXTENSIONS.iter().chain(SHARED_VIDEO_EXTENSIONS) {
            assert_eq!(*extension, extension.to_ascii_lowercase(), "{extension}");
            assert!(!extension.starts_with('.'), "{extension}");
            assert!(seen.insert(*extension), "{extension} is listed twice");
        }
        // What was always found by its extension still is, `.ts` aside, which TypeScript shares.
        for extension in [
            "mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "mpeg", "mpg", "m2ts", "vob",
            "ogv",
        ] {
            assert!(VIDEO_EXTENSIONS.contains(&extension), "{extension}");
        }
        assert!(SHARED_VIDEO_EXTENSIONS.contains(&"ts"));
    }
}
