//! Album metadata as edited in the GUI, tag writing and filing into the library.

use crate::mb::{self, Cover, Http, Release, VARIOUS_ARTISTS_ID};
use crate::staging::StagedDisc;
use metaflac::block::{Block, BlockType, Picture, PictureType};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Default)]
pub struct TrackMeta {
    pub number: u32,
    pub title: String,
    pub artist: String,
    pub isrc: String,
    pub seconds: u32,
    /// File name in the staging folder.
    pub file: String,
    // MusicBrainz data that is only valid while `artist` is unchanged.
    mb_artist: String,
    artist_sort: String,
    artists: Vec<String>,
    artist_ids: Vec<String>,
    track_id: String,
    recording_id: String,
}

#[derive(Clone, Default)]
pub struct AlbumMeta {
    pub album: String,
    pub albumartist: String,
    pub date: String,
    pub original_date: String,
    pub label: String,
    pub catno: String,
    pub barcode: String,
    pub disc_number: u32,
    pub disc_total: u32,
    /// Compilation: filed under "Various Artists" with the artist in the file name.
    pub various: bool,
    pub tracks: Vec<TrackMeta>,
    /// Number of tracks MusicBrainz lists for this disc (0 = no release chosen).
    pub release_track_count: usize,
    // MusicBrainz data carried through to the tags.
    mb_albumartist: String,
    albumartist_sort: String,
    albumartist_ids: Vec<String>,
    country: String,
    status: String,
    script: String,
    media: String,
    release_types: Vec<String>,
    release_id: String,
    group_id: String,
    disc_id: String,
}

impl AlbumMeta {
    /// Metadata from the rip itself (what the ripper found for the disc).
    pub fn from_disc(disc: &StagedDisc) -> AlbumMeta {
        AlbumMeta {
            album: disc.album.clone(),
            albumartist: disc.artist.clone(),
            date: disc.date.clone(),
            barcode: disc.barcode.clone(),
            disc_number: 1,
            disc_total: 1,
            disc_id: disc.disc_id.clone(),
            tracks: disc
                .tracks
                .iter()
                .enumerate()
                .map(|(i, t)| TrackMeta {
                    number: i as u32 + 1,
                    title: t.title.clone(),
                    artist: if t.artist.is_empty() {
                        disc.artist.clone()
                    } else {
                        t.artist.clone()
                    },
                    isrc: t.isrc.clone(),
                    seconds: t.seconds,
                    file: t.file.clone(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    /// Metadata from a MusicBrainz release, for the medium at `medium_index`.
    pub fn from_release(disc: &StagedDisc, release: &Release, medium_index: usize) -> AlbumMeta {
        let mut meta = AlbumMeta::from_disc(disc);
        let various = release.artist_ids.iter().any(|id| id == VARIOUS_ARTISTS_ID);
        meta.album = release.title.clone();
        meta.albumartist = if various {
            "Various Artists".into()
        } else {
            release.artist.clone()
        };
        meta.mb_albumartist = meta.albumartist.clone();
        meta.albumartist_sort = release.artist_sort.clone();
        meta.albumartist_ids = release.artist_ids.clone();
        meta.date = release.date.clone();
        meta.original_date = release.original_date.clone();
        meta.label = release.label.clone();
        meta.catno = release.catno.clone();
        if !release.barcode.is_empty() {
            meta.barcode = release.barcode.clone();
        }
        meta.country = release.country.clone();
        meta.status = release.status.clone();
        meta.script = release.script.clone();
        meta.release_types = release.release_types.clone();
        meta.release_id = release.id.clone();
        meta.group_id = release.group_id.clone();
        meta.various = various;
        meta.disc_total = release.media.len().max(1) as u32;

        if let Some(medium) = release.media.get(medium_index) {
            meta.disc_number = medium.position;
            meta.media = medium.format.clone();
            meta.release_track_count = medium.tracks.len();
            for (track, source) in meta.tracks.iter_mut().zip(&medium.tracks) {
                track.title = source.title.clone();
                track.artist = source.artist.clone();
                track.mb_artist = source.artist.clone();
                track.artist_sort = source.artist_sort.clone();
                track.artists = source.artists.clone();
                track.artist_ids = source.artist_ids.clone();
                track.track_id = source.track_id.clone();
                track.recording_id = source.recording_id.clone();
                if track.isrc.is_empty() {
                    track.isrc = source.isrc.clone();
                }
            }
        }
        meta
    }

    /// Index of the medium that matches the ripped disc: by disc ID, else by track count.
    pub fn matching_medium(disc: &StagedDisc, release: &Release) -> usize {
        release
            .media
            .iter()
            .position(|m| m.disc_ids.iter().any(|id| *id == disc.disc_id))
            .or_else(|| release.media.iter().position(|m| m.tracks.len() == disc.tracks.len()))
            .unwrap_or(0)
    }

    pub fn album_dir(&self, library: &str) -> PathBuf {
        let artist = if self.various {
            "Various Artists"
        } else {
            self.albumartist.as_str()
        };
        Path::new(library)
            .join(sanitize(artist, true))
            .join(sanitize(&self.album, true))
    }

    pub fn file_name(&self, track: &TrackMeta) -> String {
        let disc = if self.disc_total > 1 {
            format!("{}-", self.disc_number)
        } else {
            String::new()
        };
        let name = if self.various {
            format!("{disc}{:02}. {} - {}", track.number, track.artist, track.title)
        } else {
            format!("{disc}{:02}. {}", track.number, track.title)
        };
        format!("{}.flac", sanitize(&name, false))
    }
}

/// Make a path component Windows-safe, using the same lookalike characters as the
/// existing library ("∕" for "/", "꞉" for ":", "？" for "?").
pub fn sanitize(text: &str, is_folder: bool) -> String {
    let mut out: String = text
        .chars()
        .map(|c| match c {
            '/' => '\u{2215}',
            ':' => '\u{A789}',
            '?' => '\u{FF1F}',
            '<' | '>' | '"' | '|' | '*' | '\\' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect::<String>()
        .trim()
        .chars()
        .take(180)
        .collect();
    if is_folder {
        // Windows drops trailing dots from folder names.
        let kept = out.trim_end_matches('.').len();
        let dots = out.len() - kept;
        out.truncate(kept);
        out.push_str(&"\u{2024}".repeat(dots));
    }
    if out.is_empty() {
        out.push_str("Unknown");
    }
    out
}

fn image_mime(data: &[u8]) -> &'static str {
    if data.starts_with(&[0x89, b'P', b'N', b'G']) {
        "image/png"
    } else {
        "image/jpeg"
    }
}

fn write_tags(
    path: &Path,
    meta: &AlbumMeta,
    track: &TrackMeta,
    cover: Option<&(Vec<u8>, u32, u32)>,
    lyrics: Option<&str>,
) -> Result<(), String> {
    let mut tag = metaflac::Tag::read_from_path(path).map_err(|e| e.to_string())?;
    tag.remove_blocks(BlockType::VorbisComment);
    tag.remove_blocks(BlockType::Picture);

    let albumartist_from_mb = !meta.mb_albumartist.is_empty() && meta.albumartist == meta.mb_albumartist;
    let artist_from_mb = !track.mb_artist.is_empty() && track.artist == track.mb_artist;
    let year = |date: &str| date.chars().take(4).collect::<String>();
    let total_tracks = meta.tracks.len().to_string();
    let one = |s: &str| vec![s.to_string()];

    let mut tags: Vec<(&str, Vec<String>)> = vec![
        ("TITLE", one(&track.title)),
        ("ARTIST", one(&track.artist)),
        ("ALBUM", one(&meta.album)),
        ("ALBUMARTIST", one(&meta.albumartist)),
        ("TRACKNUMBER", one(&track.number.to_string())),
        ("TRACKTOTAL", one(&total_tracks)),
        ("TOTALTRACKS", one(&total_tracks)),
        ("DISCNUMBER", one(&meta.disc_number.to_string())),
        ("DISCTOTAL", one(&meta.disc_total.to_string())),
        ("TOTALDISCS", one(&meta.disc_total.to_string())),
        ("DATE", one(&meta.date)),
        ("ORIGINALDATE", one(&meta.original_date)),
        ("ORIGINALYEAR", one(&year(&meta.original_date))),
        ("LABEL", one(&meta.label)),
        ("CATALOGNUMBER", one(&meta.catno)),
        ("BARCODE", one(&meta.barcode)),
        ("MEDIA", one(&meta.media)),
        ("RELEASECOUNTRY", one(&meta.country)),
        ("RELEASESTATUS", one(&meta.status)),
        ("RELEASETYPE", meta.release_types.clone()),
        ("SCRIPT", one(&meta.script)),
        ("ISRC", one(&track.isrc)),
        ("MUSICBRAINZ_ALBUMID", one(&meta.release_id)),
        ("MUSICBRAINZ_RELEASEGROUPID", one(&meta.group_id)),
        ("MUSICBRAINZ_DISCID", one(&meta.disc_id)),
        ("MUSICBRAINZ_RELEASETRACKID", one(&track.track_id)),
        ("MUSICBRAINZ_TRACKID", one(&track.recording_id)),
        ("COMPILATION", one(if meta.various { "1" } else { "" })),
        ("LYRICS", one(lyrics.unwrap_or(""))),
    ];
    if albumartist_from_mb {
        tags.push(("ALBUMARTISTSORT", one(&meta.albumartist_sort)));
        tags.push(("MUSICBRAINZ_ALBUMARTISTID", meta.albumartist_ids.clone()));
    }
    if artist_from_mb {
        tags.push(("ARTISTSORT", one(&track.artist_sort)));
        tags.push(("ARTISTS", track.artists.clone()));
        tags.push(("MUSICBRAINZ_ARTISTID", track.artist_ids.clone()));
    }

    let comments = tag.vorbis_comments_mut();
    for (key, values) in tags {
        let values: Vec<String> = values.into_iter().filter(|v| !v.is_empty()).collect();
        if !values.is_empty() {
            comments.set(key, values);
        }
    }

    if let Some((data, width, height)) = cover {
        let mut picture = Picture::new();
        picture.picture_type = PictureType::CoverFront;
        picture.mime_type = image_mime(data).to_string();
        picture.width = *width;
        picture.height = *height;
        picture.depth = 24;
        picture.data = data.clone();
        tag.push_block(Block::Picture(picture));
    }
    tag.save().map_err(|e| e.to_string())
}

/// The whole import job: download the chosen cover, fetch lyrics, then tag the files and
/// move them into the library. Returns a one-line summary.
pub fn import_disc(
    http: &Http,
    library: &str,
    disc: &StagedDisc,
    meta: &AlbumMeta,
    cover: Option<Cover>,
    fetch_lyrics: bool,
    say: &mut dyn FnMut(&str),
) -> Result<String, String> {
    let cover_data = match cover {
        Some(cover) => {
            say("Downloading the cover");
            Some(match cover.data {
                Some(data) => data.as_ref().clone(),
                None => http
                    .bytes(&cover.full_url)
                    .map_err(|e| format!("cover download: {e}"))?,
            })
        }
        None => None,
    };
    let count = meta.tracks.len();
    let mut lyrics: Vec<Option<String>> = vec![None; count];
    if fetch_lyrics {
        for (i, track) in meta.tracks.iter().enumerate() {
            say(&format!("Fetching lyrics for track {} of {count}", i + 1));
            lyrics[i] = mb::find_lyrics(http, &track.artist, &track.title, &meta.album, track.seconds);
        }
    }
    let found = lyrics.iter().flatten().count();
    let dir = import(library, disc, meta, cover_data, &lyrics, say)?;
    let lyrics_note = if fetch_lyrics {
        format!(", lyrics for {found} of {count} tracks")
    } else {
        String::new()
    };
    Ok(format!("Imported to {}{lyrics_note}", dir.display()))
}

/// Tag the staged files and move them into the library. Returns the album folder.
/// `lyrics` has one entry per track. Nothing is overwritten: if any destination file
/// already exists the import is refused before anything is changed.
pub fn import(
    library: &str,
    disc: &StagedDisc,
    meta: &AlbumMeta,
    cover: Option<Vec<u8>>,
    lyrics: &[Option<String>],
    progress: &mut dyn FnMut(&str),
) -> Result<PathBuf, String> {
    if library.trim().is_empty() || !Path::new(library).is_dir() {
        return Err(format!("the library folder is not reachable: {library}"));
    }
    if meta.album.trim().is_empty() || meta.albumartist.trim().is_empty() {
        return Err("album and album artist must not be empty".into());
    }
    let dir = meta.album_dir(library);
    let targets: Vec<PathBuf> = meta.tracks.iter().map(|t| dir.join(meta.file_name(t))).collect();
    for (i, target) in targets.iter().enumerate() {
        if target.exists() {
            return Err(format!("already in the library: {}", target.display()));
        }
        if targets[..i].contains(target) {
            return Err(format!("two tracks would get the same file name: {}", target.display()));
        }
    }

    let cover = match cover {
        Some(data) => {
            let image = image::load_from_memory(&data).map_err(|e| format!("cover image: {e}"))?;
            Some((data, image.width(), image.height()))
        }
        None => None,
    };

    let staged = disc.dir();
    for (i, track) in meta.tracks.iter().enumerate() {
        progress(&format!("Tagging track {} of {}", i + 1, meta.tracks.len()));
        let text = lyrics.get(i).and_then(|l| l.as_deref());
        write_tags(&staged.join(&track.file), meta, track, cover.as_ref(), text)
            .map_err(|e| format!("tagging track {}: {e}", track.number))?;
    }

    fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    for (i, (track, target)) in meta.tracks.iter().zip(&targets).enumerate() {
        progress(&format!(
            "Copying track {} of {} to the library",
            i + 1,
            meta.tracks.len()
        ));
        let source = staged.join(&track.file);
        let size = fs::metadata(&source).map_err(|e| e.to_string())?.len();
        let copied = fs::copy(&source, target).map_err(|e| format!("copying to {}: {e}", target.display()))?;
        if copied != size {
            let _ = fs::remove_file(target);
            return Err(format!("incomplete copy of {}", target.display()));
        }
    }
    // Only remove the staged copy once every track is safely in the library.
    disc.delete()?;
    Ok(dir)
}
