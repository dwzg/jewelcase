# <img src="assets/icon.png" width="40" align="top" alt=""> Jewelcase

Rip audio CDs, tag them from MusicBrainz and file them into a music library
(for example a NAS share). Windows only.

1. **Rip** – the CUETools console ripper reads the disc (secure mode, checked
   against AccurateRip) and the tracks are encoded to FLAC.
2. **Review** – the disc is looked up on MusicBrainz by its disc ID. In the window
   you pick the release, edit album and track fields, and choose the cover
   (Cover Art Archive, iTunes artwork, or your own image file).
3. **Import** – tags (Picard-compatible, including MusicBrainz IDs), the embedded
   cover and lyrics (from LRCLIB, when available) are written, and the files are
   moved to `Library\Artist\Album\01. Title.flac`.

Ripping runs in the background, so you can review one disc while the next one rips.

## Install

Download `jewelcase-<version>-windows-x64.zip` from the
[Releases](https://github.com/dwzg/jewelcase/releases) page, unpack it anywhere and
start `jewelcase.exe`. It needs [CUETools](http://cue.tools) for the actual ripping:

```powershell
winget install gchudov.CUETools
```

Then open **Settings** and set the CD drive and the music library folder.

## Build from source

```powershell
git clone https://github.com/dwzg/jewelcase
cd jewelcase
.\setup.ps1
```

`setup.ps1` installs CUETools, Rust and the MinGW linker tools with winget if they
are missing (no admin rights needed) and builds `target\release\jewelcase.exe`.
Start the exe, open **Settings** and set the CD drive and the library folder.

The exe is self-contained: on a machine that already has CUETools you can also
just copy `jewelcase.exe` over instead of building it.

## Use

- Insert a disc, click **Rip disc** (or tick *Rip automatically when a disc is inserted*).
- The disc appears in the list on the left when it is done. Check the release,
  fields and cover, then click **Import to library**.
- The magnifier on a cover (or a double click) shows it enlarged, with its size in
  pixels; step through the choices with Previous / Next or the arrow keys.
- **Import all** (above the list) imports every disc with its selected release and
  cover in one go; discs without a MusicBrainz release, or whose track count differs,
  are left for you to review.
- Nothing in the library is ever overwritten: if a file already exists, the import
  is refused and the rip stays staged.

File naming:

| Case | Path |
| --- | --- |
| Normal album | `Artist\Album\01. Title.flac` |
| Multi-disc release | `Artist\Album\2-01. Title.flac` |
| Compilation | `Various Artists\Album\01. Artist - Title.flac` |

Each disc of a multi-disc release is imported on its own; the discs end up in the
same album folder.

### Changing the naming scheme

The table above is the default. **Settings > File naming** offers a few common
presets and lets you edit the two templates (albums, compilations) directly, with a
live example underneath:

```text
{albumartist}/{album}/[{disc}-]{track}. {title}
```

- `/` separates folders; the last part is the file name (`.flac` is added).
- `{placeholders}`: albumartist, album, artist, title, track, disc, discnumber,
  disctotal, year, originalyear, date, label, catno, media.
- Text in `[square brackets]` is only used when the placeholders inside have a value:
  `[{disc}-]` gives `2-` on multi-disc releases and nothing otherwise, `[ ({year})]`
  disappears when the date is unknown.
- Characters Windows forbids are replaced with lookalikes (`？ ꞉ ∕`) or, if you turn
  that off, with `_`. The tags always keep the original text.

**FLAC compression** is also a setting: 8 (default) is the highest standard level;
11 gives slightly smaller files but uses a non-standard stream that some hardware
players refuse.

Release details, cover lists and cover images are cached on disk, so restarting the
app does not download them again; the release and cover picked for each staged disc
are remembered too. **Reload** fetches the selected release from MusicBrainz afresh.
Cached files are deleted after a month.

## Command line

```text
jewelcase --rip                  rip the disc in the drive and stage it, no window
jewelcase --import-staged        import staged discs that MusicBrainz identifies
                              unambiguously (one exact disc ID match), with that
                              release's front cover; the rest waits for review
jewelcase --rip --import-staged  both, for fully unattended ripping
jewelcase --stage-rip <folder>   stage a finished CUETools rip (WAV + cue) from a folder
jewelcase --drive-status         print how many audio tracks the disc in the drive has
```

Release builds have no console window, so these print nothing when started from a
terminal; use a debug build (`cargo build`) to see the output.

## Where things are stored

| What | Where |
| --- | --- |
| Settings | `%APPDATA%\jewelcase\settings.json` |
| Staged discs (ripped, not yet imported) | `%LOCALAPPDATA%\jewelcase\staging` |
| Rip logs and cue sheets | `%LOCALAPPDATA%\jewelcase\logs` |
| Rip in progress | `%LOCALAPPDATA%\jewelcase\rips` |
| Cached release details, cover lists and images | `%LOCALAPPDATA%\jewelcase\cache` |

Set the `JEWELCASE_HOME` environment variable to keep settings and working files in a
folder of your choice instead (a separate profile, e.g. for testing).

## Checking the GUI

Debug builds (`cargo build`) understand a few `JEWELCASE_TEST_*` environment variables that
start the window in a given state and let it save its own screenshot, so every state
can be checked without clicking through it: `SELECT` (staged disc id), `SCROLL`,
`SETTINGS`, `BUSY`, `STATUS`, `ERROR`, `EDITOR` (`importing`, `error`, `discard`),
`WINDOW` (`x,y,width,height`), `SHOT` (png path) and `SHOT_AFTER` (seconds). See
`apply_test_hooks` in `src/app.rs`. `JEWELCASE_TRACE=1` logs every web request to stderr.

## Releasing

CI (`.github/workflows/ci.yml`) checks formatting, lints, tests and the release build on
every push and pull request. To publish a version, set `version` in `Cargo.toml`, commit,
and push a matching tag:

```powershell
git tag v0.2.0
git push origin v0.2.0
```

`.github/workflows/release.yml` then builds the exe and attaches a zip and its SHA-256
checksum to a new GitHub release.

## License

MIT, see `LICENSE`. Jewelcase drives CUETools (GPL) as a separate program and does not
include it.

## Code layout

| File | Purpose |
| --- | --- |
| `src/app.rs` | the window (egui) and background jobs |
| `src/ripper.rs` | drive handling, CUETools ripper, FLAC encoding |
| `src/cue.rs` | cue sheet parsing, MusicBrainz disc ID |
| `src/mb.rs` | MusicBrainz, Cover Art Archive, iTunes, LRCLIB lookups |
| `src/library.rs` | metadata model, tag writing, filing into the library |
| `src/naming.rs` | file naming templates and presets (`cargo test` covers them) |
| `src/staging.rs` | ripped discs waiting for import |
| `src/settings.rs` | settings and working folders |
