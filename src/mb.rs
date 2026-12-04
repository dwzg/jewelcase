//! Web lookups: MusicBrainz (releases), Cover Art Archive / iTunes (covers), LRCLIB (lyrics).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha1::{Digest, Sha1};
use std::fs;
use std::io::Read;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const USER_AGENT: &str = concat!(
    "jewelcase/",
    env!("CARGO_PKG_VERSION"),
    " (https://github.com/dwzg/jewelcase)"
);
const MB: &str = "https://musicbrainz.org/ws/2";
pub const VARIOUS_ARTISTS_ID: &str = "89ad4ac3-39f7-470e-963a-56509c546377";

pub fn urlencode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn text(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or("").to_string()
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or(&[])
}

pub struct Http {
    agent: ureq::Agent,
    last_mb_call: Mutex<Instant>,
}

impl Http {
    pub fn new() -> Result<Http, String> {
        let tls = native_tls::TlsConnector::new().map_err(|e| e.to_string())?;
        let agent = ureq::AgentBuilder::new()
            .tls_connector(Arc::new(tls))
            .timeout(Duration::from_secs(60))
            .build();
        Ok(Http {
            agent,
            last_mb_call: Mutex::new(Instant::now() - Duration::from_secs(5)),
        })
    }

    /// GET with retries. `Ok(None)` means "not found".
    fn get(&self, url: &str) -> Result<Option<ureq::Response>, String> {
        let started = Instant::now();
        let result = self.get_inner(url);
        if std::env::var_os("JEWELCASE_TRACE").is_some() {
            eprintln!(
                "{:>6} ms  {}  {}",
                started.elapsed().as_millis(),
                result
                    .as_ref()
                    .map(|r| r.is_some())
                    .map_err(|e| e.clone())
                    .map_or_else(|e| e, |found| if found { "ok".into() } else { "not found".into() }),
                url
            );
        }
        result
    }

    fn get_inner(&self, url: &str) -> Result<Option<ureq::Response>, String> {
        let mut last_error = String::new();
        // MusicBrainz answers "503 busy" fairly often when its servers are loaded; it
        // usually works a few seconds later, so those get more and longer retries.
        let mut attempts = 3;
        let mut attempt = 0;
        while attempt < attempts {
            if url.starts_with(MB) {
                // MusicBrainz allows one request per second.
                let mut last = self.last_mb_call.lock().unwrap();
                let wait = Duration::from_millis(1100).saturating_sub(last.elapsed());
                std::thread::sleep(wait);
                *last = Instant::now();
            }
            match self.agent.get(url).set("User-Agent", USER_AGENT).call() {
                Ok(response) => return Ok(Some(response)),
                Err(ureq::Error::Status(404, _)) => return Ok(None),
                Err(ureq::Error::Status(code, _)) => {
                    last_error = match code {
                        429 | 503 => format!("the server is busy right now (HTTP {code})"),
                        _ => format!("HTTP {code}"),
                    };
                    if code != 429 && code < 500 {
                        break;
                    }
                    if code == 429 || code == 503 {
                        attempts = 6;
                    }
                }
                Err(e) => last_error = e.to_string(),
            }
            attempt += 1;
            if attempt < attempts {
                std::thread::sleep(Duration::from_secs(2 * attempt));
            }
        }
        Err(format!("{last_error} ({})", url.split('?').next().unwrap_or(url)))
    }

    pub fn json(&self, url: &str) -> Result<Option<Value>, String> {
        match self.get(url)? {
            Some(response) => response.into_json().map(Some).map_err(|e| e.to_string()),
            None => Ok(None),
        }
    }

    /// GET through the disk cache: release details, cover lists and images are kept on
    /// disk so a restart does not download them again. `refresh` skips the cached copy
    /// and replaces it. `Ok(None)` means "not found" (which is never cached).
    fn cached(&self, url: &str, refresh: bool) -> Result<Option<Vec<u8>>, String> {
        let file = cache_file(url);
        if !refresh {
            if let Ok(data) = fs::read(&file) {
                return Ok(Some(data));
            }
        }
        let Some(response) = self.get(url)? else {
            return Ok(None);
        };
        let mut data = Vec::new();
        response
            .into_reader()
            .take(64 * 1024 * 1024)
            .read_to_end(&mut data)
            .map_err(|e| e.to_string())?;
        // Failing to store the copy only costs a download next time.
        if let Some(dir) = file.parent() {
            if fs::create_dir_all(dir).is_ok() {
                let _ = fs::write(&file, &data);
            }
        }
        Ok(Some(data))
    }

    pub fn json_cached(&self, url: &str, refresh: bool) -> Result<Option<Value>, String> {
        let Some(data) = self.cached(url, refresh)? else {
            return Ok(None);
        };
        match serde_json::from_slice(&data) {
            Ok(value) => Ok(Some(value)),
            // A damaged cached copy is fetched again once.
            Err(_) if !refresh => self.json_cached(url, true),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Download a file (cover images); cached, since the content behind these URLs
    /// does not change.
    pub fn bytes(&self, url: &str) -> Result<Vec<u8>, String> {
        self.cached(url, false)?.ok_or_else(|| format!("not found: {url}"))
    }
}

fn cache_dir() -> PathBuf {
    crate::settings::work_dir().join("cache")
}

fn cache_file(url: &str) -> PathBuf {
    let name: String = Sha1::digest(url.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    cache_dir().join(name)
}

/// Delete cached downloads that are older than a month.
pub fn prune_cache() {
    let limit = Duration::from_secs(30 * 24 * 3600);
    let Ok(entries) = fs::read_dir(cache_dir()) else { return };
    for entry in entries.flatten() {
        let age = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok());
        if age.is_some_and(|age| age > limit) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

// ---------------------------------------------------------------- release candidates

/// A release that might be the disc in the drive (summary only).
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Candidate {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub date: String,
    pub country: String,
    pub barcode: String,
    pub label: String,
    pub catno: String,
    /// e.g. "CD" or "2×CD + DVD"
    pub format: String,
    /// Matched by exact disc ID (as opposed to a fuzzy TOC match or a search).
    pub exact: bool,
}

fn artist_credit(credit: &Value) -> String {
    list(credit)
        .iter()
        .map(|c| text(c, "name") + &text(c, "joinphrase"))
        .collect()
}

fn artist_credit_sort(credit: &Value) -> String {
    list(credit)
        .iter()
        .map(|c| text(&c["artist"], "sort-name") + &text(c, "joinphrase"))
        .collect()
}

fn label_info(release: &Value) -> (String, String) {
    let info = list(&release["label-info"]);
    let label = info.iter().map(|l| text(&l["label"], "name")).find(|s| !s.is_empty());
    let catno = info.iter().map(|l| text(l, "catalog-number")).find(|s| !s.is_empty());
    (label.unwrap_or_default(), catno.unwrap_or_default())
}

fn format_summary(release: &Value) -> String {
    let mut groups: Vec<(String, usize)> = Vec::new();
    for medium in list(&release["media"]) {
        let format = medium["format"].as_str().unwrap_or("?").to_string();
        match groups.iter_mut().find(|(f, _)| *f == format) {
            Some(group) => group.1 += 1,
            None => groups.push((format, 1)),
        }
    }
    groups
        .iter()
        .map(|(f, n)| if *n > 1 { format!("{n}×{f}") } else { f.clone() })
        .collect::<Vec<_>>()
        .join(" + ")
}

fn candidate(release: &Value, disc_id: &str) -> Candidate {
    let (label, catno) = label_info(release);
    let exact = list(&release["media"])
        .iter()
        .any(|m| list(&m["discs"]).iter().any(|d| d["id"].as_str() == Some(disc_id)));
    Candidate {
        id: text(release, "id"),
        title: text(release, "title"),
        artist: artist_credit(&release["artist-credit"]),
        date: text(release, "date"),
        country: text(release, "country"),
        barcode: text(release, "barcode"),
        label,
        catno,
        format: format_summary(release),
        exact,
    }
}

/// Releases containing this disc: exact disc ID matches, or fuzzy TOC matches if the
/// disc ID is unknown to MusicBrainz. Best candidates first.
pub fn lookup_disc(http: &Http, disc_id: &str, toc: &str, barcode: &str) -> Result<Vec<Candidate>, String> {
    let url = format!("{MB}/discid/{disc_id}?fmt=json&inc=artist-credits+labels&toc={toc}");
    let Some(reply) = http.json(&url)? else {
        return Ok(Vec::new());
    };
    let mut found: Vec<Candidate> = list(&reply["releases"]).iter().map(|r| candidate(r, disc_id)).collect();
    let barcode = barcode.trim_start_matches('0');
    let same_barcode = |c: &Candidate| !barcode.is_empty() && c.barcode.trim_start_matches('0') == barcode;
    found.sort_by_key(|c| (!c.exact, !same_barcode(c), c.date.is_empty(), c.date.clone()));
    Ok(found)
}

/// Free-text release search, e.g. "artist album".
pub fn search_releases(http: &Http, query: &str) -> Result<Vec<Candidate>, String> {
    let url = format!("{MB}/release?fmt=json&limit=15&query={}", urlencode(query));
    let reply = http.json(&url)?.unwrap_or(Value::Null);
    Ok(list(&reply["releases"]).iter().map(|r| candidate(r, "")).collect())
}

/// Extract a release ID from a MusicBrainz URL or a bare ID.
pub fn release_id_from(input: &str) -> Option<String> {
    let is_id = |s: &str| {
        s.len() == 36
            && s.chars().enumerate().all(|(i, c)| match i {
                8 | 13 | 18 | 23 => c == '-',
                _ => c.is_ascii_hexdigit(),
            })
    };
    let input = input.trim();
    if is_id(input) {
        return Some(input.to_lowercase());
    }
    let (_, rest) = input.split_once("/release/")?;
    rest.get(..36).filter(|s| is_id(s)).map(str::to_lowercase)
}

// ---------------------------------------------------------------- full release

#[derive(Clone, Default)]
pub struct ReleaseTrack {
    pub title: String,
    pub artist: String,
    pub artist_sort: String,
    pub artists: Vec<String>,
    pub artist_ids: Vec<String>,
    pub track_id: String,
    pub recording_id: String,
    pub isrc: String,
}

#[derive(Clone, Default)]
pub struct Medium {
    pub position: u32,
    pub format: String,
    pub title: String,
    pub disc_ids: Vec<String>,
    pub tracks: Vec<ReleaseTrack>,
}

#[derive(Clone, Default)]
pub struct Release {
    pub id: String,
    pub title: String,
    pub artist: String,
    pub artist_sort: String,
    pub artist_ids: Vec<String>,
    pub date: String,
    pub original_date: String,
    pub country: String,
    pub barcode: String,
    pub status: String,
    pub script: String,
    pub label: String,
    pub catno: String,
    pub group_id: String,
    pub release_types: Vec<String>,
    pub media: Vec<Medium>,
}

impl Release {
    pub fn summary(&self) -> Candidate {
        let mut formats: Vec<String> = Vec::new();
        for medium in &self.media {
            formats.push(if medium.format.is_empty() {
                "?".into()
            } else {
                medium.format.clone()
            });
        }
        Candidate {
            id: self.id.clone(),
            title: self.title.clone(),
            artist: self.artist.clone(),
            date: self.date.clone(),
            country: self.country.clone(),
            barcode: self.barcode.clone(),
            label: self.label.clone(),
            catno: self.catno.clone(),
            format: formats.join(" + "),
            exact: false,
        }
    }
}

fn artist_ids(credit: &Value) -> Vec<String> {
    list(credit)
        .iter()
        .map(|c| text(&c["artist"], "id"))
        .filter(|s| !s.is_empty())
        .collect()
}

pub fn fetch_release(http: &Http, id: &str, refresh: bool) -> Result<Release, String> {
    let url = format!("{MB}/release/{id}?fmt=json&inc=artist-credits+recordings+labels+release-groups+isrcs+discids");
    let r = http
        .json_cached(&url, refresh)?
        .ok_or("release not found on MusicBrainz")?;
    let (label, catno) = label_info(&r);
    let group = &r["release-group"];
    let mut release_types: Vec<String> = Vec::new();
    if let Some(primary) = group["primary-type"].as_str() {
        release_types.push(primary.to_lowercase());
    }
    release_types.extend(
        list(&group["secondary-types"])
            .iter()
            .filter_map(|t| t.as_str())
            .map(str::to_lowercase),
    );

    let media = list(&r["media"])
        .iter()
        .map(|m| Medium {
            position: m["position"].as_u64().unwrap_or(1) as u32,
            format: text(m, "format"),
            title: text(m, "title"),
            disc_ids: list(&m["discs"]).iter().map(|d| text(d, "id")).collect(),
            tracks: list(&m["tracks"])
                .iter()
                .map(|t| {
                    let credit = if t["artist-credit"].is_array() {
                        &t["artist-credit"]
                    } else {
                        &t["recording"]["artist-credit"]
                    };
                    ReleaseTrack {
                        title: text(t, "title"),
                        artist: artist_credit(credit),
                        artist_sort: artist_credit_sort(credit),
                        artists: list(credit).iter().map(|c| text(c, "name")).collect(),
                        artist_ids: artist_ids(credit),
                        track_id: text(t, "id"),
                        recording_id: text(&t["recording"], "id"),
                        isrc: list(&t["recording"]["isrcs"])
                            .first()
                            .and_then(|i| i.as_str())
                            .unwrap_or("")
                            .to_string(),
                    }
                })
                .collect(),
        })
        .collect();

    Ok(Release {
        id: text(&r, "id"),
        title: text(&r, "title"),
        artist: artist_credit(&r["artist-credit"]),
        artist_sort: artist_credit_sort(&r["artist-credit"]),
        artist_ids: artist_ids(&r["artist-credit"]),
        date: text(&r, "date"),
        original_date: text(group, "first-release-date"),
        country: text(&r, "country"),
        barcode: text(&r, "barcode"),
        status: text(&r, "status").to_lowercase(),
        script: text(&r["text-representation"], "script"),
        label,
        catno,
        group_id: text(group, "id"),
        release_types,
        media,
    })
}

// ---------------------------------------------------------------- cover art

#[derive(Clone)]
pub struct Cover {
    pub label: String,
    /// Small preview image.
    pub thumb_url: String,
    /// Image that gets embedded.
    pub full_url: String,
    /// Image data for covers picked from a local file.
    pub data: Option<Arc<Vec<u8>>>,
}

fn https(url: &str) -> String {
    url.replacen("http://", "https://", 1)
}

fn caa_images(http: &Http, entity: &str, id: &str, size: &str, prefix: &str, refresh: bool) -> Vec<Cover> {
    let url = format!("https://coverartarchive.org/{entity}/{id}");
    let Ok(Some(reply)) = http.json_cached(&url, refresh) else {
        return Vec::new();
    };
    let mut covers: Vec<(bool, Cover)> = list(&reply["images"])
        .iter()
        .filter_map(|image| {
            let original = image["image"].as_str()?;
            let thumbs = &image["thumbnails"];
            let thumb = thumbs["250"].as_str().or(thumbs["small"].as_str()).unwrap_or(original);
            let full = match size {
                "original" => original,
                size => thumbs[size].as_str().or(thumbs["large"].as_str()).unwrap_or(original),
            };
            let types: Vec<&str> = list(&image["types"]).iter().filter_map(|t| t.as_str()).collect();
            let kind = if types.is_empty() {
                "Image".to_string()
            } else {
                types.join(", ")
            };
            let front = image["front"].as_bool().unwrap_or(false);
            Some((
                front,
                Cover {
                    label: format!("{prefix}{kind}"),
                    thumb_url: https(thumb),
                    full_url: https(full),
                    data: None,
                },
            ))
        })
        .collect();
    covers.sort_by_key(|(front, _)| !front);
    covers.into_iter().map(|(_, cover)| cover).collect()
}

/// All cover choices for a release: its own Cover Art Archive images (front first), the
/// release group's front cover, and iTunes store artwork.
pub fn find_covers(
    http: &Http,
    release_id: &str,
    group_id: &str,
    artist: &str,
    album: &str,
    size: &str,
    refresh: bool,
) -> Vec<Cover> {
    let mut covers = Vec::new();
    if !release_id.is_empty() {
        covers.extend(caa_images(http, "release", release_id, size, "", refresh));
    }
    if !group_id.is_empty() {
        for cover in caa_images(http, "release-group", group_id, size, "Other edition: ", refresh) {
            if !covers.iter().any(|c: &Cover| c.full_url == cover.full_url) && cover.label.contains("Front") {
                covers.push(cover);
            }
        }
    }
    let term = urlencode(&format!("{artist} {album}"));
    let url = format!("https://itunes.apple.com/search?entity=album&limit=4&term={term}");
    if let Ok(Some(reply)) = http.json_cached(&url, refresh) {
        let pixels = match size {
            "500" => "600",
            "1200" => "1200",
            _ => "3000",
        };
        // The store search is fuzzy; only keep results for this artist and album.
        let simple = |s: &str| {
            s.to_lowercase()
                .chars()
                .filter(|c| c.is_alphanumeric())
                .collect::<String>()
        };
        let (want_artist, want_album) = (simple(artist), simple(album));
        for result in list(&reply["results"]) {
            let same_artist = simple(&text(result, "artistName")) == want_artist;
            let same_album = !want_album.is_empty() && simple(&text(result, "collectionName")).starts_with(&want_album);
            if !(same_artist && same_album) {
                continue;
            }
            if let Some(art) = result["artworkUrl100"].as_str() {
                covers.push(Cover {
                    label: format!("iTunes: {}", text(result, "collectionName")),
                    thumb_url: art.replace("100x100bb", "300x300bb"),
                    full_url: art.replace("100x100bb", &format!("{pixels}x{pixels}bb")),
                    data: None,
                });
            }
        }
    }
    covers
}

// ---------------------------------------------------------------- lyrics

fn plain_lyrics(entry: &Value) -> Option<String> {
    entry["plainLyrics"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Plain-text lyrics from LRCLIB, if it has them.
pub fn find_lyrics(http: &Http, artist: &str, title: &str, album: &str, seconds: u32) -> Option<String> {
    let exact = format!(
        "https://lrclib.net/api/get?artist_name={}&track_name={}&album_name={}&duration={seconds}",
        urlencode(artist),
        urlencode(title),
        urlencode(album)
    );
    if let Ok(Some(entry)) = http.json(&exact) {
        if let Some(lyrics) = plain_lyrics(&entry) {
            return Some(lyrics);
        }
    }
    let search = format!(
        "https://lrclib.net/api/search?artist_name={}&track_name={}",
        urlencode(artist),
        urlencode(title)
    );
    let results = http.json(&search).ok()??;
    list(&results)
        .iter()
        .filter(|entry| {
            let duration = entry["duration"].as_f64().unwrap_or(0.0);
            (duration - seconds as f64).abs() <= 3.0
        })
        .find_map(plain_lyrics)
}
