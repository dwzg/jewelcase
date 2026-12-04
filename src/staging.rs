//! Ripped discs waiting to be tagged and imported.

use crate::mb::{self, Candidate, Http};
use crate::ripper::{self, RipOutput};
use crate::{cue, settings};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StagedTrack {
    pub number: u32,
    pub file: String,
    pub title: String,
    pub artist: String,
    pub isrc: String,
    pub seconds: u32,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StagedDisc {
    /// Folder name under the staging directory.
    pub id: String,
    pub artist: String,
    pub album: String,
    pub date: String,
    pub barcode: String,
    pub disc_id: String,
    pub verification: String,
    pub tracks: Vec<StagedTrack>,
    pub candidates: Vec<Candidate>,
    /// The release picked in the editor (MusicBrainz ID), remembered across restarts.
    pub chosen_release: String,
    /// The cover picked in the editor: its image URL, or "none".
    pub chosen_cover: String,
}

pub fn staging_dir() -> PathBuf {
    settings::work_dir().join("staging")
}

pub fn rips_dir() -> PathBuf {
    settings::work_dir().join("rips")
}

fn now_id() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
        .to_string()
}

/// Folder for the output of a new rip.
pub fn new_rip_dir() -> PathBuf {
    rips_dir().join(now_id())
}

impl StagedDisc {
    pub fn dir(&self) -> PathBuf {
        staging_dir().join(&self.id)
    }

    pub fn name(&self) -> String {
        let artist = if self.artist.is_empty() {
            "Unknown artist"
        } else {
            &self.artist
        };
        let album = if self.album.is_empty() {
            "Unknown album"
        } else {
            &self.album
        };
        format!("{artist} - {album}")
    }

    pub fn save(&self) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(self.dir().join("disc.json"), text).map_err(|e| e.to_string())
    }

    pub fn delete(&self) -> Result<(), String> {
        fs::remove_dir_all(self.dir()).map_err(|e| e.to_string())
    }
}

/// All staged discs, oldest first.
pub fn list() -> Vec<StagedDisc> {
    let mut discs: Vec<StagedDisc> = fs::read_dir(staging_dir())
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|e| fs::read_to_string(e.path().join("disc.json")).ok())
                .filter_map(|text| serde_json::from_str(&text).ok())
                .collect()
        })
        .unwrap_or_default();
    discs.sort_by(|a, b| a.id.cmp(&b.id));
    discs
}

fn safe_file_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if "<>:\"/\\|?*".contains(c) || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect::<String>()
        .trim_matches([' ', '.'])
        .to_string()
}

/// Turn a finished rip into a staged disc: look it up on MusicBrainz, encode the tracks
/// to FLAC and archive the rip log. Deletes the rip folder unless `keep_rip` is set.
pub fn stage_rip(
    http: &Http,
    cuetools: &Path,
    rip: &RipOutput,
    keep_rip: bool,
    flac_level: u8,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<StagedDisc, String> {
    let cue_disc = cue::parse(&rip.cue)?;
    let wav = ripper::wav_info(&rip.wav)?;
    let (disc_id, toc) = cue::disc_id(&cue_disc, wav.total_frames());

    progress(0.0, "Looking up the disc on MusicBrainz");
    // A failed lookup is not fatal: the release can still be chosen by hand later.
    let candidates = mb::lookup_disc(http, &disc_id, &toc, &cue_disc.barcode).unwrap_or_default();

    let mut disc = StagedDisc {
        id: now_id(),
        artist: cue_disc.artist.clone(),
        album: cue_disc.album.clone(),
        date: cue_disc.date.clone(),
        barcode: cue_disc.barcode.clone(),
        disc_id,
        verification: ripper::verification_summary(rip.log.as_deref()),
        tracks: Vec::new(),
        candidates,
        ..Default::default()
    };
    while disc.dir().exists() {
        disc.id.push('_');
    }

    let files = ripper::encode_tracks(
        cuetools,
        &rip.wav,
        &cue_disc,
        &disc.dir(),
        flac_level,
        &mut |done, total| {
            progress(
                done as f32 / total.max(1) as f32,
                &format!("Encoding track {} of {total}", (done + 1).min(total)),
            );
        },
    )
    .inspect_err(|_| {
        let _ = fs::remove_dir_all(disc.dir());
    })?;

    let total_frames = wav.total_frames();
    for (i, (track, file)) in cue_disc.tracks.iter().zip(files).enumerate() {
        let end = cue_disc.tracks.get(i + 1).map(|t| t.start).unwrap_or(total_frames);
        disc.tracks.push(StagedTrack {
            number: track.number,
            file,
            title: track.title.clone(),
            artist: track.artist.clone(),
            isrc: track.isrc.clone(),
            seconds: (end.saturating_sub(track.start) as f64 / cue::FRAMES_PER_SECOND as f64).round() as u32,
        });
    }
    disc.save()?;

    // Keep the rip log and cue sheet for reference.
    let logs = settings::work_dir().join("logs");
    if fs::create_dir_all(&logs).is_ok() {
        let base = safe_file_name(&format!("{} {}", disc.id, disc.name()));
        let _ = fs::copy(&rip.cue, logs.join(format!("{base}.cue")));
        if let Some(log) = &rip.log {
            let _ = fs::copy(log, logs.join(format!("{base}.log")));
        }
    }
    if !keep_rip {
        let _ = fs::remove_dir_all(&rip.dir);
    }
    Ok(disc)
}
