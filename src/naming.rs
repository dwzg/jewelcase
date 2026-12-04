//! File naming: templates that turn album and track metadata into a path below the
//! library folder.
//!
//! A template is a path with placeholders, e.g. `{albumartist}/{album}/{track}. {title}`.
//! Text in square brackets is optional: it is only used when every placeholder inside
//! has a value, so `[{disc}-]` adds "2-" on multi-disc releases and nothing otherwise.

use crate::library::{AlbumMeta, TrackMeta};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub struct Preset {
    pub name: &'static str,
    pub album: &'static str,
    pub compilation: &'static str,
}

/// The first preset is the default.
pub const PRESETS: &[Preset] = &[
    Preset {
        name: "Artist / Album / 01. Title",
        album: "{albumartist}/{album}/[{disc}-]{track}. {title}",
        compilation: "Various Artists/{album}/[{disc}-]{track}. {artist} - {title}",
    },
    Preset {
        name: "Artist / Album (Year) / 01 - Title",
        album: "{albumartist}/{album}[ ({year})]/[{disc}-]{track} - {title}",
        compilation: "Various Artists/{album}[ ({year})]/[{disc}-]{track} - {artist} - {title}",
    },
    Preset {
        name: "Artist / Year - Album / 01 Title",
        album: "{albumartist}/[{year} - ]{album}/[{disc}-]{track} {title}",
        compilation: "Various Artists/[{year} - ]{album}/[{disc}-]{track} {artist} - {title}",
    },
    Preset {
        name: "Artist / Album / CD1 / 01. Title (a folder per disc)",
        album: "{albumartist}/{album}/[CD{disc}/]{track}. {title}",
        compilation: "Various Artists/{album}/[CD{disc}/]{track}. {artist} - {title}",
    },
    Preset {
        name: "Artist - Album / 01 - Title (one folder level)",
        album: "{albumartist} - {album}/[{disc}-]{track} - {title}",
        compilation: "Various Artists - {album}/[{disc}-]{track} - {artist} - {title}",
    },
];

/// Placeholder names and what they stand for.
pub const PLACEHOLDERS: &[(&str, &str)] = &[
    ("albumartist", "album artist"),
    ("album", "album title"),
    ("artist", "track artist"),
    ("title", "track title"),
    ("track", "track number, two digits"),
    ("disc", "disc number, only on multi-disc releases"),
    ("discnumber", "disc number, always"),
    ("disctotal", "number of discs"),
    ("year", "release year"),
    ("originalyear", "year of the first release"),
    ("date", "release date"),
    ("label", "record label"),
    ("catno", "catalog number"),
    ("media", "medium, e.g. CD"),
];

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Naming {
    /// Template for normal albums.
    pub album: String,
    /// Template for compilations (various artists).
    pub compilation: String,
    /// Replace characters Windows forbids with lookalikes ("？" for "?") rather than "_".
    pub lookalikes: bool,
}

impl Default for Naming {
    fn default() -> Self {
        Naming {
            album: PRESETS[0].album.into(),
            compilation: PRESETS[0].compilation.into(),
            lookalikes: true,
        }
    }
}

fn year(date: &str) -> String {
    date.chars().take(4).collect()
}

/// Value of a placeholder; `None` if there is no placeholder of that name.
fn value(name: &str, meta: &AlbumMeta, track: &TrackMeta) -> Option<String> {
    Some(match name {
        "albumartist" => meta.albumartist.clone(),
        "album" => meta.album.clone(),
        "artist" => track.artist.clone(),
        "title" => track.title.clone(),
        "track" => format!("{:02}", track.number),
        "disc" if meta.disc_total > 1 => meta.disc_number.to_string(),
        "disc" => String::new(),
        "discnumber" => meta.disc_number.to_string(),
        "disctotal" => meta.disc_total.to_string(),
        "year" => year(&meta.date),
        "originalyear" => year(&meta.original_date),
        "date" => meta.date.clone(),
        "label" => meta.label.clone(),
        "catno" => meta.catno.clone(),
        "media" => meta.media.clone(),
        _ => return None,
    })
}

/// Names of all `{placeholders}` in a piece of template text.
fn placeholders(text: &str) -> Vec<&str> {
    let mut names = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        let Some(len) = rest[start..].find('}') else { break };
        names.push(&rest[start + 1..start + len]);
        rest = &rest[start + len + 1..];
    }
    names
}

/// Placeholders in the template that do not exist (typos).
pub fn unknown_placeholders(template: &str) -> Vec<String> {
    placeholders(template)
        .into_iter()
        .filter(|name| !PLACEHOLDERS.iter().any(|(known, _)| known == name))
        .map(str::to_string)
        .collect()
}

/// Keep or drop each `[optional part]`, depending on whether its placeholders have values.
fn resolve_optional(template: &str, has_value: &dyn Fn(&str) -> bool) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find('[') {
        out.push_str(&rest[..start]);
        let Some(len) = rest[start..].find(']') else {
            rest = &rest[start..];
            break;
        };
        let inner = &rest[start + 1..start + len];
        if placeholders(inner).into_iter().all(has_value) {
            out.push_str(inner);
        }
        rest = &rest[start + len + 1..];
    }
    out.push_str(rest);
    out
}

fn substitute(text: &str, lookup: &dyn Fn(&str) -> String) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let Some(len) = rest[start..].find('}') else { break };
        out.push_str(&lookup(&rest[start + 1..start + len]));
        rest = &rest[start + len + 1..];
    }
    out.push_str(rest);
    out
}

/// Make one path component (folder or file name) valid on Windows.
fn sanitize(text: &str, is_folder: bool, lookalikes: bool) -> String {
    let mut out: String = text
        .chars()
        .map(|c| match c {
            '/' if lookalikes => '\u{2215}',
            ':' if lookalikes => '\u{A789}',
            '?' if lookalikes => '\u{FF1F}',
            '/' | ':' | '?' | '<' | '>' | '"' | '|' | '*' | '\\' => '_',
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
        out.push_str(&(if lookalikes { "\u{2024}" } else { "_" }).repeat(dots));
    }
    if out.is_empty() {
        out.push_str("Unknown");
    }
    out
}

impl Naming {
    /// Path of a track's file below the library folder, e.g. `Artist\Album\01. Title.flac`.
    pub fn relative_path(&self, meta: &AlbumMeta, track: &TrackMeta) -> PathBuf {
        let template = if meta.various { &self.compilation } else { &self.album };
        let lookup = |name: &str| value(name, meta, track).unwrap_or_default();
        let resolved = resolve_optional(&template.replace('\\', "/"), &|name| !lookup(name).trim().is_empty());

        // Split into folders first, so a "/" inside a title cannot create a folder.
        let parts: Vec<&str> = resolved.split('/').filter(|p| !p.trim().is_empty()).collect();
        let mut path = PathBuf::new();
        for (i, part) in parts.iter().enumerate() {
            let is_folder = i + 1 < parts.len();
            let mut component = sanitize(&substitute(part, &lookup), is_folder, self.lookalikes);
            if !is_folder {
                component.push_str(".flac");
            }
            path.push(component);
        }
        if parts.is_empty() {
            path.push(format!("{:02}.flac", track.number));
        }
        path
    }

    pub fn target(&self, library: &str, meta: &AlbumMeta, track: &TrackMeta) -> PathBuf {
        Path::new(library).join(self.relative_path(meta, track))
    }

    /// Name of the preset these templates correspond to, if any.
    pub fn preset_name(&self) -> Option<&'static str> {
        PRESETS
            .iter()
            .find(|p| p.album == self.album && p.compilation == self.compilation)
            .map(|p| p.name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(naming: &Naming, meta: &AlbumMeta) -> String {
        naming.relative_path(meta, &meta.tracks[0]).display().to_string()
    }

    fn preset(index: usize) -> Naming {
        Naming {
            album: PRESETS[index].album.into(),
            compilation: PRESETS[index].compilation.into(),
            lookalikes: true,
        }
    }

    #[test]
    fn default_scheme_matches_the_existing_library() {
        let naming = Naming::default();
        let mut album = AlbumMeta::example(false);
        assert_eq!(
            path(&naming, &album),
            "Amon Amarth\\Twilight of the Thunder God\\2-03. Where Is Your God\u{FF1F}.flac"
        );
        album.disc_total = 1;
        album.disc_number = 1;
        assert_eq!(
            path(&naming, &album),
            "Amon Amarth\\Twilight of the Thunder God\\03. Where Is Your God\u{FF1F}.flac"
        );
        let compilation = AlbumMeta::example(true);
        assert_eq!(
            path(&naming, &compilation),
            "Various Artists\\Awesome Mix\u{A789} Vol. 1\\03. David Bowie - Moonage Daydream.flac"
        );
    }

    #[test]
    fn special_characters_never_create_folders() {
        let naming = Naming::default();
        let mut album = AlbumMeta::example(false);
        album.disc_total = 1;
        album.album = "Vol.".into();
        album.albumartist = "AC/DC".into();
        album.tracks[0].title = "12/21 <live> \"x\" *..".into();
        assert_eq!(
            path(&naming, &album),
            "AC\u{2215}DC\\Vol\u{2024}\\03. 12\u{2215}21 _live_ _x_ _...flac"
        );

        let plain = Naming {
            lookalikes: false,
            ..Naming::default()
        };
        assert_eq!(path(&plain, &album), "AC_DC\\Vol_\\03. 12_21 _live_ _x_ _...flac");
    }

    #[test]
    fn optional_parts_and_presets() {
        let mut album = AlbumMeta::example(false);
        assert_eq!(
            path(&preset(1), &album),
            "Amon Amarth\\Twilight of the Thunder God (2008)\\2-03 - Where Is Your God\u{FF1F}.flac"
        );
        assert_eq!(
            path(&preset(3), &album),
            "Amon Amarth\\Twilight of the Thunder God\\CD2\\03. Where Is Your God\u{FF1F}.flac"
        );
        album.date.clear();
        album.disc_total = 1;
        assert_eq!(
            path(&preset(1), &album),
            "Amon Amarth\\Twilight of the Thunder God\\03 - Where Is Your God\u{FF1F}.flac"
        );
        assert_eq!(
            path(&preset(3), &album),
            "Amon Amarth\\Twilight of the Thunder God\\03. Where Is Your God\u{FF1F}.flac"
        );
    }

    #[test]
    fn templates_cannot_leave_the_library() {
        let naming = Naming {
            album: "../..\\C:/{album}/{title}".into(),
            ..Naming::default()
        };
        let album = AlbumMeta::example(false);
        let relative = naming.relative_path(&album, &album.tracks[0]);
        assert!(relative.is_relative());
        assert!(relative
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_))));
    }

    #[test]
    fn typos_are_reported() {
        assert_eq!(unknown_placeholders("{albumartist}/{albun}/{title}"), vec!["albun"]);
        assert!(unknown_placeholders(PRESETS[0].album).is_empty());
    }
}
