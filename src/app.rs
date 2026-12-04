//! The GUI: rip discs in the background, review and edit each one, import it.

use crate::library::{self, AlbumMeta};
use crate::mb::{self, Candidate, Cover, Http, Release};
use crate::settings::Settings;
use crate::staging::{self, StagedDisc};
use crate::ripper;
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

/// Results sent from worker threads to the GUI.
enum Msg {
    DiscPresent(bool),
    RipProgress(f32, String),
    RipFinished(Result<StagedDisc, String>),
    ReleaseLoaded { disc: String, release_id: String, result: Result<Release, String> },
    CoversLoaded { disc: String, release_id: String, covers: Vec<Cover> },
    Thumb { key: String, image: Option<egui::ColorImage> },
    SearchDone { disc: String, result: Result<Vec<Candidate>, String> },
    ImportProgress { disc: String, text: String },
    ImportDone { disc: String, result: Result<String, String> },
}

/// Things the editor asks the app to do (collected while drawing).
enum Action {
    LoadRelease(String),
    Find,
    SetMedium(usize),
    PickCoverFile,
    Import,
    Discard,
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
}

pub struct App {
    settings: Settings,
    settings_draft: Settings,
    show_settings: bool,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    http: Arc<Http>,
    /// Drive letter shared with the disc watcher thread.
    drive: Arc<Mutex<String>>,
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
    status: String,
    status_is_error: bool,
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
        let settings = Settings::load();
        let (tx, rx) = channel();
        let drive = Arc::new(Mutex::new(settings.drive_letter()));
        let busy = Arc::new(AtomicBool::new(false));

        // Watch the drive for discs being inserted and removed.
        {
            let (tx, ctx, drive, busy) = (tx.clone(), cc.egui_ctx.clone(), drive.clone(), busy.clone());
            thread::spawn(move || {
                let mut last = None;
                loop {
                    if !busy.load(Ordering::Relaxed) {
                        let letter = drive.lock().unwrap().clone();
                        let present = ripper::audio_disc_present(&letter);
                        if last != Some(present) {
                            last = Some(present);
                            worker_send(&tx, &ctx, Msg::DiscPresent(present));
                        }
                    }
                    thread::sleep(Duration::from_millis(1500));
                }
            });
        }

        let mut app = App {
            show_settings: settings.library.trim().is_empty(),
            settings_draft: settings.clone(),
            settings,
            tx,
            rx,
            http: Arc::new(http),
            drive,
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
            status: String::new(),
            status_is_error: false,
        };
        if let Some(first) = app.discs.first().map(|d| d.id.clone()) {
            app.select(first, &cc.egui_ctx);
        }
        app
    }

    fn set_status(&mut self, text: impl Into<String>, is_error: bool) {
        self.status = text.into();
        self.status_is_error = is_error;
    }

    // ------------------------------------------------------------ background work

    fn start_rip(&mut self, ctx: &egui::Context) {
        if self.busy.swap(true, Ordering::Relaxed) {
            return;
        }
        self.rip_progress = 0.0;
        self.rip_status = "Starting".into();
        let (tx, ctx, http, settings, busy) =
            (self.tx.clone(), ctx.clone(), self.http.clone(), self.settings.clone(), self.busy.clone());
        thread::spawn(move || {
            let result = (|| {
                let cuetools = ripper::find_cuetools(&settings.cuetools_dir)?;
                let drive = settings.drive_letter();
                let rip = ripper::rip(&cuetools, &drive, &settings.rip_mode, &staging::new_rip_dir(), &mut |f, s| {
                    worker_send(&tx, &ctx, Msg::RipProgress(f, format!("Ripping: {s}")));
                })?;
                if settings.eject {
                    ripper::eject(&drive);
                }
                staging::stage_rip(&http, &cuetools, &rip, false, &mut |f, s| {
                    worker_send(&tx, &ctx, Msg::RipProgress(f, s.to_string()));
                })
            })();
            busy.store(false, Ordering::Relaxed);
            worker_send(&tx, &ctx, Msg::RipFinished(result));
        });
    }

    fn load_release(&mut self, disc: &str, release_id: String, ctx: &egui::Context) {
        let Some(editor) = self.editors.get_mut(disc) else { return };
        editor.release_id = Some(release_id.clone());
        editor.loading = true;
        editor.error = None;
        let (tx, ctx, http, disc) = (self.tx.clone(), ctx.clone(), self.http.clone(), disc.to_string());
        let size = self.settings.cover_size.clone();
        thread::spawn(move || {
            let result = mb::fetch_release(&http, &release_id);
            let found = result.as_ref().ok().map(|r| (r.group_id.clone(), r.artist.clone(), r.title.clone()));
            worker_send(&tx, &ctx, Msg::ReleaseLoaded { disc: disc.clone(), release_id: release_id.clone(), result });
            if let Some((group, artist, title)) = found {
                let covers = mb::find_covers(&http, &release_id, &group, &artist, &title, &size);
                worker_send(&tx, &ctx, Msg::CoversLoaded { disc, release_id, covers });
            }
        });
    }

    /// Cover search for discs without a MusicBrainz release (store artwork only).
    fn load_covers_by_name(&mut self, disc: &StagedDisc, ctx: &egui::Context) {
        let (tx, ctx, http, id) = (self.tx.clone(), ctx.clone(), self.http.clone(), disc.id.clone());
        let (artist, album, size) = (disc.artist.clone(), disc.album.clone(), self.settings.cover_size.clone());
        thread::spawn(move || {
            let covers = mb::find_covers(&http, "", "", &artist, &album, &size);
            worker_send(&tx, &ctx, Msg::CoversLoaded { disc: id, release_id: String::new(), covers });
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
            worker_send(&tx, &ctx, Msg::Thumb { key: cover.thumb_url, image });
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
        let Some(editor) = self.editors.get_mut(&disc.id) else { return };
        editor.importing = Some("Starting".into());
        editor.error = None;
        let meta = editor.meta.clone();
        let cover = editor.cover.and_then(|i| editor.covers.get(i).cloned());
        let fetch_lyrics = editor.fetch_lyrics;
        let (tx, ctx, http, disc) = (self.tx.clone(), ctx.clone(), self.http.clone(), disc.clone());
        let library = self.settings.library.clone();
        thread::spawn(move || {
            let id = disc.id.clone();
            let mut say = |text: &str| {
                worker_send(&tx, &ctx, Msg::ImportProgress { disc: id.clone(), text: text.to_string() });
            };
            let result = library::import_disc(&http, &library, &disc, &meta, cover, fetch_lyrics, &mut say);
            worker_send(&tx, &ctx, Msg::ImportDone { disc: id.clone(), result });
        });
    }

    // ------------------------------------------------------------ state changes

    fn select(&mut self, id: String, ctx: &egui::Context) {
        self.selected = Some(id.clone());
        if self.editors.contains_key(&id) {
            return;
        }
        let Some(disc) = self.discs.iter().find(|d| d.id == id).cloned() else { return };
        self.editors.insert(
            id.clone(),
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
            },
        );
        match disc.candidates.first() {
            Some(best) => self.load_release(&id, best.id.clone(), ctx),
            None => self.load_covers_by_name(&disc, ctx),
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
                let inserted = present && !self.disc_present;
                self.disc_present = present;
                if inserted && self.settings.auto_rip && !self.busy.load(Ordering::Relaxed) {
                    self.start_rip(ctx);
                }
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
            Msg::ReleaseLoaded { disc, release_id, result } => {
                let Some(staged) = self.discs.iter().find(|d| d.id == disc) else { return };
                let Some(editor) = self.editors.get_mut(&disc) else { return };
                if editor.release_id.as_deref() != Some(&release_id) {
                    return; // the user has picked another release in the meantime
                }
                editor.loading = false;
                match result {
                    Ok(release) => {
                        editor.medium = AlbumMeta::matching_medium(staged, &release);
                        editor.meta = AlbumMeta::from_release(staged, &release, editor.medium);
                        let known = staged.candidates.iter().chain(&editor.extra).any(|c| c.id == release.id);
                        if !known {
                            editor.extra.push(release.summary());
                        }
                        editor.covers_loading = true;
                        editor.release = Some(release);
                    }
                    Err(error) => editor.error = Some(format!("Could not load the release: {error}")),
                }
            }
            Msg::CoversLoaded { disc, release_id, covers } => {
                let Some(editor) = self.editors.get_mut(&disc) else { return };
                if editor.release_id.clone().unwrap_or_default() != release_id {
                    return;
                }
                // Keep covers the user added from local files, and keep one selected.
                let selected_url = editor.cover.and_then(|i| editor.covers.get(i)).map(|c| c.thumb_url.clone());
                let local: Vec<Cover> = editor.covers.drain(..).filter(|c| c.data.is_some()).collect();
                editor.covers = covers;
                editor.covers.extend(local);
                editor.cover = selected_url
                    .and_then(|url| editor.covers.iter().position(|c| c.data.is_some() && c.thumb_url == url))
                    .or(if editor.covers.is_empty() { None } else { Some(0) });
                editor.covers_loading = false;
            }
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
                let Some(staged) = self.discs.iter().find(|d| d.id == disc) else { return };
                let Some(editor) = self.editors.get_mut(&disc) else { return };
                editor.searching = false;
                match result {
                    Ok(found) if found.is_empty() => editor.error = Some("No releases found.".into()),
                    Ok(found) => {
                        for candidate in found {
                            let known = staged.candidates.iter().chain(&editor.extra).any(|c| c.id == candidate.id);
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
                    self.set_status(message, false);
                    self.remove_disc(&disc, ctx);
                }
                Err(error) => {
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
            Action::LoadRelease(id) => self.load_release(&disc.id, id, ctx),
            Action::Find => {
                let Some(editor) = self.editors.get(&disc.id) else { return };
                let query = editor.query.trim().to_string();
                match mb::release_id_from(&query) {
                    Some(id) => self.load_release(&disc.id, id, ctx),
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
                                label: path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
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
                ui.heading("cd-rip");
                ui.separator();
                let drive = self.settings.drive_letter();
                if busy {
                    ui.label(format!("Working on the disc in {drive}"));
                } else if self.disc_present {
                    ui.label(RichText::new(format!("Audio CD in {drive}")).color(GOOD));
                } else {
                    ui.label(format!("No audio CD in {drive}"));
                }
                if ui.add_enabled(!busy && self.disc_present, egui::Button::new("Rip disc")).clicked() {
                    self.start_rip(ctx);
                }
                if ui.checkbox(&mut self.settings.auto_rip, "Rip automatically when a disc is inserted").changed() {
                    let _ = self.settings.save();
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
            let color = if self.status_is_error { BAD } else { ui.visuals().text_color() };
            ui.label(RichText::new(&self.status).color(color));
            ui.add_space(3.0);
        });
    }

    fn disc_list(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("discs").default_width(240.0).show(ctx, |ui| {
            ui.add_space(6.0);
            ui.strong(format!("Ripped discs ({})", self.discs.len()));
            ui.label(RichText::new("waiting to be imported").weak().small());
            ui.separator();
            let mut clicked = None;
            egui::ScrollArea::vertical().show(ui, |ui| {
                for disc in &self.discs {
                    let selected = self.selected.as_deref() == Some(&disc.id);
                    if ui.selectable_label(selected, disc.name()).clicked() {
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
        egui::Window::new("Settings").open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
            let draft = &mut self.settings_draft;
            egui::Grid::new("settings").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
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
                egui::ComboBox::from_id_salt("rip_mode").selected_text(draft.rip_mode.clone()).show_ui(ui, |ui| {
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
                egui::ComboBox::from_id_salt("cover_size").selected_text(draft.cover_size.clone()).show_ui(ui, |ui| {
                    for (size, hint) in [("500", "500 px"), ("1200", "1200 px"), ("original", "original (can be very large)")] {
                        ui.selectable_value(&mut draft.cover_size, size.to_string(), hint);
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
                ui.add(egui::TextEdit::singleline(&mut draft.cuetools_dir).hint_text("found automatically").desired_width(360.0));
                ui.end_row();
            });
            ui.add_space(8.0);
            if ui.button("Save").clicked() {
                save = true;
            }
        });
        if save {
            self.settings = self.settings_draft.clone();
            *self.drive.lock().unwrap() = self.settings.drive_letter();
            match self.settings.save() {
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
            let disc = self.selected.as_ref().and_then(|id| self.discs.iter().find(|d| d.id == *id)).cloned();
            let Some(disc) = disc else {
                ui.add_space(40.0);
                ui.vertical_centered(|ui| {
                    ui.heading("No ripped discs waiting");
                    ui.label("Insert a CD and click \"Rip disc\". Each ripped disc shows up here so you can");
                    ui.label("pick the release, adjust the tags and cover, and import it into the library.");
                });
                return;
            };
            let Some(mut editor) = self.editors.remove(&disc.id) else { return };
            let mut actions = Vec::new();
            let mut wanted = Vec::new();
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                editor_ui(
                    ui,
                    &disc,
                    &mut editor,
                    &self.textures,
                    &self.thumbs_failed,
                    &self.settings.library,
                    &mut actions,
                    &mut wanted,
                );
            });
            self.editors.insert(disc.id.clone(), editor);
            for cover in wanted {
                self.request_thumb(cover, ctx);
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
        self.top_bar(ctx);
        self.disc_list(ctx);
        self.central(ctx);
        self.settings_window(ctx);
    }
}

// ---------------------------------------------------------------- editor

/// A single-line text field of a fixed width (grid cells would otherwise shrink it).
fn field(ui: &mut egui::Ui, text: &mut String, width: f32) {
    let height = ui.spacing().interact_size.y;
    ui.add_sized([width, height], egui::TextEdit::singleline(text));
}

fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(14.0);
    ui.label(RichText::new(title).strong().size(15.0));
    ui.add_space(4.0);
}

fn candidate_text(c: &Candidate) -> String {
    let mut parts = vec![format!("{} - {}", c.artist, c.title)];
    let mut details = Vec::new();
    for value in [&c.date, &c.country, &c.format, &c.label, &c.catno] {
        if !value.is_empty() {
            details.push(value.clone());
        }
    }
    if !c.barcode.is_empty() {
        details.push(format!("barcode {}", c.barcode));
    }
    if !details.is_empty() {
        parts.push(format!("[{}]", details.join(", ")));
    }
    parts.join("  ")
}

fn medium_text(medium: &mb::Medium) -> String {
    let format = if medium.format.is_empty() { "Disc" } else { &medium.format };
    let title = if medium.title.is_empty() { String::new() } else { format!(": {}", medium.title) };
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
    actions: &mut Vec<Action>,
    wanted: &mut Vec<Cover>,
) {
    if ed.importing.is_some() {
        ui.disable();
    }
    ui.heading(disc.name());
    let verified = disc.verification.contains("all ");
    ui.label(RichText::new(format!("Rip check: {}", disc.verification)).color(if verified { GOOD } else { WARN }));

    // ---- release
    section(ui, "MusicBrainz release");
    if disc.candidates.is_empty() && ed.extra.is_empty() {
        ui.label("MusicBrainz does not know this disc by its disc ID. Search for the release below, or fill in the fields by hand.");
    }
    for candidate in disc.candidates.iter().chain(&ed.extra) {
        ui.horizontal(|ui| {
            let selected = ed.release_id.as_deref() == Some(&candidate.id);
            if ui.radio(selected, candidate_text(candidate)).clicked() && !selected {
                actions.push(Action::LoadRelease(candidate.id.clone()));
            }
            ui.hyperlink_to("open", format!("https://musicbrainz.org/release/{}", candidate.id));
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
    if let Some(error) = &ed.error {
        ui.label(RichText::new(error).color(BAD));
    }

    // ---- album fields
    section(ui, "Album");
    egui::Grid::new("album_fields").num_columns(4).spacing([12.0, 6.0]).show(ui, |ui| {
        let wide = 340.0;
        let narrow = 130.0;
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
    egui::ScrollArea::horizontal().id_salt("covers").show(ui, |ui| {
        ui.horizontal(|ui| {
            for (i, cover) in ed.covers.iter().enumerate() {
                ui.vertical(|ui| {
                    ui.set_width(150.0);
                    let selected = ed.cover == Some(i);
                    let clicked = match textures.get(&cover.thumb_url) {
                        Some(texture) => {
                            let image = egui::Image::new(texture).fit_to_exact_size(egui::vec2(140.0, 140.0));
                            ui.add(egui::ImageButton::new(image).selected(selected)).clicked()
                        }
                        None => {
                            let failed = thumbs_failed.contains(&cover.thumb_url);
                            if !failed {
                                wanted.push(cover.clone());
                            }
                            let text = if failed { "no preview" } else { "loading" };
                            ui.add_sized([148.0, 148.0], egui::SelectableLabel::new(selected, text)).clicked()
                        }
                    };
                    if clicked {
                        choice = Some(i);
                    }
                    let caption = if selected {
                        RichText::new(format!("✔ {}", cover.label)).small().strong().color(GOOD)
                    } else {
                        RichText::new(&cover.label).small()
                    };
                    ui.add(egui::Label::new(caption).truncate());
                });
            }
            ui.vertical(|ui| {
                ui.set_width(150.0);
                if ui.add_sized([148.0, 70.0], egui::SelectableLabel::new(ed.cover.is_none(), "No cover")).clicked() {
                    choice = None;
                }
                if ui.add_sized([148.0, 70.0], egui::Button::new("Choose a file")).clicked() {
                    actions.push(Action::PickCoverFile);
                }
            });
        });
    });
    ed.cover = choice;

    // ---- tracks
    section(ui, "Tracks");
    if ui.button("Set every track artist to the album artist").clicked() {
        let artist = ed.meta.albumartist.clone();
        for track in &mut ed.meta.tracks {
            track.artist = artist.clone();
        }
    }
    ui.add_space(4.0);
    egui::Grid::new("tracks").num_columns(4).striped(true).spacing([10.0, 4.0]).show(ui, |ui| {
        for header in ["#", "Title", "Artist", "Length"] {
            ui.label(RichText::new(header).weak());
        }
        ui.end_row();
        for track in &mut ed.meta.tracks {
            ui.label(format!("{:02}", track.number));
            field(ui, &mut track.title, 400.0);
            field(ui, &mut track.artist, 260.0);
            ui.label(format!("{}:{:02}", track.seconds / 60, track.seconds % 60));
            ui.end_row();
        }
    });

    // ---- import
    section(ui, "Import");
    let folder = ed.meta.album_dir(library);
    ui.label(format!("Goes to: {}", folder.display()));
    if let Some(first) = ed.meta.tracks.first() {
        ui.label(RichText::new(format!("File names like: {}", ed.meta.file_name(first))).weak());
    }
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.checkbox(&mut ed.fetch_lyrics, "Fetch lyrics");
        match &ed.importing {
            Some(status) => {
                ui.spinner();
                ui.label(status);
            }
            None => {
                let ready = !ed.loading && !library.trim().is_empty();
                if ui.add_enabled(ready, egui::Button::new(RichText::new("Import to library").strong())).clicked() {
                    actions.push(Action::Import);
                }
                if ed.confirm_discard {
                    if ui.button("Really delete this rip").clicked() {
                        actions.push(Action::Discard);
                    }
                    if ui.button("Keep it").clicked() {
                        ed.confirm_discard = false;
                    }
                } else if ui.button("Discard rip").clicked() {
                    ed.confirm_discard = true;
                }
            }
        }
    });
    if library.trim().is_empty() {
        ui.label(RichText::new("Set the music library folder in Settings first.").color(WARN));
    }
    ui.add_space(20.0);
}
