//! Drive handling, ripping (CUETools console ripper) and FLAC encoding (CUETools Flake).

use crate::cue::{self, CueDisc, SAMPLES_PER_FRAME};
use std::ffi::c_void;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const RIPPER_EXE: &str = "CUETools.Ripper.Console.exe";
const ENCODER_EXE: &str = "CUETools.Flake.exe";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

// ---------------------------------------------------------------- Windows API

#[link(name = "kernel32")]
extern "system" {
    fn GetDriveTypeW(root: *const u16) -> u32;
    fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        security: *mut c_void,
        disposition: u32,
        flags: u32,
        template: *mut c_void,
    ) -> isize;
    fn DeviceIoControl(
        handle: isize,
        code: u32,
        in_buf: *mut c_void,
        in_size: u32,
        out_buf: *mut c_void,
        out_size: u32,
        returned: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    fn CloseHandle(handle: isize) -> i32;
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn first_optical_drive() -> Option<String> {
    const DRIVE_CDROM: u32 = 5;
    ('D'..='Z')
        .map(|letter| format!("{letter}:"))
        .find(|drive| unsafe { GetDriveTypeW(wide(&format!("{drive}\\")).as_ptr()) } == DRIVE_CDROM)
}

/// Open the drive itself (not the file system on the disc).
unsafe fn open_drive(drive: &str) -> isize {
    const GENERIC_READ: u32 = 0x8000_0000;
    const SHARE_READ_WRITE: u32 = 3;
    const OPEN_EXISTING: u32 = 3;
    CreateFileW(
        wide(&format!("\\\\.\\{drive}")).as_ptr(),
        GENERIC_READ,
        SHARE_READ_WRITE,
        std::ptr::null_mut(),
        OPEN_EXISTING,
        0,
        std::ptr::null_mut(),
    )
}

/// Number of audio tracks on the disc in the drive; 0 without a disc or for a pure
/// data disc. Reads the disc's table of contents, so it also recognises "enhanced"
/// CDs, which Windows shows as a data disc (files instead of audio tracks).
pub fn audio_track_count(drive: &str) -> usize {
    const IOCTL_CDROM_READ_TOC: u32 = 0x0002_4000;
    const LEAD_OUT: u8 = 0xAA;
    const DATA_TRACK: u8 = 0x04;
    // CDROM_TOC: length (2 bytes), first track, last track, then 8 bytes per track:
    // reserved, control/ADR, track number, reserved, address (4 bytes).
    let mut toc = [0u8; 804];
    let mut returned = 0u32;
    let ok = unsafe {
        let handle = open_drive(drive);
        if handle == -1 {
            return 0;
        }
        let ok = DeviceIoControl(
            handle,
            IOCTL_CDROM_READ_TOC,
            std::ptr::null_mut(),
            0,
            toc.as_mut_ptr() as *mut c_void,
            toc.len() as u32,
            &mut returned,
            std::ptr::null_mut(),
        );
        CloseHandle(handle);
        ok
    };
    if ok == 0 || returned < 4 {
        return 0;
    }
    toc[4..(returned as usize).min(toc.len())]
        .as_chunks::<8>()
        .0
        .iter()
        .filter(|track| track[2] != LEAD_OUT && track[2] != 0 && track[1] & DATA_TRACK == 0)
        .count()
}

/// True if the drive holds a disc with audio tracks.
pub fn audio_disc_present(drive: &str) -> bool {
    audio_track_count(drive) > 0
}

pub fn eject(drive: &str) {
    const IOCTL_STORAGE_EJECT_MEDIA: u32 = 0x002D_4808;
    unsafe {
        let handle = open_drive(drive);
        if handle != -1 {
            let mut returned = 0u32;
            DeviceIoControl(
                handle,
                IOCTL_STORAGE_EJECT_MEDIA,
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                0,
                &mut returned,
                std::ptr::null_mut(),
            );
            CloseHandle(handle);
        }
    }
}

// ---------------------------------------------------------------- CUETools

fn find_file(dir: &Path, name: &str, depth: u32) -> Option<PathBuf> {
    if dir.join(name).exists() {
        return Some(dir.to_path_buf());
    }
    if depth == 0 {
        return None;
    }
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.path().is_dir())
        .find_map(|e| find_file(&e.path(), name, depth - 1))
}

/// Folder containing the CUETools executables.
pub fn find_cuetools(custom: &str) -> Result<PathBuf, String> {
    let custom = custom.trim();
    if !custom.is_empty() {
        if let Some(dir) = find_file(Path::new(custom), RIPPER_EXE, 1) {
            return Ok(dir);
        }
    }
    let mut roots = Vec::new();
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let packages = PathBuf::from(local).join("Microsoft").join("WinGet").join("Packages");
        if let Ok(entries) = fs::read_dir(packages) {
            roots.extend(
                entries
                    .flatten()
                    .filter(|e| e.file_name().to_string_lossy().starts_with("gchudov.CUETools"))
                    .map(|e| e.path()),
            );
        }
    }
    for var in ["ProgramFiles", "ProgramFiles(x86)"] {
        if let Some(dir) = std::env::var_os(var) {
            roots.push(PathBuf::from(dir).join("CUETools"));
        }
    }
    roots
        .iter()
        .find_map(|root| find_file(root, RIPPER_EXE, 2))
        .ok_or_else(|| {
            "CUETools not found. Install it (winget install gchudov.CUETools) or set its folder in Settings."
                .to_string()
        })
}

// ---------------------------------------------------------------- ripping

pub struct RipOutput {
    pub dir: PathBuf,
    pub cue: PathBuf,
    pub wav: PathBuf,
    pub log: Option<PathBuf>,
}

fn find_ext(dir: &Path, ext: &str) -> Option<PathBuf> {
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case(ext)))
}

/// Locate the files of a finished rip in `dir`.
pub fn rip_output(dir: &Path) -> Result<RipOutput, String> {
    let cue = find_ext(dir, "cue").ok_or("the ripper produced no cue sheet")?;
    let wav = find_ext(dir, "wav").ok_or("the ripper produced no audio file")?;
    if fs::metadata(&wav).map(|m| m.len()).unwrap_or(0) <= 44 {
        return Err("the ripped audio file is empty".into());
    }
    Ok(RipOutput {
        dir: dir.to_path_buf(),
        cue,
        wav,
        log: find_ext(dir, "log"),
    })
}

/// "00:01:50" -> 110
fn parse_clock(text: &str) -> Option<u32> {
    let parts: Vec<u32> = text.trim().split(':').filter_map(|p| p.parse().ok()).collect();
    (parts.len() == 3).then(|| parts[0] * 3600 + parts[1] * 60 + parts[2])
}

/// "Progress : 17%; 24,57x; 0 (0,00%) errors; 00:01:50/00:10:46"
/// -> (0.17, "17%  ·  25x speed  ·  about 8:56 left")
fn parse_progress(line: &str) -> Option<(f32, String)> {
    if !line.starts_with("Progress") {
        return None;
    }
    let (_, rest) = line.split_once(':')?;
    let fields: Vec<&str> = rest.split(';').map(str::trim).collect();
    let percent: f32 = fields.first()?.trim_end_matches('%').trim().parse().ok()?;
    let mut status = vec![format!("{percent:.0}%")];
    let speed = fields
        .get(1)
        .and_then(|s| s.trim_end_matches('x').replace(',', ".").parse::<f32>().ok());
    if let Some(speed) = speed {
        status.push(format!("{speed:.0}x speed"));
    }
    let remaining = fields.get(3).and_then(|times| {
        let (elapsed, total) = times.split_once('/')?;
        Some(parse_clock(total)?.saturating_sub(parse_clock(elapsed)?))
    });
    if let Some(seconds) = remaining {
        status.push(format!("about {}:{:02} left", seconds / 60, seconds % 60));
    }
    let errors = fields
        .get(2)
        .and_then(|e| e.split_whitespace().next()?.parse::<u32>().ok())
        .unwrap_or(0);
    if errors > 0 {
        status.push(format!("{errors} read errors so far"));
    }
    Some((percent / 100.0, status.join("  ·  ")))
}

/// Rip the disc in `drive` into `out` (WAV image + cue sheet + log).
pub fn rip(
    cuetools: &Path,
    drive: &str,
    mode: &str,
    out: &Path,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<RipOutput, String> {
    fs::create_dir_all(out).map_err(|e| e.to_string())?;
    let mode_flag = match mode {
        "burst" => "--burst",
        "paranoid" => "--paranoid",
        _ => "--secure",
    };
    let mut child = Command::new(cuetools.join(RIPPER_EXE))
        .args([mode_flag, "-D", drive])
        .current_dir(out)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("cannot start the ripper: {e}"))?;

    // The ripper reports progress on stderr and prints the disc summary on stdout.
    let mut summary = child.stdout.take().expect("piped stdout");
    let summary_reader = std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = summary.read_to_end(&mut text);
        String::from_utf8_lossy(&text).to_string()
    });
    let mut stdout = child.stderr.take().expect("piped stderr");
    let mut messages: Vec<String> = Vec::new();
    let mut line: Vec<u8> = Vec::new();
    let mut buf = [0u8; 4096];
    let mut furthest = 0.0f32;
    let mut handle_line = |line: &[u8], messages: &mut Vec<String>| {
        let text = String::from_utf8_lossy(line).trim().to_string();
        // "Retry" lines report the verification pass of secure mode, a little behind the
        // main progress; showing both would make the progress bar jump back and forth.
        if text.is_empty() || text.starts_with("Retry") {
            return;
        }
        match parse_progress(&text) {
            // Re-reads can make the ripper report a lower figure for a moment; the bar
            // only ever moves forward.
            Some((fraction, status)) if fraction >= furthest => {
                furthest = fraction;
                progress(fraction, &status);
            }
            Some(_) => {}
            None => messages.push(text),
        }
    };
    loop {
        let n = stdout.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        for &byte in &buf[..n] {
            if byte == b'\r' || byte == b'\n' {
                handle_line(&line, &mut messages);
                line.clear();
            } else {
                line.push(byte);
            }
        }
    }
    handle_line(&line, &mut messages);

    let status = child.wait().map_err(|e| e.to_string())?;
    let summary = summary_reader.join().unwrap_or_default();
    messages.extend(
        summary
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty() && parse_progress(l).is_none()),
    );
    let tail = || {
        messages
            .iter()
            .rev()
            .take(3)
            .rev()
            .cloned()
            .collect::<Vec<_>>()
            .join(" | ")
    };
    if !status.success() {
        return Err(format!("the ripper failed: {}", tail()));
    }
    rip_output(out).map_err(|e| format!("{e}: {}", tail()))
}

/// One-line verification summary from the ripper log.
pub fn verification_summary(log: Option<&Path>) -> String {
    let Some(text) = log.and_then(|p| fs::read(p).ok()).map(|b| cue::decode_text(&b)) else {
        return "no rip log".into();
    };
    let mut total = 0;
    let mut good = 0;
    for line in text.lines() {
        let line = line.trim();
        // " 01     [57a2428f|70526780] (00+38/38) Accurately ripped"
        let is_track = line.len() > 2
            && line.as_bytes()[..2].iter().all(u8::is_ascii_digit)
            && line.contains('[')
            && line.contains('|')
            && line.contains("] (");
        if is_track {
            total += 1;
            if line.contains("Accurately ripped") {
                good += 1;
            }
        }
    }
    if total == 0 {
        "not in the AccurateRip database (rip could not be verified)".into()
    } else if good == total {
        format!("AccurateRip: all {total} tracks verified")
    } else {
        format!("AccurateRip: only {good} of {total} tracks verified")
    }
}

// ---------------------------------------------------------------- encoding

pub struct WavInfo {
    pub channels: u16,
    pub sample_rate: u32,
    pub bits: u16,
    pub data_offset: u64,
    pub data_len: u64,
}

impl WavInfo {
    pub fn block_align(&self) -> u64 {
        self.channels as u64 * (self.bits as u64 / 8)
    }
    pub fn total_samples(&self) -> u64 {
        self.data_len / self.block_align()
    }
    pub fn total_frames(&self) -> u64 {
        self.total_samples() / SAMPLES_PER_FRAME
    }
}

pub fn wav_info(path: &Path) -> Result<WavInfo, String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let file_len = file.metadata().map_err(|e| e.to_string())?.len();
    let mut head = [0u8; 12];
    file.read_exact(&mut head).map_err(|e| e.to_string())?;
    if &head[0..4] != b"RIFF" || &head[8..12] != b"WAVE" {
        return Err("not a WAV file".into());
    }
    let mut format: Option<(u16, u32, u16)> = None;
    let mut pos = 12u64;
    loop {
        let mut chunk = [0u8; 8];
        file.seek(SeekFrom::Start(pos)).map_err(|e| e.to_string())?;
        file.read_exact(&mut chunk)
            .map_err(|_| "WAV file has no data chunk".to_string())?;
        let size = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]) as u64;
        match &chunk[0..4] {
            b"fmt " => {
                let mut fmt = [0u8; 16];
                file.read_exact(&mut fmt).map_err(|e| e.to_string())?;
                format = Some((
                    u16::from_le_bytes([fmt[2], fmt[3]]),
                    u32::from_le_bytes([fmt[4], fmt[5], fmt[6], fmt[7]]),
                    u16::from_le_bytes([fmt[14], fmt[15]]),
                ));
            }
            b"data" => {
                let (channels, sample_rate, bits) = format.ok_or("WAV file has no format chunk")?;
                let data_offset = pos + 8;
                let available = file_len - data_offset;
                let data_len = if size == 0 || size > available { available } else { size };
                return Ok(WavInfo {
                    channels,
                    sample_rate,
                    bits,
                    data_offset,
                    data_len,
                });
            }
            _ => {}
        }
        pos += 8 + size + (size & 1);
    }
}

fn wav_header(info: &WavInfo, data_len: u32) -> Vec<u8> {
    let block_align = info.block_align() as u16;
    let mut h = Vec::with_capacity(44);
    h.extend_from_slice(b"RIFF");
    h.extend_from_slice(&(36 + data_len).to_le_bytes());
    h.extend_from_slice(b"WAVEfmt ");
    h.extend_from_slice(&16u32.to_le_bytes());
    h.extend_from_slice(&1u16.to_le_bytes());
    h.extend_from_slice(&info.channels.to_le_bytes());
    h.extend_from_slice(&info.sample_rate.to_le_bytes());
    h.extend_from_slice(&(info.sample_rate * block_align as u32).to_le_bytes());
    h.extend_from_slice(&block_align.to_le_bytes());
    h.extend_from_slice(&info.bits.to_le_bytes());
    h.extend_from_slice(b"data");
    h.extend_from_slice(&data_len.to_le_bytes());
    h
}

/// Split the WAV image at the cue sheet's track boundaries and encode each track to FLAC.
/// Returns the file names (in track order) created in `dest`.
pub fn encode_tracks(
    cuetools: &Path,
    wav: &Path,
    disc: &CueDisc,
    dest: &Path,
    level: u8,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<Vec<String>, String> {
    // Levels above 8 produce smaller files but leave the FLAC "subset" that every
    // player is guaranteed to handle, so the encoder wants them enabled explicitly.
    let level = level.min(11);
    let mut quality = vec![format!("-{level}")];
    if level > 8 {
        quality.push("--lax".into());
    }
    fs::create_dir_all(dest).map_err(|e| e.to_string())?;
    let info = wav_info(wav)?;
    let total = info.total_samples();
    let mut source = File::open(wav).map_err(|e| e.to_string())?;
    let mut names = Vec::new();

    for (i, track) in disc.tracks.iter().enumerate() {
        progress(i, disc.tracks.len());
        let start = (track.start * SAMPLES_PER_FRAME).min(total);
        let end = disc
            .tracks
            .get(i + 1)
            .map(|next| (next.start * SAMPLES_PER_FRAME).min(total))
            .unwrap_or(total);
        let bytes = end.saturating_sub(start) * info.block_align();
        let name = format!("{:02}.flac", track.number);
        let out = dest.join(&name);

        let mut child = Command::new(cuetools.join(ENCODER_EXE))
            .args(["-q", "-f"])
            .args(&quality)
            .args(["-V", "-o"])
            .arg(&out)
            .arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("cannot start the FLAC encoder: {e}"))?;
        let fed = (|| -> std::io::Result<()> {
            let mut stdin = child.stdin.take().expect("piped stdin");
            stdin.write_all(&wav_header(&info, bytes as u32))?;
            source.seek(SeekFrom::Start(info.data_offset + start * info.block_align()))?;
            std::io::copy(&mut (&mut source).take(bytes), &mut stdin)?;
            Ok(())
        })();
        let status = child.wait().map_err(|e| e.to_string())?;
        if fed.is_err() || !status.success() || !out.exists() {
            return Err(format!("FLAC encoding failed for track {}", track.number));
        }
        names.push(name);
    }
    progress(disc.tracks.len(), disc.tracks.len());
    Ok(names)
}
