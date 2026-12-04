//! Jewelcase: rip audio CDs, tag them from MusicBrainz and file them into a music library.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod cue;
mod library;
mod mb;
mod naming;
mod ripper;
mod settings;
mod staging;

use eframe::egui;

/// `jewelcase --stage-rip <folder>`: stage an already finished rip (WAV + cue from the
/// CUETools ripper) without touching the drive. Useful to recover an interrupted run.
fn stage_existing_rip(folder: &str, http: &mb::Http) -> Result<(), String> {
    let settings = settings::Settings::load();
    let cuetools = ripper::find_cuetools(&settings.cuetools_dir)?;
    let rip = ripper::rip_output(std::path::Path::new(folder))?;
    let disc = staging::stage_rip(http, &cuetools, &rip, true, settings.flac_level, &mut |_, status| {
        println!("{status}")
    })?;
    println!(
        "Staged {} ({} tracks, {})",
        disc.name(),
        disc.tracks.len(),
        disc.verification
    );
    println!("Disc ID {} matched {} release(s)", disc.disc_id, disc.candidates.len());
    Ok(())
}

/// `jewelcase --rip`: rip the disc in the drive and stage it, without opening the window.
fn rip_now(http: &mb::Http) -> Result<(), String> {
    let settings = settings::Settings::load();
    let cuetools = ripper::find_cuetools(&settings.cuetools_dir)?;
    let drive = settings.drive_letter();
    if !ripper::audio_disc_present(&drive) {
        return Err(format!("no audio CD in {drive}"));
    }
    let mut last_percent = -1;
    let rip = ripper::rip(
        &cuetools,
        &drive,
        &settings.rip_mode,
        &staging::new_rip_dir(),
        &mut |fraction, status| {
            let percent = (fraction * 100.0) as i32;
            if percent / 10 != last_percent / 10 {
                println!("Ripping: {status}");
            }
            last_percent = percent;
        },
    )?;
    if settings.eject {
        ripper::eject(&drive);
    }
    let disc = staging::stage_rip(http, &cuetools, &rip, false, settings.flac_level, &mut |_, _| {})?;
    println!(
        "Staged {} ({} tracks, {})",
        disc.name(),
        disc.tracks.len(),
        disc.verification
    );
    println!("Disc ID {} matched {} release(s)", disc.disc_id, disc.candidates.len());
    Ok(())
}

/// `jewelcase --import-staged`: import every staged disc that MusicBrainz identifies
/// unambiguously (exactly one release with this exact disc ID), using that release's
/// metadata and front cover. Everything else stays staged for review in the GUI.
fn import_staged(http: &mb::Http) -> Result<(), String> {
    let settings = settings::Settings::load();
    for disc in staging::list() {
        let exact: Vec<_> = disc.candidates.iter().filter(|c| c.exact).collect();
        if exact.len() != 1 {
            println!("{}: left for review ({} exact matches)", disc.name(), exact.len());
            continue;
        }
        let outcome = (|| {
            let release = mb::fetch_release(http, &exact[0].id, false)?;
            let medium = library::AlbumMeta::matching_medium(&disc, &release);
            let meta = library::AlbumMeta::from_release(&disc, &release, medium);
            if meta.release_track_count != disc.tracks.len() {
                return Err("track count differs from MusicBrainz".to_string());
            }
            let cover = mb::find_covers(
                http,
                &release.id,
                &release.group_id,
                &release.artist,
                &release.title,
                &settings.cover_size,
                false,
            )
            .into_iter()
            .next();
            library::import_disc(
                http,
                &settings.library,
                &settings.naming,
                &disc,
                &meta,
                cover,
                settings.fetch_lyrics,
                &mut |_| {},
            )
        })();
        match outcome {
            Ok(summary) => println!("{}: {summary}", disc.name()),
            Err(error) => println!("{}: left for review ({error})", disc.name()),
        }
    }
    Ok(())
}

/// The icon shown in the title bar and the taskbar.
fn window_icon() -> egui::IconData {
    let image = image::load_from_memory(include_bytes!("../assets/icon.png"))
        .expect("the embedded icon is a valid PNG")
        .to_rgba8();
    egui::IconData {
        width: image.width(),
        height: image.height(),
        rgba: image.into_raw(),
    }
}

fn main() {
    let http = match mb::Http::new() {
        Ok(http) => http,
        Err(error) => {
            eprintln!("cannot set up networking: {error}");
            std::process::exit(1);
        }
    };

    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--stage-rip") {
        let result = match args.get(i + 1) {
            Some(folder) => stage_existing_rip(folder, &http),
            None => Err("usage: jewelcase --stage-rip <folder>".into()),
        };
        if let Err(error) = result {
            eprintln!("error: {error}");
            std::process::exit(1);
        }
        return;
    }

    if args.iter().any(|a| a == "--drive-status") {
        let drive = settings::Settings::load().drive_letter();
        println!(
            "Drive {drive}: {} audio track(s) on the disc",
            ripper::audio_track_count(&drive)
        );
        return;
    }
    let rip = args.iter().any(|a| a == "--rip");
    let import = args.iter().any(|a| a == "--import-staged");
    if rip || import {
        let mut result = if rip { rip_now(&http) } else { Ok(()) };
        if result.is_ok() && import {
            result = import_staged(&http);
        }
        if let Err(error) = result {
            eprintln!("error: {error}");
            std::process::exit(1);
        }
        return;
    }

    #[allow(unused_mut)]
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Jewelcase")
        .with_icon(window_icon())
        .with_inner_size([1250.0, 900.0])
        .with_min_inner_size([900.0, 600.0]);
    // Debug builds only: JEWELCASE_TEST_WINDOW="x,y,width,height" places the window, e.g.
    // off-screen for automated screenshots.
    #[cfg(debug_assertions)]
    if let Ok(spec) = std::env::var("JEWELCASE_TEST_WINDOW") {
        let n: Vec<f32> = spec.split(',').filter_map(|v| v.trim().parse().ok()).collect();
        if n.len() == 4 {
            viewport = viewport.with_position([n[0], n[1]]).with_inner_size([n[2], n[3]]);
        }
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    let result = eframe::run_native(
        "jewelcase",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, http)))),
    );
    if let Err(error) = result {
        eprintln!("cannot open the window: {error}");
        std::process::exit(1);
    }
}
