//! The GUI: rip discs in the background, review and edit each one, import it.

use crate::library::{self, AlbumMeta};
use crate::mb::{self, Candidate, Cover, Http, Release};
use crate::naming::{self, Naming};
use crate::ripper;
use crate::settings::Settings;
use crate::staging::{self, StagedDisc};
use eframe::egui::{self, Color32, RichText};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const GOOD: Color32 = Color32::from_rgb(120, 200, 120);
const WARN: Color32 = Color32::from_rgb(230, 180, 80);
const BAD: Color32 = Color32::from_rgb(235, 110, 110);
const ACCENT: Color32 = Color32::from_rgb(90, 170, 255);
const PRIMARY_BUTTON: Color32 = Color32::from_rgb(0, 92, 148);
const COVER_TILE: f32 = 150.0;
const CJK_NUDGE: f32 = 0.16;

/// egui's built-in fonts only cover Latin text. Add Windows fonts as fallbacks so that
/// Japanese, Chinese and Korean titles and the lookalike characters used in file names
/// show up instead of empty boxes.
fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    let dir =
        std::path::PathBuf::from(std::env::var_os("WINDIR").unwrap_or_else(|| "C:\\Windows".into())).join("Fonts");
    // (candidate files, vertical nudge so the glyphs sit on the Latin baseline)
    let groups: [(&[&str], f32); 5] = [
        (&["segoeui.ttf"], 0.0),
        (&["seguisym.ttf"], 0.0),
        (&["YuGothM.ttc", "meiryo.ttc", "msgothic.ttc"], CJK_NUDGE),
        (&["msyh.ttc", "simsun.ttc"], CJK_NUDGE),
        (&["malgun.ttf"], 0.0),
    ];
    for (group, nudge) in groups {
        let found = group
            .iter()
            .find_map(|file| std::fs::read(dir.join(file)).ok().map(|data| (*file, data)));
        if let Some((name, data)) = found {
            fonts.font_data.insert(
                name.to_string(),
                Arc::new(egui::FontData::from_owned(data).tweak(egui::FontTweak {
                    y_offset_factor: nudge,
                    ..Default::default()
                })),
            );
            for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                fonts.families.entry(family).or_default().push(name.to_string());
            }
        }
    }
    ctx.set_fonts(fonts);
}

/// Results sent from worker threads to the GUI.
enum Msg {
    DiscPresent(bool),
    RipProgress(f32, String),
    RipFinished(Result<StagedDisc, String>),
    ReleaseLoaded {
        disc: String,
        release_id: String,
        result: Result<Release, String>,
    },
    CoversLoaded {
        disc: String,
        release_id: String,
        covers: Vec<Cover>,
    },
    Full {
        key: String,
        image: Option<egui::ColorImage>,
        size: Option<(u32, u32)>,
    },
    Thumb {
        key: String,
        image: Option<egui::ColorImage>,
    },
    SearchDone {
        disc: String,
        result: Result<Vec<Candidate>, String>,
    },
    ImportProgress {
        disc: String,
        text: String,
    },
    ImportDone {
        disc: String,
        result: Result<String, String>,
    },
}

/// Things the editor asks the app to do (collected while drawing).
enum Action {
    LoadRelease(String),
    /// Fetch the selected release again, ignoring the cached copy.
    Refresh,
    Find,
    SetMedium(usize),
    PickCoverFile,
    Import,
    Discard,
}

/// Running totals of an "Import all".
#[derive(Default)]
struct ImportAll {
    imported: usize,
    skipped: usize,
    failed: usize,
}

/// Editing state for one staged disc.
struct Editor {
    release_id: Option<String>,
    release: Option<Release>,
    medium: usize,
    loading: bool,
    error: Option<String>,
    meta: AlbumMeta,
    covers: Vec<Cover>,
    cover: Option<usize>,
    covers_loading: bool,
    /// Releases found by searching, in addition to the disc ID matches.
    extra: Vec<Candidate>,
    query: String,
    searching: bool,
    fetch_lyrics: bool,
    importing: Option<String>,
    confirm_discard: bool,
    /// Index of the cover shown enlarged, if any.
    preview: Option<usize>,
}

pub struct App {
    settings: Settings,
    settings_draft: Settings,
    show_settings: bool,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    http: Arc<Http>,
    /// Copy of the settings for the disc watcher thread.
    shared_settings: Arc<Mutex<Settings>>,
    busy: Arc<AtomicBool>,
    disc_present: bool,
    rip_progress: f32,
    rip_status: String,
    discs: Vec<StagedDisc>,
    selected: Option<String>,
    editors: HashMap<String, Editor>,
    textures: HashMap<String, egui::TextureHandle>,
    thumbs_requested: HashSet<String>,
    thumbs_failed: HashSet<String>,
    /// Pixel size of the full-size covers loaded for the enlarged preview.
    full_sizes: HashMap<String, (u32, u32)>,
    status: String,
    status_is_error: bool,
    /// Debug builds only: fixed scroll position for screenshots (see `apply_test_hooks`).
    test_scroll: Option<f32>,
    /// Discs still to be handled by a running "Import all".
    import_queue: Vec<String>,
    import_all: Option<ImportAll>,
    confirm_import_all: bool,
    /// Debug builds only: save a screenshot to this file at this time, then exit.
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    test_shot: Option<(String, std::time::Instant, bool)>,
}

fn worker_send(tx: &Sender<Msg>, ctx: &egui::Context, msg: Msg) {
    let _ = tx.send(msg);
    ctx.request_repaint();
}

fn decode_thumb(bytes: &[u8]) -> Option<egui::ColorImage> {
    let image = image::load_from_memory(bytes).ok()?.thumbnail(320, 320).to_rgba8();
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [image.width() as usize, image.height() as usize],
        image.as_raw(),
    ))
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, http: Http) -> App {
        cc.egui_ctx.set_zoom_factor(1.15);
        install_fonts(&cc.egui_ctx);
        let settings = Settings::load();
        let (tx, rx) = channel();
        let shared_settings = Arc::new(Mutex::new(settings.clone()));
        let http = Arc::new(http);
        let busy = Arc::new(AtomicBool::new(false));

        // Watch the drive for discs being inserted and removed. Automatic ripping starts
        // from here rather than from the window, so it also works while the window is
        // minimized and not being redrawn.
        {
            let (tx, ctx, http, shared, busy) = (
                tx.clone(),
                cc.egui_ctx.clone(),
                http.clone(),
                shared_settings.clone(),
                busy.clone(),
            );
            thread::spawn(move || {
                let mut last = None;
                loop {
                    // The drive is left alone while the ripper reads from it, but it is
                    // watched again as soon as the disc is ejected: the next disc is
                    // usually inserted while the previous one is still being encoded.
                    if !DRIVE_IN_USE.load(Ordering::Relaxed) {
                        let settings = shared.lock().unwrap().clone();
                        let present = ripper::audio_disc_present(&settings.drive_letter());
                        if !present {
                            DISC_HANDLED.store(false, Ordering::Relaxed);
                        }
                        if last != Some(present) {
                            last = Some(present);
                            worker_send(&tx, &ctx, Msg::DiscPresent(present));
                        }
                        // Start as soon as the previous disc is finished; a disc that was
                        // already ripped (or failed) is not ripped again by itself.
                        let fresh = present && !DISC_HANDLED.load(Ordering::Relaxed);
                        if fresh && settings.auto_rip && !busy.load(Ordering::Relaxed) {
                            spawn_rip(&tx, &ctx, &http, settings, &busy);
                        }
                    }
                    thread::sleep(Duration::from_millis(1500));
                }
            });
        }

        // Cached downloads older than a month are removed in the background.
        thread::spawn(mb::prune_cache);

        let mut app = App {
            show_settings: settings.library.trim().is_empty(),
            settings_draft: settings.clone(),
            settings,
            tx,
            rx,
            http,
            shared_settings,
            busy,
            disc_present: false,
            rip_progress: 0.0,
            rip_status: String::new(),
            discs: staging::list(),
            selected: None,
            editors: HashMap::new(),
            textures: HashMap::new(),
            thumbs_requested: HashSet::new(),
            thumbs_failed: HashSet::new(),
            full_sizes: HashMap::new(),
            status: String::new(),
            status_is_error: false,
            test_scroll: None,
            import_queue: Vec::new(),
            import_all: None,
            confirm_import_all: false,
            test_shot: None,
        };
        #[cfg(debug_assertions)]
        app.apply_test_hooks(&cc.egui_ctx);
        if app.selected.is_none() {
            if let Some(first) = app.discs.first().map(|d| d.id.clone()) {
                app.select(first, &cc.egui_ctx);
            }
        }
        app
    }

    /// Debug builds only: environment variables that start the window in a given state,
    /// so screenshots of every state can be taken without clicking through the GUI.
    #[cfg(debug_assertions)]
    fn apply_test_hooks(&mut self, ctx: &egui::Context) {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        if let Some(id) = var("JEWELCASE_TEST_SELECT") {
            self.select(id.clone(), ctx);
            if let Some(editor) = self.editors.get_mut(&id) {
                match var("JEWELCASE_TEST_EDITOR").as_deref() {
                    Some("importing") => editor.importing = Some("Fetching lyrics for track 7 of 15".into()),
                    Some("error") => {
                        editor.error = Some(
                            "Import failed: already in the library: \\\\nas\\music\\Artist\\Album\\01. Title.flac"
                                .into(),
                        )
                    }
                    Some("release_error") => {
                        editor.error = Some("Could not load the release: the server is busy right now (HTTP 503) (https://musicbrainz.org/ws/2/release/53aebdb8)".into())
                    }
                    Some("discard") => editor.confirm_discard = true,
                    Some("import_all") => self.confirm_import_all = true,
                    Some("preview") => editor.preview = Some(0),
                    _ => {}
                }
            }
        }
        self.show_settings = var("JEWELCASE_TEST_SETTINGS").is_some();
        if let Some(text) = var("JEWELCASE_TEST_BUSY") {
            self.busy.store(true, Ordering::Relaxed);
            self.rip_progress = 0.42;
            self.rip_status = text;
        }
        if let Some(text) = var("JEWELCASE_TEST_STATUS") {
            self.set_status(text, false);
        }
        if let Some(text) = var("JEWELCASE_TEST_ERROR") {
            self.set_status(text, true);
        }
        self.test_scroll = var("JEWELCASE_TEST_SCROLL").and_then(|v| v.parse().ok());
        if var("JEWELCASE_TEST_IMPORT_ALL").is_some() {
            self.start_import_all(ctx);
        }
        if let Some(path) = var("JEWELCASE_TEST_SHOT") {
            let seconds: f32 = var("JEWELCASE_TEST_SHOT_AFTER")
                .and_then(|v| v.parse().ok())
                .unwrap_or(8.0);
            self.test_shot = Some((
                path,
                std::time::Instant::now() + Duration::from_secs_f32(seconds),
                false,
            ));
        }
    }

    /// Debug builds only: take the screenshot requested by JEWELCASE_TEST_SHOT and exit.
    #[cfg(debug_assertions)]
    fn run_test_shot(&mut self, ctx: &egui::Context) {
        let Some((path, at, requested)) = &mut self.test_shot else {
            return;
        };
        let shot = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(image) = shot {
            let _ = image::save_buffer(
                &*path,
                image.as_raw(),
                image.width() as u32,
                image.height() as u32,
                image::ColorType::Rgba8,
            );
            std::process::exit(0);
        }
        if !*requested && std::time::Instant::now() >= *at {
            *requested = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(Default::default()));
        }
        ctx.request_repaint_after(Duration::from_millis(100));
    }

    fn set_status(&mut self, text: impl Into<String>, is_error: bool) {
        self.status = text.into();
        self.status_is_error = is_error;
    }

    // ------------------------------------------------------------ background work

    fn start_rip(&mut self, ctx: &egui::Context) {
        self.rip_progress = 0.0;
        self.rip_status = "Starting".into();
        spawn_rip(&self.tx, ctx, &self.http, self.settings.clone(), &self.busy);
    }

    /// Push the current settings to the disc watcher and save them.
    fn store_settings(&mut self) -> Result<(), String> {
        *self.shared_settings.lock().unwrap() = self.settings.clone();
        self.settings.save()
    }
}

/// True while the ripper is reading the disc; the drive watcher keeps its hands off then.
static DRIVE_IN_USE: AtomicBool = AtomicBool::new(false);
/// True once the disc currently in the drive has been ripped (or the attempt failed), so
/// automatic ripping does not start on it again. Cleared when the disc is removed.
static DISC_HANDLED: AtomicBool = AtomicBool::new(false);

/// Rip the disc in the drive and stage it, in a background thread. Does nothing if a
/// rip is already running.
fn spawn_rip(tx: &Sender<Msg>, ctx: &egui::Context, http: &Arc<Http>, settings: Settings, busy: &Arc<AtomicBool>) {
    if busy.swap(true, Ordering::Relaxed) {
        return;
    }
    DISC_HANDLED.store(true, Ordering::Relaxed);
    DRIVE_IN_USE.store(true, Ordering::Relaxed);
    let (tx, ctx, http, busy) = (tx.clone(), ctx.clone(), http.clone(), busy.clone());
    worker_send(&tx, &ctx, Msg::RipProgress(0.0, "Starting".into()));
    {
        thread::spawn(move || {
            let result = (|| {
                let cuetools = ripper::find_cuetools(&settings.cuetools_dir)?;
                let drive = settings.drive_letter();
                let rip = ripper::rip(
                    &cuetools,
                    &drive,
                    &settings.rip_mode,
                    &staging::new_rip_dir(),
                    &mut |f, s| {
                        worker_send(&tx, &ctx, Msg::RipProgress(f, format!("Ripping: {s}")));
                    },
                )?;
                if settings.eject {
                    ripper::eject(&drive);
                }
                // Reading is done; encoding does not need the drive.
                DRIVE_IN_USE.store(false, Ordering::Relaxed);
                staging::stage_rip(&http, &cuetools, &rip, false, settings.flac_level, &mut |f, s| {
                    worker_send(&tx, &ctx, Msg::RipProgress(f, s.to_string()));
                })
            })();
            DRIVE_IN_USE.store(false, Ordering::Relaxed);
            busy.store(false, Ordering::Relaxed);
            worker_send(&tx, &ctx, Msg::RipFinished(result));
        });
    }
}

impl App {
    /// Load a release and its covers; `refresh` fetches them anew instead of using
    /// the copies cached on disk.
    fn load_release(&mut self, disc: &str, release_id: String, refresh: bool, ctx: &egui::Context) {
        let Some(editor) = self.editors.get_mut(disc) else {
            return;
        };
        editor.release_id = Some(release_id.clone());
        editor.loading = true;
        editor.error = None;
        let (tx, ctx, http, disc) = (self.tx.clone(), ctx.clone(), self.http.clone(), disc.to_string());
        let size = self.settings.cover_size.clone();
        thread::spawn(move || {
            let result = mb::fetch_release(&http, &release_id, refresh);
            let found = result
                .as_ref()
                .ok()
                .map(|r| (r.group_id.clone(), r.artist.clone(), r.title.clone()));
            worker_send(
                &tx,
                &ctx,
                Msg::ReleaseLoaded {
                    disc: disc.clone(),
                    release_id: release_id.clone(),
                    result,
                },
            );
            if let Some((group, artist, title)) = found {
                let covers = mb::find_covers(&http, &release_id, &group, &artist, &title, &size, refresh);
                worker_send(
                    &tx,
                    &ctx,
                    Msg::CoversLoaded {
                        disc,
                        release_id,
                        covers,
                    },
                );
            }
        });
    }

    /// Cover search for discs without a MusicBrainz release (store artwork only).
    fn load_covers_by_name(&mut self, disc: &StagedDisc, ctx: &egui::Context) {
        let (tx, ctx, http, id) = (self.tx.clone(), ctx.clone(), self.http.clone(), disc.id.clone());
        let (artist, album, size) = (
            disc.artist.clone(),
            disc.album.clone(),
            self.settings.cover_size.clone(),
        );
        thread::spawn(move || {
            let covers = mb::find_covers(&http, "", "", &artist, &album, &size, false);
            worker_send(
                &tx,
                &ctx,
                Msg::CoversLoaded {
                    disc: id,
                    release_id: String::new(),
                    covers,
                },
            );
        });
    }

    fn request_thumb(&mut self, cover: Cover, ctx: &egui::Context) {
        if !self.thumbs_requested.insert(cover.thumb_url.clone()) {
            return;
        }
        let (tx, ctx, http) = (self.tx.clone(), ctx.clone(), self.http.clone());
        thread::spawn(move || {
            let image = match &cover.data {
                Some(data) => decode_thumb(data),
                None => http.bytes(&cover.thumb_url).ok().and_then(|bytes| decode_thumb(&bytes)),
            };
            worker_send(
                &tx,
                &ctx,
                Msg::Thumb {
                    key: cover.thumb_url,
                    image,
                },
            );
        });
    }

    /// Load the image that would be embedded, for the enlarged preview.
    fn request_full(&mut self, cover: Cover, ctx: &egui::Context) {
        let key = full_key(&cover);
        if !self.thumbs_requested.insert(key.clone()) {
            return;
        }
        let (tx, ctx, http) = (self.tx.clone(), ctx.clone(), self.http.clone());
        thread::spawn(move || {
            let bytes = match &cover.data {
                Some(data) => Some(data.as_ref().clone()),
                None => http.bytes(&cover.full_url).ok(),
            };
            let decoded = bytes.and_then(|bytes| image::load_from_memory(&bytes).ok());
            let size = decoded.as_ref().map(|image| (image.width(), image.height()));
            // Very large scans are scaled down for display only.
            let image = decoded.map(|image| {
                let image = if image.width().max(image.height()) > 1600 {
                    image.thumbnail(1600, 1600)
                } else {
                    image
                };
                let rgba = image.to_rgba8();
                egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw())
            });
            worker_send(&tx, &ctx, Msg::Full { key, image, size });
        });
    }

    fn start_search(&mut self, disc: &str, query: String, ctx: &egui::Context) {
        if let Some(editor) = self.editors.get_mut(disc) {
            editor.searching = true;
            editor.error = None;
        }
        let (tx, ctx, http, disc) = (self.tx.clone(), ctx.clone(), self.http.clone(), disc.to_string());
        thread::spawn(move || {
            let result = mb::search_releases(&http, &query);
            worker_send(&tx, &ctx, Msg::SearchDone { disc, result });
        });
    }

    fn start_import(&mut self, disc: &StagedDisc, ctx: &egui::Context) {
        let Some(editor) = self.editors.get_mut(&disc.id) else {
            return;
        };
        editor.importing = Some("Starting".into());
        editor.error = None;
        let meta = editor.meta.clone();
        let cover = editor.cover.and_then(|i| editor.covers.get(i).cloned());
        let fetch_lyrics = editor.fetch_lyrics;
        let (tx, ctx, http, disc) = (self.tx.clone(), ctx.clone(), self.http.clone(), disc.clone());
        let library = self.settings.library.clone();
        let naming = self.settings.naming.clone();
        thread::spawn(move || {
            let id = disc.id.clone();
            let mut say = |text: &str| {
                worker_send(
                    &tx,
                    &ctx,
                    Msg::ImportProgress {
                        disc: id.clone(),
                        text: text.to_string(),
                    },
                );
            };
            let result = library::import_disc(&http, &library, &naming, &disc, &meta, cover, fetch_lyrics, &mut say);
            worker_send(
                &tx,
                &ctx,
                Msg::ImportDone {
                    disc: id.clone(),
                    result,
                },
            );
        });
    }

    // ------------------------------------------------------------ state changes

    fn select(&mut self, id: String, ctx: &egui::Context) {
        self.selected = Some(id.clone());
        self.ensure_editor(&id, ctx);
    }

    /// Create the editing state for a disc and start loading its release and covers,
    /// unless that has happened already.
    fn ensure_editor(&mut self, id: &str, ctx: &egui::Context) {
        if self.editors.contains_key(id) {
            return;
        }
        let Some(disc) = self.discs.iter().find(|d| d.id == id).cloned() else {
            return;
        };
        self.editors.insert(
            id.to_string(),
            Editor {
                release_id: None,
                release: None,
                medium: 0,
                loading: false,
                error: None,
                meta: AlbumMeta::from_disc(&disc),
                covers: Vec::new(),
                cover: None,
                covers_loading: true,
                extra: Vec::new(),
                query: String::new(),
                searching: false,
                fetch_lyrics: self.settings.fetch_lyrics,
                importing: None,
                confirm_discard: false,
                preview: None,
            },
        );
        // The release picked last time, otherwise the best disc ID match.
        let remembered = Some(disc.chosen_release.clone()).filter(|r| !r.is_empty());
        match remembered.or(disc.candidates.first().map(|best| best.id.clone())) {
            Some(release) => self.load_release(id, release, false, ctx),
            None => self.load_covers_by_name(&disc, ctx),
        }
    }

    /// "Import all": queue every staged disc. Each one is imported the way its editor
    /// shows it (the remembered or best-matching release and cover, plus any edits).
    fn start_import_all(&mut self, ctx: &egui::Context) {
        self.import_queue = self.discs.iter().map(|d| d.id.clone()).collect();
        self.import_all = Some(ImportAll::default());
        for id in self.import_queue.clone() {
            self.ensure_editor(&id, ctx);
        }
    }

    /// Work through the "Import all" queue, one disc at a time.
    fn pump_import_queue(&mut self, ctx: &egui::Context) {
        if self.import_all.is_none() || self.editors.values().any(|e| e.importing.is_some()) {
            return;
        }
        while let Some(id) = self.import_queue.first().cloned() {
            let disc = self.discs.iter().find(|d| d.id == id).cloned();
            let (Some(disc), Some(editor)) = (disc, self.editors.get(&id)) else {
                self.import_queue.remove(0);
                continue;
            };
            if editor.loading || editor.covers_loading {
                return; // still loading; try again on the next update
            }
            self.import_queue.remove(0);
            // Discs that need a decision are left for manual review.
            let needs_review = editor.release.is_none()
                || editor.meta.release_track_count != disc.tracks.len()
                || editor.error.is_some();
            if needs_review {
                if let Some(run) = &mut self.import_all {
                    run.skipped += 1;
                }
                continue;
            }
            self.start_import(&disc, ctx);
            return;
        }
        if let Some(run) = self.import_all.take() {
            let mut parts = vec![format!("Import all: {} imported", run.imported)];
            if run.skipped > 0 {
                parts.push(format!(
                    "{} left for review (no release, or track count differs)",
                    run.skipped
                ));
            }
            if run.failed > 0 {
                parts.push(format!("{} failed", run.failed));
            }
            self.set_status(parts.join(", "), run.failed > 0);
        }
    }

    fn remove_disc(&mut self, id: &str, ctx: &egui::Context) {
        self.discs.retain(|d| d.id != id);
        self.editors.remove(id);
        if self.selected.as_deref() == Some(id) {
            self.selected = None;
            if let Some(next) = self.discs.first().map(|d| d.id.clone()) {
                self.select(next, ctx);
            }
        }
    }

    fn handle(&mut self, msg: Msg, ctx: &egui::Context) {
        match msg {
            Msg::DiscPresent(present) => {
                self.disc_present = present;
            }
            Msg::RipProgress(fraction, status) => {
                self.rip_progress = fraction;
                self.rip_status = status;
            }
            Msg::RipFinished(Ok(disc)) => {
                self.set_status(format!("Ripped {} ({})", disc.name(), disc.verification), false);
                let id = disc.id.clone();
                self.discs.push(disc);
                if self.selected.is_none() {
                    self.select(id, ctx);
                }
            }
            Msg::RipFinished(Err(error)) => self.set_status(format!("Rip failed: {error}"), true),
            Msg::ReleaseLoaded {
                disc,
                release_id,
                result,
            } => {
                let Some(staged) = self.discs.iter_mut().find(|d| d.id == disc) else {
                    return;
                };
                let Some(editor) = self.editors.get_mut(&disc) else {
                    return;
                };
                if editor.release_id.as_deref() != Some(&release_id) {
                    return; // the user has picked another release in the meantime
                }
                editor.loading = false;
                match result {
                    Ok(release) => {
                        // Remember the choice for the next start.
                        if staged.chosen_release != release.id {
                            staged.chosen_release = release.id.clone();
                            staged.chosen_cover.clear();
                            let _ = staged.save();
                        }
                        let staged = &*staged;
                        editor.medium = AlbumMeta::matching_medium(staged, &release);
                        editor.meta = AlbumMeta::from_release(staged, &release, editor.medium);
                        let known = staged
                            .candidates
                            .iter()
                            .chain(&editor.extra)
                            .any(|c| c.id == release.id);
                        if !known {
                            editor.extra.push(release.summary());
                        }
                        editor.covers_loading = true;
                        editor.release = Some(release);
                    }
                    Err(error) => editor.error = Some(format!("Could not load the release: {error}")),
                }
            }
            Msg::CoversLoaded {
                disc,
                release_id,
                covers,
            } => {
                let remembered = self
                    .discs
                    .iter()
                    .find(|d| d.id == disc)
                    .map(|d| d.chosen_cover.clone())
                    .unwrap_or_default();
                let Some(editor) = self.editors.get_mut(&disc) else {
                    return;
                };
                if editor.release_id.clone().unwrap_or_default() != release_id {
                    return;
                }
                // Keep covers the user added from local files, and keep one selected.
                let selected_url = editor
                    .cover
                    .and_then(|i| editor.covers.get(i))
                    .map(|c| c.thumb_url.clone());
                let local: Vec<Cover> = editor.covers.drain(..).filter(|c| c.data.is_some()).collect();
                editor.covers = covers;
                editor.covers.extend(local);
                editor.cover = selected_url
                    .and_then(|url| {
                        editor
                            .covers
                            .iter()
                            .position(|c| c.data.is_some() && c.thumb_url == url)
                    })
                    .or(if editor.covers.is_empty() { None } else { Some(0) });
                // The cover picked last time wins over the default (the first one).
                if remembered == "none" {
                    editor.cover = None;
                } else if let Some(index) = editor.covers.iter().position(|c| c.full_url == remembered) {
                    editor.cover = Some(index);
                }
                editor.covers_loading = false;
                if editor.preview.is_some_and(|i| i >= editor.covers.len()) {
                    editor.preview = None;
                }
            }
            Msg::Full { key, image, size } => match (image, size) {
                (Some(image), Some(size)) => {
                    let texture = ctx.load_texture(key.clone(), image, egui::TextureOptions::LINEAR);
                    self.textures.insert(key.clone(), texture);
                    self.full_sizes.insert(key, size);
                }
                _ => {
                    self.thumbs_failed.insert(key);
                }
            },
            Msg::Thumb { key, image } => match image {
                Some(image) => {
                    let texture = ctx.load_texture(key.clone(), image, egui::TextureOptions::LINEAR);
                    self.textures.insert(key, texture);
                }
                None => {
                    self.thumbs_failed.insert(key);
                }
            },
            Msg::SearchDone { disc, result } => {
                let Some(staged) = self.discs.iter().find(|d| d.id == disc) else {
                    return;
                };
                let Some(editor) = self.editors.get_mut(&disc) else {
                    return;
                };
                editor.searching = false;
                match result {
                    Ok(found) if found.is_empty() => editor.error = Some("No releases found.".into()),
                    Ok(found) => {
                        for candidate in found {
                            let known = staged
                                .candidates
                                .iter()
                                .chain(&editor.extra)
                                .any(|c| c.id == candidate.id);
                            if !known {
                                editor.extra.push(candidate);
                            }
                        }
                    }
                    Err(error) => editor.error = Some(format!("Search failed: {error}")),
                }
            }
            Msg::ImportProgress { disc, text } => {
                if let Some(editor) = self.editors.get_mut(&disc) {
                    if editor.importing.is_some() {
                        editor.importing = Some(text);
                    }
                }
            }
            Msg::ImportDone { disc, result } => match result {
                Ok(message) => {
                    if let Some(run) = &mut self.import_all {
                        run.imported += 1;
                    }
                    self.set_status(message, false);
                    self.remove_disc(&disc, ctx);
                }
                Err(error) => {
                    if let Some(run) = &mut self.import_all {
                        run.failed += 1;
                    }
                    if let Some(editor) = self.editors.get_mut(&disc) {
                        editor.importing = None;
                        editor.error = Some(format!("Import failed: {error}"));
                    }
                    self.set_status(format!("Import failed: {error}"), true);
                }
            },
        }
    }

    fn apply(&mut self, disc: &StagedDisc, action: Action, ctx: &egui::Context) {
        match action {
            Action::LoadRelease(id) => self.load_release(&disc.id, id, false, ctx),
            Action::Refresh => {
                let current = self.editors.get(&disc.id).and_then(|e| e.release_id.clone());
                if let Some(id) = current {
                    self.load_release(&disc.id, id, true, ctx);
                }
            }
            Action::Find => {
                let Some(editor) = self.editors.get(&disc.id) else {
                    return;
                };
                let query = editor.query.trim().to_string();
                match mb::release_id_from(&query) {
                    Some(id) => self.load_release(&disc.id, id, false, ctx),
                    None => self.start_search(&disc.id, query, ctx),
                }
            }
            Action::SetMedium(index) => {
                if let Some(editor) = self.editors.get_mut(&disc.id) {
                    if let Some(release) = &editor.release {
                        editor.medium = index;
                        editor.meta = AlbumMeta::from_release(disc, release, index);
                    }
                }
            }
            Action::PickCoverFile => {
                let picked = rfd::FileDialog::new()
                    .add_filter("Images", &["jpg", "jpeg", "png"])
                    .pick_file();
                let Some(path) = picked else { return };
                match std::fs::read(&path) {
                    Ok(data) if decode_thumb(&data).is_some() => {
                        if let Some(editor) = self.editors.get_mut(&disc.id) {
                            let key = format!("file:{}", path.display());
                            editor.covers.retain(|c| c.thumb_url != key);
                            self.textures.remove(&key);
                            self.thumbs_requested.remove(&key);
                            editor.covers.push(Cover {
                                label: path
                                    .file_name()
                                    .map(|n| n.to_string_lossy().to_string())
                                    .unwrap_or_default(),
                                thumb_url: key.clone(),
                                full_url: key,
                                data: Some(Arc::new(data)),
                            });
                            editor.cover = Some(editor.covers.len() - 1);
                        }
                    }
                    _ => self.set_status(format!("Not a usable image: {}", path.display()), true),
                }
            }
            Action::Import => self.start_import(disc, ctx),
            Action::Discard => match disc.delete() {
                Ok(()) => {
                    self.set_status(format!("Discarded {}", disc.name()), false);
                    self.remove_disc(&disc.id, ctx);
                }
                Err(error) => self.set_status(format!("Could not delete the rip: {error}"), true),
            },
        }
    }

    // ------------------------------------------------------------ panels

    fn top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("top").show(ctx, |ui| {
            ui.add_space(6.0);
            let busy = self.busy.load(Ordering::Relaxed);
            ui.horizontal(|ui| {
                ui.heading("Jewelcase");
                ui.separator();
                let drive = self.settings.drive_letter();
                if busy {
                    ui.label(format!("Working on the disc in {drive}"));
                } else if self.disc_present {
                    ui.label(RichText::new(format!("Audio CD in {drive}")).color(GOOD));
                } else {
                    ui.label(format!("No audio CD in {drive}"));
                }
                if ui
                    .add_enabled(!busy && self.disc_present, egui::Button::new("Rip disc"))
                    .clicked()
                {
                    self.start_rip(ctx);
                }
                if ui
                    .checkbox(&mut self.settings.auto_rip, "Rip automatically when a disc is inserted")
                    .changed()
                {
                    let _ = self.store_settings();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Settings").clicked() {
                        self.settings_draft = self.settings.clone();
                        self.show_settings = true;
                    }
                });
            });
            if busy {
                ui.add(egui::ProgressBar::new(self.rip_progress).text(self.rip_status.clone()));
            }
            ui.add_space(6.0);
        });

        egui::TopBottomPanel::bottom("status").show(ctx, |ui| {
            ui.add_space(3.0);
            let color = if self.status_is_error {
                BAD
            } else {
                ui.visuals().text_color()
            };
            ui.label(RichText::new(&self.status).color(color));
            ui.add_space(3.0);
        });
    }

    fn disc_list(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("discs").default_width(240.0).show(ctx, |ui| {
            ui.add_space(6.0);
            ui.strong(format!("Ripped discs ({})", self.discs.len()));
            ui.label(RichText::new("waiting to be imported").weak().small());
            ui.add_space(4.0);
            if self.import_all.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!("Importing all, {} to go", self.import_queue.len() + 1));
                });
                if ui.button("Stop after this one").clicked() {
                    self.import_queue.clear();
                }
            } else if self.confirm_import_all {
                ui.label(format!("Import all {} discs as they are?", self.discs.len()));
                ui.horizontal(|ui| {
                    let yes = egui::Button::new(RichText::new("Import all").strong().color(Color32::WHITE))
                        .fill(PRIMARY_BUTTON);
                    if ui.add(yes).clicked() {
                        self.confirm_import_all = false;
                        self.start_import_all(ctx);
                    }
                    if ui.button("Cancel").clicked() {
                        self.confirm_import_all = false;
                    }
                });
            } else {
                let button = ui.add_enabled(self.discs.len() > 1, egui::Button::new("Import all")).on_hover_text(
                    "Imports every disc with its selected release and cover.\nDiscs without a MusicBrainz release, or whose track count differs, are left for review.",
                );
                if button.clicked() {
                    self.confirm_import_all = true;
                }
            }
            ui.separator();
            let mut clicked = None;
            egui::ScrollArea::vertical().show(ui, |ui| {
                for disc in &self.discs {
                    let selected = self.selected.as_deref() == Some(&disc.id);
                    if disc_entry(ui, disc, selected) {
                        clicked = Some(disc.id.clone());
                    }
                }
            });
            if let Some(id) = clicked {
                self.select(id, ctx);
            }
        });
    }

    fn settings_window(&mut self, ctx: &egui::Context) {
        if !self.show_settings {
            return;
        }
        let mut open = true;
        let mut save = false;
        let mut cancel = false;
        let window = egui::Window::new("Settings")
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .vscroll(true)
            .max_height(ctx.screen_rect().height() - 70.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0]);
        window.show(ctx, |ui| {
            let draft = &mut self.settings_draft;
            egui::Grid::new("settings")
                .num_columns(2)
                .spacing([12.0, 8.0])
                .show(ui, |ui| {
                    ui.label("CD drive");
                    ui.add(egui::TextEdit::singleline(&mut draft.drive).desired_width(60.0));
                    ui.end_row();

                    ui.label("Music library");
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut draft.library).desired_width(360.0));
                        if ui.button("Browse").clicked() {
                            if let Some(folder) = rfd::FileDialog::new().pick_folder() {
                                draft.library = folder.display().to_string();
                            }
                        }
                    });
                    ui.end_row();

                    ui.label("Rip mode");
                    egui::ComboBox::from_id_salt("rip_mode")
                        .selected_text(draft.rip_mode.clone())
                        .show_ui(ui, |ui| {
                            for (mode, hint) in [
                                ("burst", "burst (fast, single pass)"),
                                ("secure", "secure (reads everything twice)"),
                                ("paranoid", "paranoid (slowest, for damaged discs)"),
                            ] {
                                ui.selectable_value(&mut draft.rip_mode, mode.to_string(), hint);
                            }
                        });
                    ui.end_row();

                    ui.label("Embedded cover size");
                    egui::ComboBox::from_id_salt("cover_size")
                        .selected_text(draft.cover_size.clone())
                        .show_ui(ui, |ui| {
                            for (size, hint) in [
                                ("500", "500 px"),
                                ("1200", "1200 px"),
                                ("original", "original (can be very large)"),
                            ] {
                                ui.selectable_value(&mut draft.cover_size, size.to_string(), hint);
                            }
                        });
                    ui.end_row();

                    ui.label("FLAC compression");
                    let level_text = |level: u8| match level {
                        8 => "8 - highest standard level (recommended)".to_string(),
                        5 => "5 - faster, slightly larger files".to_string(),
                        11 => "11 - smallest files, non-standard (some players may refuse them)".to_string(),
                        other => other.to_string(),
                    };
                    egui::ComboBox::from_id_salt("flac_level")
                        .width(360.0)
                        .selected_text(level_text(draft.flac_level))
                        .show_ui(ui, |ui| {
                            for level in [8, 5, 11] {
                                ui.selectable_value(&mut draft.flac_level, level, level_text(level));
                            }
                        });
                    ui.end_row();

                    ui.label("After ripping");
                    ui.checkbox(&mut draft.eject, "Eject the disc");
                    ui.end_row();

                    ui.label("Lyrics");
                    ui.checkbox(&mut draft.fetch_lyrics, "Fetch lyrics by default");
                    ui.end_row();

                    ui.label("CUETools folder");
                    ui.add(
                        egui::TextEdit::singleline(&mut draft.cuetools_dir)
                            .hint_text("found automatically")
                            .desired_width(360.0),
                    );
                    ui.end_row();
                });
            ui.add_space(10.0);
            ui.separator();
            naming_settings_ui(ui, &mut draft.naming);
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let save_button = egui::Button::new(RichText::new("Save").strong().color(Color32::WHITE))
                    .fill(PRIMARY_BUTTON)
                    .min_size(egui::vec2(90.0, 26.0));
                if ui.add(save_button).clicked() {
                    save = true;
                }
                if ui
                    .add(egui::Button::new("Cancel").min_size(egui::vec2(90.0, 26.0)))
                    .clicked()
                {
                    cancel = true;
                }
            });
        });
        if cancel {
            open = false;
        }
        if save {
            self.settings = self.settings_draft.clone();
            match self.store_settings() {
                Ok(()) => self.set_status("Settings saved", false),
                Err(error) => self.set_status(format!("Could not save settings: {error}"), true),
            }
            self.show_settings = false;
        } else if !open {
            self.show_settings = false;
        }
    }

    fn central(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().show(ctx, |ui| {
            let disc = self
                .selected
                .as_ref()
                .and_then(|id| self.discs.iter().find(|d| d.id == *id))
                .cloned();
            let Some(disc) = disc else {
                ui.add_space(40.0);
                ui.vertical_centered(|ui| {
                    ui.heading("No ripped discs waiting");
                    ui.label("Insert a CD and click \"Rip disc\". Each ripped disc shows up here so you can");
                    ui.label("pick the release, adjust the tags and cover, and import it into the library.");
                });
                return;
            };
            let Some(mut editor) = self.editors.remove(&disc.id) else {
                return;
            };
            let mut actions = Vec::new();
            let mut wanted = Vec::new();
            let mut area = egui::ScrollArea::vertical().auto_shrink([false, false]);
            if let Some(offset) = self.test_scroll {
                area = area.vertical_scroll_offset(offset);
            }
            area.show(ui, |ui| {
                editor_ui(
                    ui,
                    &disc,
                    &mut editor,
                    &self.textures,
                    &self.thumbs_failed,
                    &self.settings.library,
                    &self.settings.naming,
                    &mut actions,
                    &mut wanted,
                );
            });
            let mut wanted_full = Vec::new();
            cover_preview(
                ctx,
                &mut editor,
                &self.textures,
                &self.full_sizes,
                &self.thumbs_failed,
                &mut wanted_full,
            );
            // Remember which cover is picked (covers from local files are not remembered).
            if !editor.covers_loading && !editor.loading {
                let picked = match editor.cover.and_then(|i| editor.covers.get(i)) {
                    None => Some("none".to_string()),
                    Some(cover) if cover.data.is_none() => Some(cover.full_url.clone()),
                    Some(_) => None,
                };
                if let Some(picked) = picked.filter(|p| *p != disc.chosen_cover) {
                    if let Some(staged) = self.discs.iter_mut().find(|d| d.id == disc.id) {
                        staged.chosen_cover = picked;
                        let _ = staged.save();
                    }
                }
            }
            self.editors.insert(disc.id.clone(), editor);
            for cover in wanted {
                self.request_thumb(cover, ctx);
            }
            for cover in wanted_full {
                self.request_full(cover, ctx);
            }
            for action in actions {
                self.apply(&disc, action, ctx);
            }
        });
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(msg) = self.rx.try_recv() {
            self.handle(msg, ctx);
        }
        #[cfg(debug_assertions)]
        self.run_test_shot(ctx);
        self.top_bar(ctx);
        self.disc_list(ctx);
        self.central(ctx);
        self.pump_import_queue(ctx);
        self.settings_window(ctx);
    }
}

// ---------------------------------------------------------------- editor

/// A single-line text field of a fixed width (grid cells would otherwise shrink it).
fn field(ui: &mut egui::Ui, text: &mut String, width: f32) {
    let height = ui.spacing().interact_size.y;
    ui.add_sized([width, height], egui::TextEdit::singleline(text));
}

/// The "File naming" part of the settings: preset, templates and a live example.
fn naming_settings_ui(ui: &mut egui::Ui, naming: &mut Naming) {
    ui.label(RichText::new("File naming").strong());
    ui.add_space(4.0);
    egui::Grid::new("naming")
        .num_columns(2)
        .spacing([12.0, 8.0])
        .show(ui, |ui| {
            ui.label("Scheme");
            egui::ComboBox::from_id_salt("naming_preset")
                .width(430.0)
                .selected_text(naming.preset_name().unwrap_or("Custom"))
                .show_ui(ui, |ui| {
                    for preset in naming::PRESETS {
                        let selected = naming.preset_name() == Some(preset.name);
                        if ui.selectable_label(selected, preset.name).clicked() {
                            naming.album = preset.album.to_string();
                            naming.compilation = preset.compilation.to_string();
                        }
                    }
                });
            ui.end_row();

            for (label, various) in [("Albums", false), ("Compilations", true)] {
                let template = if various {
                    &mut naming.compilation
                } else {
                    &mut naming.album
                };
                ui.label(label);
                ui.add(
                    egui::TextEdit::singleline(template)
                        .desired_width(520.0)
                        .font(egui::TextStyle::Monospace),
                );
                ui.end_row();

                let unknown = naming::unknown_placeholders(template);
                ui.label("");
                if unknown.is_empty() {
                    let example = library::AlbumMeta::example(various);
                    let path = naming.relative_path(&example, &example.tracks[0]);
                    ui.label(RichText::new(format!("e.g. {}", path.display())).weak());
                } else {
                    ui.label(RichText::new(format!("Unknown placeholder: {{{}}}", unknown.join("}, {"))).color(BAD));
                }
                ui.end_row();
            }

            ui.label("Characters");
            ui.checkbox(
                &mut naming.lookalikes,
                "Replace  ?  :  /  with the lookalikes  \u{FF1F}  \u{A789}  \u{2215}  (off: use _ instead)",
            );
            ui.end_row();
        });
    ui.collapsing("Placeholders and optional parts", |ui| {
        ui.label("Text in [square brackets] is only used when the placeholders inside have a value,");
        ui.label("e.g. [{disc}-] adds \"2-\" on multi-disc releases and nothing on single discs.");
        ui.add_space(4.0);
        egui::Grid::new("placeholders")
            .num_columns(4)
            .spacing([14.0, 3.0])
            .show(ui, |ui| {
                for pair in naming::PLACEHOLDERS.chunks(2) {
                    for (name, meaning) in pair {
                        ui.label(RichText::new(format!("{{{name}}}")).monospace());
                        ui.label(RichText::new(*meaning).weak());
                    }
                    ui.end_row();
                }
            });
    });
}

/// Two-line list entry (album, artist); long names are cut off with an ellipsis and
/// shown in full on hover. Returns true when clicked.
fn disc_entry(ui: &mut egui::Ui, disc: &StagedDisc, selected: bool) -> bool {
    let size = egui::vec2(ui.available_width(), 44.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let visuals = ui.visuals();
    if selected {
        ui.painter().rect_filled(rect, 4.0, visuals.selection.bg_fill);
    } else if response.hovered() {
        ui.painter()
            .rect_filled(rect, 4.0, visuals.widgets.hovered.weak_bg_fill);
    }
    let album = if disc.album.is_empty() {
        "Unknown album"
    } else {
        &disc.album
    };
    let artist = if disc.artist.is_empty() {
        "Unknown artist"
    } else {
        &disc.artist
    };
    let (album_text, artist_text) = if selected {
        (
            RichText::new(album).strong().color(Color32::WHITE),
            RichText::new(artist).small().color(Color32::from_gray(220)),
        )
    } else {
        (RichText::new(album).strong(), RichText::new(artist).small())
    };
    let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(egui::vec2(8.0, 4.0))));
    inner.spacing_mut().item_spacing.y = 1.0;
    inner.add(egui::Label::new(album_text).truncate().selectable(false));
    inner.add(egui::Label::new(artist_text).truncate().selectable(false));
    response.on_hover_text(disc.name()).clicked()
}

/// Texture key of the full-size version of a cover.
fn full_key(cover: &Cover) -> String {
    format!("full:{}", cover.full_url)
}

/// The enlarged view of one cover: the image that would be embedded, its size in
/// pixels, and buttons to step through the choices or pick this one.
fn cover_preview(
    ctx: &egui::Context,
    ed: &mut Editor,
    textures: &HashMap<String, egui::TextureHandle>,
    full_sizes: &HashMap<String, (u32, u32)>,
    failed: &HashSet<String>,
    wanted: &mut Vec<Cover>,
) {
    let Some(index) = ed.preview else { return };
    let Some(cover) = ed.covers.get(index) else {
        if !ed.covers_loading {
            ed.preview = None;
        }
        return;
    };
    let key = full_key(cover);
    let count = ed.covers.len();
    let screen = ctx.screen_rect().size();
    let room = egui::vec2((screen.x - 90.0).max(200.0), (screen.y - 200.0).max(200.0));

    let mut open = true;
    let mut show = None;
    let mut choose = false;
    egui::Window::new(format!("Cover {} of {count}", index + 1))
        .id(egui::Id::new("cover_preview"))
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            match textures.get(&key) {
                Some(texture) => {
                    let size = texture.size_vec2();
                    let scale = (room.x / size.x).min(room.y / size.y).min(1.0);
                    ui.add(egui::Image::new(texture).fit_to_exact_size(size * scale));
                }
                None => {
                    let side = room.x.min(room.y).min(420.0);
                    if failed.contains(&key) {
                        ui.add_sized([side, side], egui::Label::new("This image could not be loaded."));
                    } else {
                        wanted.push(cover.clone());
                        ui.add_sized([side, side], egui::Spinner::new());
                    }
                }
            }
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new(&cover.label).strong());
                if let Some((width, height)) = full_sizes.get(&key) {
                    ui.label(RichText::new(format!("{width} \u{00D7} {height} px")).weak());
                }
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.add_enabled(count > 1, egui::Button::new("Previous")).clicked() {
                    show = Some((index + count - 1) % count);
                }
                if ui.add_enabled(count > 1, egui::Button::new("Next")).clicked() {
                    show = Some((index + 1) % count);
                }
                ui.add_space(12.0);
                let selected = ed.cover == Some(index);
                let label = if selected {
                    "\u{2714} This cover is selected"
                } else {
                    "Use this cover"
                };
                let button =
                    egui::Button::new(RichText::new(label).strong().color(Color32::WHITE)).fill(PRIMARY_BUTTON);
                if ui.add_enabled(!selected, button).clicked() {
                    choose = true;
                }
                if ui.button("Close").clicked() {
                    show = Some(usize::MAX);
                }
            });
        });

    let (previous, next, escape) = ctx.input(|i| {
        (
            i.key_pressed(egui::Key::ArrowLeft),
            i.key_pressed(egui::Key::ArrowRight),
            i.key_pressed(egui::Key::Escape),
        )
    });
    if choose {
        ed.cover = Some(index);
    }
    match show {
        Some(usize::MAX) => ed.preview = None,
        Some(other) => ed.preview = Some(other),
        None if !open || escape => ed.preview = None,
        None if previous && count > 1 => ed.preview = Some((index + count - 1) % count),
        None if next && count > 1 => ed.preview = Some((index + 1) % count),
        None => {}
    }
}

fn cover_caption(ui: &mut egui::Ui, label: &str, selected: bool) {
    let caption = if selected {
        RichText::new(format!("✔ {label}")).small().strong().color(GOOD)
    } else {
        RichText::new(label).small()
    };
    ui.add(egui::Label::new(caption).truncate()).on_hover_text(label);
}

fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(14.0);
    ui.label(RichText::new(title).strong().size(15.0));
    ui.add_space(4.0);
}

/// What tells editions of the same album apart: date, country, format, label, numbers.
fn candidate_details(c: &Candidate) -> String {
    let mut details = Vec::new();
    for value in [&c.date, &c.country, &c.format, &c.label, &c.catno] {
        if !value.is_empty() {
            details.push(value.clone());
        }
    }
    if !c.barcode.is_empty() {
        details.push(format!("barcode {}", c.barcode));
    }
    details.join("  ·  ")
}

/// A fixed-size square showing a cover (or a placeholder text).
fn cover_tile(
    ui: &mut egui::Ui,
    texture: Option<&egui::TextureHandle>,
    placeholder: &str,
    selected: bool,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(COVER_TILE, COVER_TILE), egui::Sense::click());
    let visuals = ui.visuals();
    ui.painter().rect_filled(rect, 4.0, visuals.extreme_bg_color);
    match texture {
        Some(texture) => {
            let size = texture.size_vec2();
            let inner = COVER_TILE - 10.0;
            let scale = (inner / size.x).min(inner / size.y);
            let image_rect = egui::Rect::from_center_size(rect.center(), size * scale);
            egui::Image::new(texture).paint_at(ui, image_rect);
        }
        None => {
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                placeholder,
                egui::FontId::proportional(13.0),
                visuals.weak_text_color(),
            );
        }
    }
    let stroke = if selected {
        egui::Stroke::new(2.5_f32, ACCENT)
    } else if response.hovered() {
        egui::Stroke::new(1.0_f32, visuals.widgets.hovered.fg_stroke.color)
    } else {
        egui::Stroke::new(1.0_f32, visuals.widgets.noninteractive.bg_stroke.color)
    };
    ui.painter().rect_stroke(rect, 4.0, stroke, egui::StrokeKind::Inside);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn medium_text(medium: &mb::Medium) -> String {
    let format = if medium.format.is_empty() {
        "Disc"
    } else {
        &medium.format
    };
    let title = if medium.title.is_empty() {
        String::new()
    } else {
        format!(": {}", medium.title)
    };
    format!("{format} {}{title} ({} tracks)", medium.position, medium.tracks.len())
}

#[allow(clippy::too_many_arguments)]
fn editor_ui(
    ui: &mut egui::Ui,
    disc: &StagedDisc,
    ed: &mut Editor,
    textures: &HashMap<String, egui::TextureHandle>,
    thumbs_failed: &HashSet<String>,
    library: &str,
    naming: &Naming,
    actions: &mut Vec<Action>,
    wanted: &mut Vec<Cover>,
) {
    // Keep the content clear of the scroll bar on the right.
    ui.set_max_width(ui.available_width() - 16.0);
    // Everything except the import status is locked while an import is running.
    let importing = ed.importing.is_some();
    ui.add_enabled_ui(!importing, |ui| {
    ui.label(RichText::new(disc.name()).heading().strong());
    let verified = disc.verification.contains("all ");
    ui.label(RichText::new(format!("Rip check: {}", disc.verification)).color(if verified { GOOD } else { WARN }));

    // ---- release
    section(ui, "MusicBrainz release");
    if disc.candidates.is_empty() && ed.extra.is_empty() {
        ui.label("MusicBrainz does not know this disc by its disc ID. Search for the release below, or fill in the fields by hand.");
    }
    for candidate in disc.candidates.iter().chain(&ed.extra) {
        // Wraps onto further lines when the window is too narrow for the details.
        ui.horizontal_wrapped(|ui| {
            let selected = ed.release_id.as_deref() == Some(&candidate.id);
            let title = format!("{} - {}", candidate.artist, candidate.title);
            // Clicking the selected release again reloads it if loading it had failed.
            let loaded = ed.release.as_ref().is_some_and(|r| r.id == candidate.id);
            if ui.radio(selected, title).clicked() && !(selected && (loaded || ed.loading)) {
                actions.push(Action::LoadRelease(candidate.id.clone()));
            }
            ui.label(RichText::new(candidate_details(candidate)).weak());
            ui.hyperlink_to("open", format!("https://musicbrainz.org/release/{}", candidate.id))
                .on_hover_text("Open this release on musicbrainz.org");
        });
    }
    ui.horizontal(|ui| {
        let field = ui.add(
            egui::TextEdit::singleline(&mut ed.query)
                .hint_text("Search for \"artist album\", or paste a MusicBrainz release link")
                .desired_width(430.0),
        );
        let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if (ui.button("Find").clicked() || enter) && !ed.query.trim().is_empty() {
            actions.push(Action::Find);
        }
        if ed.release_id.is_some() && !ed.loading {
            let reload = ui.button("Reload").on_hover_text(
                "Release details and covers are kept on this computer after the first load.\nReload fetches the selected release from MusicBrainz again, e.g. after it was corrected there.",
            );
            if reload.clicked() {
                actions.push(Action::Refresh);
            }
        }
        if ed.searching || ed.loading {
            ui.spinner();
        }
    });
    if let Some(release) = &ed.release {
        if release.media.len() > 1 {
            ui.horizontal(|ui| {
                ui.label("This disc is");
                let mut medium = ed.medium.min(release.media.len() - 1);
                egui::ComboBox::from_id_salt("medium")
                    .width(300.0)
                    .selected_text(medium_text(&release.media[medium]))
                    .show_ui(ui, |ui| {
                        for (i, m) in release.media.iter().enumerate() {
                            ui.selectable_value(&mut medium, i, medium_text(m));
                        }
                    });
                if medium != ed.medium {
                    actions.push(Action::SetMedium(medium));
                }
            });
        }
    }
    if ed.meta.release_track_count != 0 && ed.meta.release_track_count != disc.tracks.len() {
        ui.label(
            RichText::new(format!(
                "Track count differs: the rip has {} tracks, MusicBrainz lists {} for this disc. Check the track titles.",
                disc.tracks.len(),
                ed.meta.release_track_count
            ))
            .color(WARN),
        );
    }
    if let Some(error) = ed.error.as_ref().filter(|e| !e.starts_with("Import failed")) {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(error).color(BAD));
            let failed_release = ed.release_id.clone().filter(|_| error.starts_with("Could not load the release"));
            if let Some(id) = failed_release {
                if ui.button("Try again").clicked() {
                    actions.push(Action::LoadRelease(id));
                }
            }
        });
    }

    // ---- album fields
    section(ui, "Album");
    let available = ui.available_width();
    egui::Grid::new("album_fields").num_columns(4).spacing([12.0, 6.0]).show(ui, |ui| {
        let narrow = 130.0;
        let wide = (available - narrow - 250.0).clamp(160.0, 460.0);
        ui.label("Album artist");
        field(ui, &mut ed.meta.albumartist, wide);
        ui.label("Date");
        field(ui, &mut ed.meta.date, narrow);
        ui.end_row();

        ui.label("Album");
        field(ui, &mut ed.meta.album, wide);
        ui.label("Original date");
        field(ui, &mut ed.meta.original_date, narrow);
        ui.end_row();

        ui.label("Label");
        field(ui, &mut ed.meta.label, wide);
        ui.label("Catalog no.");
        field(ui, &mut ed.meta.catno, narrow);
        ui.end_row();

        ui.label("Barcode");
        field(ui, &mut ed.meta.barcode, wide);
        ui.label("Disc");
        ui.horizontal(|ui| {
            ui.add(egui::DragValue::new(&mut ed.meta.disc_number).range(1..=99));
            ui.label("of");
            ui.add(egui::DragValue::new(&mut ed.meta.disc_total).range(1..=99));
        });
        ui.end_row();
    });
    ui.checkbox(&mut ed.meta.various, "Compilation (filed under \"Various Artists\", artist in the file name)");

    // ---- cover
    section(ui, "Cover");
    if ed.covers_loading {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label("Looking for covers");
        });
    }
    let mut choice = ed.cover;
    let mut enlarge = None;
    egui::ScrollArea::horizontal().id_salt("covers").show(ui, |ui| {
        ui.horizontal(|ui| {
            for (i, cover) in ed.covers.iter().enumerate() {
                ui.vertical(|ui| {
                    ui.set_width(COVER_TILE);
                    let selected = ed.cover == Some(i);
                    let texture = textures.get(&cover.thumb_url);
                    let failed = thumbs_failed.contains(&cover.thumb_url);
                    if texture.is_none() && !failed {
                        wanted.push(cover.clone());
                    }
                    let tile = cover_tile(ui, texture, if failed { "no preview" } else { "loading" }, selected);
                    if tile.clicked() {
                        choice = Some(i);
                    }
                    // Magnifier in the corner (or a double click) opens the large view.
                    let corner = egui::Rect::from_min_size(
                        tile.rect.right_top() + egui::vec2(-32.0, 6.0),
                        egui::vec2(26.0, 26.0),
                    );
                    // A child area, so the button floats over the tile without moving the caption.
                    let zoom = ui
                        .new_child(egui::UiBuilder::new().max_rect(corner))
                        .add_sized(corner.size(), egui::Button::new("\u{1F50D}"))
                        .on_hover_text("Show this cover larger");
                    if zoom.clicked() || tile.double_clicked() {
                        enlarge = Some(i);
                    }
                    cover_caption(ui, &cover.label, selected);
                });
            }
            ui.vertical(|ui| {
                ui.set_width(COVER_TILE);
                if cover_tile(ui, None, "No cover", ed.cover.is_none()).clicked() {
                    choice = None;
                }
                cover_caption(ui, "Leave the files without a cover", ed.cover.is_none());
            });
        });
        ui.add_space(10.0); // room for the horizontal scroll bar
    });
    ed.cover = choice;
    if enlarge.is_some() {
        ed.preview = enlarge;
    }
    if ui.button("Use an image file from this computer").clicked() {
        actions.push(Action::PickCoverFile);
    }

    // ---- tracks
    section(ui, "Tracks");
    if ui.button("Set every track artist to the album artist").clicked() {
        let artist = ed.meta.albumartist.clone();
        for track in &mut ed.meta.tracks {
            track.artist = artist.clone();
        }
    }
    ui.add_space(4.0);
    // Split the width left over after the number and length columns between title and artist.
    let flexible = (ui.available_width() - 130.0).clamp(260.0, 900.0);
    let (title_width, artist_width) = (flexible * 0.6, flexible * 0.4);
    egui::Grid::new("tracks").num_columns(4).striped(true).spacing([10.0, 4.0]).show(ui, |ui| {
        for header in ["#", "Title", "Artist", "Length"] {
            ui.label(RichText::new(header).weak());
        }
        ui.end_row();
        for track in &mut ed.meta.tracks {
            ui.label(format!("{:02}", track.number));
            let height = ui.spacing().interact_size.y;
            let hint = format!("Track {}", track.number);
            ui.add_sized([title_width, height], egui::TextEdit::singleline(&mut track.title).hint_text(hint));
            field(ui, &mut track.artist, artist_width);
            ui.label(format!("{}:{:02}", track.seconds / 60, track.seconds % 60));
            ui.end_row();
        }
    });

    });

    // ---- import
    section(ui, "Import");
    if let Some(first) = ed.meta.tracks.first() {
        let target = naming.target(library, &ed.meta, first);
        let folder = target.parent().map(|p| p.display().to_string()).unwrap_or_default();
        let file = target
            .file_name()
            .map(|f| f.to_string_lossy().to_string())
            .unwrap_or_default();
        ui.label(format!("Goes to: {folder}"));
        ui.label(RichText::new(format!("File names like: {file}")).weak());
    }
    ui.add_space(4.0);
    // An import error is shown right where the import was started.
    if let Some(error) = ed.error.as_ref().filter(|e| e.starts_with("Import failed")) {
        ui.label(RichText::new(error).color(BAD));
    }
    ui.add_enabled(
        !importing,
        egui::Checkbox::new(&mut ed.fetch_lyrics, "Fetch lyrics and add them to the tags"),
    );
    ui.add_space(6.0);
    ui.horizontal(|ui| match &ed.importing {
        Some(status) => {
            ui.spinner();
            ui.label(status);
        }
        None => {
            // Wait for the release and the cover choices, so nothing is imported half-loaded.
            let ready = !ed.loading && !ed.covers_loading && !library.trim().is_empty();
            let import = egui::Button::new(RichText::new("Import to library").strong().color(Color32::WHITE))
                .fill(PRIMARY_BUTTON)
                .min_size(egui::vec2(180.0, 32.0));
            let hint = if ed.loading || ed.covers_loading {
                "Still loading the release and its covers"
            } else {
                ""
            };
            if ui.add_enabled(ready, import).on_disabled_hover_text(hint).clicked() {
                actions.push(Action::Import);
            }
            // The destructive action sits apart from the main one.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ed.confirm_discard {
                    if ui.button("Keep it").clicked() {
                        ed.confirm_discard = false;
                    }
                    if ui.button(RichText::new("Really delete this rip").color(BAD)).clicked() {
                        actions.push(Action::Discard);
                    }
                } else if ui.button("Discard rip").clicked() {
                    ed.confirm_discard = true;
                }
            });
        }
    });
    if library.trim().is_empty() {
        ui.label(RichText::new("Set the music library folder in Settings first.").color(WARN));
    }
    ui.add_space(20.0);
}
