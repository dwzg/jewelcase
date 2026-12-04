//! Cue sheet parsing and MusicBrainz disc ID calculation.

use base64::Engine;
use sha1::{Digest, Sha1};
use std::path::Path;

pub const FRAMES_PER_SECOND: u64 = 75;
pub const SAMPLES_PER_FRAME: u64 = 588;

#[derive(Clone, Default, Debug)]
pub struct CueTrack {
    pub number: u32,
    pub title: String,
    pub artist: String,
    pub isrc: String,
    /// Start (INDEX 01) in CD frames from the beginning of the image.
    pub start: u64,
}

#[derive(Clone, Default, Debug)]
pub struct CueDisc {
    pub artist: String,
    pub album: String,
    pub date: String,
    pub barcode: String,
    pub tracks: Vec<CueTrack>,
}

/// Decode text that is UTF-8 (with or without BOM) or, failing that, Windows-1252-ish.
pub fn decode_text(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => bytes.iter().map(|&b| b as char).collect(),
    }
}

fn unquote(value: &str) -> String {
    let value = value.trim();
    value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(value)
        .to_string()
}

pub fn parse(path: &Path) -> Result<CueDisc, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("cannot read cue sheet: {e}"))?;
    let mut disc = CueDisc::default();
    let mut current: Option<CueTrack> = None;
    let mut current_is_audio = false;

    let finish = |track: Option<CueTrack>, audio: bool, disc: &mut CueDisc| {
        if let Some(track) = track {
            if audio {
                disc.tracks.push(track);
            }
        }
    };

    for line in decode_text(&bytes).lines() {
        let line = line.trim();
        let (key, value) = match line.split_once(char::is_whitespace) {
            Some((k, v)) => (k.to_uppercase(), v.trim()),
            None => continue,
        };
        match key.as_str() {
            "TRACK" => {
                finish(current.take(), current_is_audio, &mut disc);
                let mut parts = value.split_whitespace();
                let number = parts.next().and_then(|n| n.parse().ok()).unwrap_or(0);
                current_is_audio = parts.next().is_some_and(|k| k.eq_ignore_ascii_case("AUDIO"));
                current = Some(CueTrack {
                    number,
                    ..Default::default()
                });
            }
            "REM" if current.is_none() => {
                if let Some(rest) = value.strip_prefix("DATE") {
                    disc.date = unquote(rest).chars().take(4).collect();
                }
            }
            "CATALOG" if current.is_none() => disc.barcode = unquote(value),
            "TITLE" => match current.as_mut() {
                Some(track) => track.title = unquote(value),
                None => disc.album = unquote(value),
            },
            "PERFORMER" => match current.as_mut() {
                Some(track) => track.artist = unquote(value),
                None => disc.artist = unquote(value),
            },
            "ISRC" => {
                if let Some(track) = current.as_mut() {
                    track.isrc = unquote(value);
                }
            }
            "INDEX" => {
                if let Some(track) = current.as_mut() {
                    let mut parts = value.split_whitespace();
                    let index: u32 = parts.next().and_then(|n| n.parse().ok()).unwrap_or(99);
                    let stamp: Vec<u64> = parts
                        .next()
                        .unwrap_or("")
                        .split(':')
                        .filter_map(|n| n.parse().ok())
                        .collect();
                    if index == 1 && stamp.len() == 3 {
                        track.start = (stamp[0] * 60 + stamp[1]) * FRAMES_PER_SECOND + stamp[2];
                    }
                }
            }
            _ => {}
        }
    }
    finish(current.take(), current_is_audio, &mut disc);

    if disc.tracks.is_empty() {
        return Err("no audio tracks in cue sheet".into());
    }
    Ok(disc)
}

/// MusicBrainz disc ID and the TOC string for a fuzzy lookup.
/// `total_frames` is the length of the ripped audio in CD frames.
pub fn disc_id(disc: &CueDisc, total_frames: u64) -> (String, String) {
    let first = disc.tracks.first().map(|t| t.number).unwrap_or(1);
    let last = disc.tracks.last().map(|t| t.number).unwrap_or(1);
    let leadout = total_frames + 150;

    let mut offsets = [0u64; 100];
    for track in &disc.tracks {
        if (track.number as usize) < offsets.len() {
            offsets[track.number as usize] = track.start + 150;
        }
    }

    let mut text = format!("{first:02X}{last:02X}{leadout:08X}");
    for offset in &offsets[1..] {
        text.push_str(&format!("{offset:08X}"));
    }
    let digest = Sha1::digest(text.as_bytes());
    let id = base64::engine::general_purpose::STANDARD
        .encode(digest)
        .replace('+', ".")
        .replace('/', "_")
        .replace('=', "-");

    let mut toc = format!("{first}+{last}+{leadout}");
    for track in &disc.tracks {
        toc.push_str(&format!("+{}", track.start + 150));
    }
    (id, toc)
}
