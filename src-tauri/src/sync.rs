//! Syncing music to a player or flash drive.
//!
//! A sync copies the chosen tracks to `<destination>/Artist/Album/NN Title.ext`
//! with names that are safe on FAT32 and exFAT, writes each chosen playlist
//! as an .m3u8 with paths relative to the destination, and keeps a manifest
//! (`.honeycomb-sync.json`) of what it put there. Only files in the manifest
//! are ever replaced or removed, so the user's own files on the drive are left
//! alone. Unchanged files (same size and modification time at the source) are
//! skipped.
//!
//! Files are written as `name.part` and renamed when complete, and the
//! manifest is saved as it goes, so a cancelled or unplugged sync leaves no
//! half-written tracks behind and the next sync carries on.
//!
//! Lossless files can be converted on the way (MP3, AAC, Ogg Vorbis or 16-bit
//! FLAC, see `convert`); the manifest records what each file was converted
//! to, so changing the choice converts again. Conversions run in parallel.
//!
//! Rockbox players keep a log of what they played (`.rockbox/playback.log`,
//! with logging turned on in the player's settings). Before copying, plays of
//! synced files are read from it and added to the library's play counts.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::convert::{self, Convert};
use crate::db;
use crate::models::Track;

pub const MANIFEST: &str = ".honeycomb-sync.json";
/// Longest file or folder name written, in characters. FAT allows 255, but
/// players and car stereos often choke well before that.
const MAX_NAME: usize = 80;
/// Save the manifest at least this often while copying.
const SAVE_EVERY: usize = 20;

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    /// Folder on the device that the music goes into.
    pub dest: String,
    /// Sync everything instead of `playlists`.
    pub whole_library: bool,
    pub playlists: Vec<i64>,
    /// Every track by these artists (album artist, else track artist), now and later.
    #[serde(default)]
    pub artists: Vec<String>,
    #[serde(default)]
    pub albums: Vec<AlbumPick>,
    /// Remove synced files that are no longer chosen.
    pub remove_unselected: bool,
    /// Convert lossless files to this; None copies everything as it is.
    #[serde(default)]
    pub convert: Option<Convert>,
    /// Run again after each server sync, so new server music lands here (folders on this computer).
    #[serde(default)]
    pub auto_update: bool,
    /// Minutes the Rockbox player's clock is ahead of UTC; None uses this computer's time zone.
    #[serde(default)]
    pub rockbox_offset_min: Option<i32>,
    /// This computer's current UTC offset in minutes, filled in by the UI on each run.
    #[serde(default, skip_serializing)]
    pub local_offset_min: i32,
}

/// The saved sync profiles (`sync.profiles`, written by the Sync window).
pub fn profiles(conn: &Connection) -> Vec<Profile> {
    conn.query_row("SELECT value FROM settings WHERE key = 'sync.profiles'", [], |r| r.get::<_, String>(0))
        .ok()
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default()
}

/// Whether `dest` is on this computer's own disk rather than a removable drive.
// shortcut: judged by where the OS mounts external drives; a second internal disk counts as removable.
pub fn on_this_computer(dest: &Path) -> bool {
    if cfg!(target_os = "macos") {
        !dest.starts_with("/Volumes")
    } else if cfg!(windows) {
        let drive = |p: &Path| p.components().next().map(|c| c.as_os_str().to_ascii_lowercase());
        std::env::var_os("USERPROFILE").is_some_and(|home| drive(Path::new(&home)) == drive(dest))
    } else {
        !["/media", "/run/media", "/mnt"].iter().any(|r| dest.starts_with(r))
    }
}

/// Files a sync put in `dir`, if it's a sync destination. The scanner leaves
/// them out, so a destination inside a music folder doesn't list songs twice.
pub fn synced_files(dir: &Path) -> Vec<PathBuf> {
    load_manifest(dir).files.keys().map(|rel| native(dir, rel)).collect()
}

/// A copy of `track_id` in a sync folder that's reachable now, for playing a
/// server song while its server isn't.
pub fn local_copy(conn: &Connection, track_id: i64) -> Option<PathBuf> {
    profiles(conn).iter().map(|p| Path::new(&p.dest)).filter(|d| d.is_dir()).find_map(|dest| {
        let m = load_manifest(dest);
        let rel = m.files.iter().find(|(_, e)| e.track_id == track_id)?.0;
        Some(native(dest, rel)).filter(|f| f.is_file() && inside(dest, f))
    })
}

static RUNNING: AtomicBool = AtomicBool::new(false);

/// Held while a sync runs; only one runs at a time.
pub struct Running;

impl Drop for Running {
    fn drop(&mut self) {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

pub fn begin() -> Option<Running> {
    (!RUNNING.swap(true, Ordering::SeqCst)).then_some(Running)
}

/// An album, told apart from same-named ones by its artist (album artist, else track artist).
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct AlbumPick {
    pub artist: String,
    pub album: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    track_id: i64,
    /// Source size and modification time when it was copied.
    size: u64,
    mtime: i64,
    /// What it was converted to (`Convert::key`); empty when copied as is.
    #[serde(default)]
    conv: String,
    /// Size of the file written, when it differs from the source's.
    #[serde(default)]
    out_size: Option<u64>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    /// Path relative to the destination, with `/` separators → what's there.
    files: HashMap<String, Entry>,
    /// Playlist files written, relative to the destination.
    #[serde(default)]
    playlists: Vec<String>,
    /// Bytes of the Rockbox playback log already read.
    #[serde(default)]
    rockbox_log_read: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DevicePlay {
    pub track_id: i64,
    pub played_at: i64,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub copied: usize,
    pub unchanged: usize,
    pub removed: usize,
    pub playlists: usize,
    pub bytes_copied: u64,
    /// Plays read back from a Rockbox player.
    pub plays_imported: usize,
    pub plays: Vec<DevicePlay>,
    pub failed: Vec<String>,
    pub cancelled: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub done: usize,
    pub total: usize,
    pub current: String,
}

// ---------- names ----------

/// One path component made safe for FAT32/exFAT and most players: no
/// reserved characters, no trailing dots or spaces, no reserved device names,
/// and not too long.
pub fn safe_name(s: &str, fallback: &str) -> String {
    let mut out: String = s
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if (c as u32) < 0x20 || c == '\u{7f}' => '_',
            c => c,
        })
        .collect();
    let trim = |s: &str| s.trim().trim_end_matches(['.', ' ']).trim_start().to_string();
    out = trim(&out);
    if out.chars().count() > MAX_NAME {
        out = trim(&out.chars().take(MAX_NAME).collect::<String>());
    }
    if out.is_empty() || out.chars().all(|c| c == '_' || c == '.') {
        out = fallback.to_string();
    }
    let stem = out.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        out.insert(0, '_');
    }
    out
}

/// Where a track goes on the device, relative to the destination, with `/`.
/// `ext` replaces the file's own extension when it's converted.
pub fn track_path(t: &Track, ext: Option<&str>) -> String {
    let src = Path::new(&t.path);
    let ext = match ext {
        Some(e) => e.to_string(),
        None => src.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase(),
    };
    let stem = src.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let artist = if t.album_artist.is_empty() { &t.artist } else { &t.album_artist };
    let artist = safe_name(artist, "Unknown Artist");
    let album = safe_name(&t.album, "Unknown Album");
    let title = if t.title.is_empty() { stem } else { t.title.clone() };
    let mut file = String::new();
    if let Some(d) = t.disc_no.filter(|&d| d > 1) {
        file.push_str(&format!("{d}-"));
    }
    if let Some(n) = t.track_no {
        file.push_str(&format!("{n:02} "));
    }
    file.push_str(&title);
    // Leave room for the extension and a " (2)" when names collide.
    let file = safe_name(&file.chars().take(MAX_NAME - 10).collect::<String>(), "Track");
    format!("{artist}/{album}/{file}.{ext}")
}

/// What a track is converted to, if anything.
fn conversion(p: &Profile, t: &Track) -> Option<Convert> {
    p.convert.filter(|c| c.applies(t.bit_depth, t.sample_rate))
}

/// Give each track its own path; FAT compares names without case.
/// `exts` replaces a track's own extension (converted, or from a server).
/// Server songs that are also in the selection as a local file (same artist and
/// title, length within 2 s): the file is synced, the download skipped.
fn server_twins(tracks: &[Track], is_remote: &dyn Fn(i64) -> bool) -> HashMap<i64, i64> {
    let key = |t: &Track| (t.artist.to_lowercase(), t.title.to_lowercase());
    let mut local: HashMap<(String, String), Vec<(i64, f64)>> = HashMap::new();
    for t in tracks.iter().filter(|t| !is_remote(t.id)) {
        local.entry(key(t)).or_default().push((t.id, t.duration));
    }
    let mut map = HashMap::new();
    for t in tracks.iter().filter(|t| is_remote(t.id)) {
        if let Some(candidates) = local.get(&key(t)) {
            if let Some((local_id, _)) = candidates.iter().find(|(_, d)| (d - t.duration).abs() < 2.0) {
                map.insert(t.id, *local_id);
            }
        }
    }
    map
}

fn assign_paths(tracks: &[Track], exts: &[Option<&str>]) -> Vec<String> {
    let mut used: HashSet<String> = HashSet::new();
    tracks
        .iter()
        .zip(exts)
        .map(|(t, e)| {
            let base = track_path(t, *e);
            let mut p = base.clone();
            let mut n = 2;
            while !used.insert(p.to_lowercase()) {
                let (head, ext) = base.rsplit_once('.').unwrap_or((&base, ""));
                p = format!("{head} ({n}).{ext}");
                n += 1;
            }
            p
        })
        .collect()
}

fn native(dest: &Path, rel: &str) -> PathBuf {
    rel.split('/').fold(dest.to_path_buf(), |p, c| p.join(c))
}

/// A path relative to the destination made only of ordinary names: no `..`,
/// no root or drive, no `\`. Anything else in a manifest didn't come from
/// Honeycomb.
fn safe_rel(rel: &str) -> bool {
    !rel.is_empty() && rel.split('/').all(|c| !c.is_empty() && c != "." && c != ".." && !c.contains(['\\', ':']))
}

/// Whether `path`'s folder really is inside `dest`, after following
/// symlinks (a drive could link a folder to somewhere else). Folders that
/// don't exist yet are judged by the nearest one that does, since that's
/// where creating them would lead.
fn inside(dest: &Path, path: &Path) -> bool {
    let Ok(d) = dest.canonicalize() else { return false };
    let mut dir = path.parent();
    while let Some(p) = dir {
        if let Ok(p) = p.canonicalize() {
            return p.starts_with(d);
        }
        dir = p.parent();
    }
    false
}

// ---------- manifest ----------

/// The manifest lives on the device, so anyone with the device can edit it:
/// entries that could point outside the destination are dropped.
fn load_manifest(dest: &Path) -> Manifest {
    let mut m: Manifest =
        fs::read(dest.join(MANIFEST)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    m.files.retain(|rel, _| safe_rel(rel));
    m.playlists.retain(|p| safe_rel(p) && !p.contains('/') && p.ends_with(".m3u8"));
    m
}

fn save_manifest(dest: &Path, m: &Manifest) -> Result<()> {
    write_replacing(&dest.join(MANIFEST), &serde_json::to_vec(m)?)
}

/// Write `path` through a fresh `.part` file and a rename, so a link planted
/// at either name on the device is replaced, never written through.
fn write_replacing(path: &Path, data: &[u8]) -> Result<()> {
    let part = path.with_file_name(format!("{}.part", path.file_name().unwrap_or_default().to_string_lossy()));
    let _ = fs::remove_file(&part);
    fs::OpenOptions::new().write(true).create_new(true).open(&part)?.write_all(data)?;
    fs::rename(&part, path)?;
    Ok(())
}

// ---------- Rockbox ----------

/// The folder holding `.rockbox`, if `dest` is on a Rockbox player.
pub fn rockbox_root(dest: &Path) -> Option<PathBuf> {
    dest.ancestors().find(|p| p.join(".rockbox").is_dir()).map(Path::to_path_buf)
}

/// Read new plays from the player's log and count them in the library.
/// Lines are `timestamp:elapsed_ms:length_ms:/path/on/player`. A play counts
/// under the same rule as listens in the app: half the song or 4 minutes, songs over
/// 30 seconds (and anything heard to the end).
fn import_rockbox_plays(
    conn: &Connection,
    dest: &Path,
    root: &Path,
    m: &mut Manifest,
    offset_min: i32,
) -> Result<Vec<DevicePlay>> {
    let log = root.join(".rockbox").join("playback.log");
    let Ok(mut f) = fs::File::open(&log) else { return Ok(Vec::new()) };
    let len = f.metadata()?.len();
    // A shorter log was cleared on the player: read it from the start.
    let from = if m.rockbox_log_read <= len { m.rockbox_log_read } else { 0 };
    let mut buf = Vec::new();
    std::io::Seek::seek(&mut f, std::io::SeekFrom::Start(from))?;
    f.read_to_end(&mut buf)?;
    // Only whole lines; a line still being written waits for next time.
    let complete = buf.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    let text = String::from_utf8_lossy(&buf[..complete]);

    // Player paths like "/Music/Artist/Album/01 Song.mp3" → synced track.
    let prefix: String = dest
        .strip_prefix(root)
        .unwrap_or(Path::new(""))
        .components()
        .map(|c| format!("/{}", c.as_os_str().to_string_lossy()))
        .collect();
    let by_path: HashMap<String, i64> = m
        .files
        .iter()
        .map(|(rel, e)| (format!("{prefix}/{rel}").to_lowercase(), e.track_id))
        .collect();

    let offset_secs = i64::from(offset_min) * 60;
    let mut totals: HashMap<i64, (u32, i64)> = HashMap::new();
    let mut list: Vec<DevicePlay> = Vec::new();
    for line in text.lines() {
        if line.starts_with('#') {
            continue;
        }
        let mut parts = line.splitn(4, ':');
        let (Some(ts), Some(elapsed), Some(length), Some(path)) = (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let (Ok(ts), Ok(elapsed), Ok(length)) = (ts.parse::<i64>(), elapsed.parse::<f64>(), length.parse::<f64>()) else {
            continue;
        };
        let (elapsed, length) = (elapsed / 1000.0, length / 1000.0);
        let counts = crate::player::listen_threshold(length).map_or(elapsed >= length - 1.0, |t| elapsed >= t);
        if !counts {
            continue;
        }
        if let Some(&id) = by_path.get(&path.to_lowercase()) {
            let played_at = ts - offset_secs;
            list.push(DevicePlay { track_id: id, played_at });
            let p = totals.entry(id).or_insert((0, i64::MIN));
            p.0 += 1;
            p.1 = p.1.max(played_at);
        }
    }
    for (id, (n, last)) in totals {
        conn.execute(
            "UPDATE tracks SET play_count = play_count + ?2,
                 last_played = CASE WHEN ?3 > COALESCE(last_played, 0) THEN ?3 ELSE last_played END
             WHERE id = ?1",
            rusqlite::params![id, n, last],
        )?;
    }
    m.rockbox_log_read = from + complete as u64;
    Ok(list)
}

// ---------- the sync ----------

/// The tracks a profile wants, in order, and the playlists to write.
pub fn selection(conn: &Connection, p: &Profile, resolve: &dyn Fn(i64) -> Result<Vec<i64>>) -> Result<(Vec<Track>, Vec<(String, Vec<i64>)>)> {
    let all = db::playlists(conn)?;
    let mut lists = Vec::new();
    let mut ids: Vec<i64> = Vec::new();
    let mut seen = HashSet::new();
    if p.whole_library {
        let mut tracks = db::all_tracks(conn)?;
        tracks.sort_by(|a, b| a.path.cmp(&b.path));
        ids.extend(tracks.iter().map(|t| t.id));
        seen.extend(ids.iter().copied());
    } else if !p.artists.is_empty() || !p.albums.is_empty() {
        let artists: HashSet<&str> = p.artists.iter().map(String::as_str).collect();
        let mut picked: Vec<Track> = db::all_tracks(conn)?
            .into_iter()
            .filter(|t| {
                let artist = if t.album_artist.is_empty() { &t.artist } else { &t.album_artist };
                artists.contains(artist.as_str()) || p.albums.iter().any(|a| a.artist == *artist && a.album == t.album)
            })
            .collect();
        picked.sort_by(|a, b| a.path.cmp(&b.path));
        for t in picked {
            if seen.insert(t.id) {
                ids.push(t.id);
            }
        }
    }
    for pl in all.iter().filter(|pl| p.playlists.contains(&pl.id)) {
        let tids = resolve(pl.id)?;
        for &t in &tids {
            if seen.insert(t) {
                ids.push(t);
            }
        }
        lists.push((pl.name.clone(), tids));
    }
    // Inbox tracks haven't been added to the library yet, so they stay off devices.
    let tracks: Vec<Track> = db::tracks_by_ids(conn, &ids)?.into_iter().filter(|t| !t.inbox).collect();
    let kept: HashSet<i64> = tracks.iter().map(|t| t.id).collect();
    for (_, tids) in &mut lists {
        tids.retain(|t| kept.contains(t));
    }
    Ok((tracks, lists))
}

/// Write `dst` through a fresh `.part` file that `fill` writes into.
fn write_via_part(dst: &Path, fill: impl FnOnce(&mut fs::File) -> Result<u64>) -> Result<u64> {
    if let Some(dir) = dst.parent() {
        fs::create_dir_all(dir)?;
    }
    let part = dst.with_file_name(format!("{}.part", dst.file_name().unwrap_or_default().to_string_lossy()));
    // A leftover `.part` is removed, not opened: it could link elsewhere.
    let _ = fs::remove_file(&part);
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&part)
        .with_context(|| format!("writing {}", part.display()))?;
    let total = match fill(&mut out).and_then(|n| Ok(out.sync_all().map(|_| n)?)) {
        Ok(n) => n,
        Err(e) => {
            drop(out);
            let _ = fs::remove_file(&part);
            return Err(e);
        }
    };
    drop(out);
    fs::rename(&part, dst)?;
    Ok(total)
}

fn copy_file(src: &Path, dst: &Path, cancel: &AtomicBool) -> Result<u64> {
    let mut input = fs::File::open(src).with_context(|| format!("reading {}", src.display()))?;
    write_via_part(dst, |out| {
        let mut buf = vec![0u8; 1 << 20];
        let mut total = 0u64;
        loop {
            if cancel.load(Ordering::Relaxed) {
                bail!("cancelled");
            }
            let n = input.read(&mut buf)?;
            if n == 0 {
                return Ok(total);
            }
            out.write_all(&buf[..n])?;
            total += n as u64;
        }
    })
}

/// One file to put on the device.
struct Job<'a> {
    track: &'a Track,
    rel: String,
    /// The source's size and modification time.
    size: u64,
    mtime: i64,
    conv: Option<Convert>,
    /// Set for a song only on a server, which is downloaded.
    remote: Option<&'a crate::mirror::Remote>,
    /// What the manifest records it as (`Entry::conv`).
    key: String,
    /// Bytes it's expected to take on the device.
    estimate: u64,
}

/// Copy or convert one file into place, through a `.part` file.
fn write_one(dest: &Path, job: &Job, cancel: &AtomicBool) -> Result<u64> {
    let target = native(dest, &job.rel);
    if !inside(dest, &target) {
        bail!("{} leads outside the destination", target.display());
    }
    // The replacement goes in through a .part file, so the old one stays until
    // it's done, unless the device is too full to hold both.
    if target.is_file() && fs2::available_space(dest).is_ok_and(|free| free < job.estimate + (16 << 20)) {
        let _ = fs::remove_file(&target);
    }
    let Some(conv) = job.conv else {
        return match job.remote {
            Some(r) => write_via_part(&target, |out| crate::mirror::fetch(r, out, cancel)),
            None => copy_file(Path::new(&job.track.path), &target, cancel),
        };
    };
    if let Some(dir) = target.parent() {
        fs::create_dir_all(dir)?;
    }
    // A server song is downloaded next to its spot first, then converted from there.
    let fetched = target.with_file_name(format!("{}.download", target.file_name().unwrap_or_default().to_string_lossy()));
    let src = match job.remote {
        Some(r) => {
            write_via_part(&fetched, |out| crate::mirror::fetch(r, out, cancel))?;
            fetched.clone()
        }
        None => PathBuf::from(&job.track.path),
    };
    let part = target.with_file_name(format!("{}.part", target.file_name().unwrap_or_default().to_string_lossy()));
    let _ = fs::remove_file(&part);
    let result = convert::convert(&src, &part, conv, cancel);
    if job.remote.is_some() {
        let _ = fs::remove_file(&fetched);
    }
    match result {
        Ok(bytes) => {
            fs::rename(&part, &target)?;
            Ok(bytes)
        }
        Err(e) => {
            let _ = fs::remove_file(&part);
            Err(e)
        }
    }
}

fn write_playlist(dest: &Path, name: &str, tracks: &[(&Track, &str)]) -> Result<String> {
    let rel = format!("{}.m3u8", safe_name(name, "Playlist"));
    let mut out = String::from("#EXTM3U\n");
    for (t, path) in tracks {
        out.push_str(&format!("#EXTINF:{},{} - {}\n{}\n", t.duration.round() as i64, t.artist, t.title, path));
    }
    write_replacing(&dest.join(&rel), out.as_bytes())?;
    Ok(rel)
}

/// Remove folders under `dest` left empty by removed files.
fn prune_dirs(dest: &Path, rel: &str) {
    let mut p = native(dest, rel);
    while let Some(parent) = p.parent() {
        if parent == dest || !parent.starts_with(dest) {
            break;
        }
        if let Ok(entries) = fs::read_dir(parent) {
            let mut junk = Vec::new();
            let mut has_real = false;
            for entry in entries.flatten() {
                let name = entry.file_name();
                let s = name.to_string_lossy();
                if s == ".DS_Store" || s == "Thumbs.db" || s.starts_with("._") {
                    junk.push(entry.path());
                } else {
                    has_real = true;
                    break;
                }
            }
            if !has_real {
                for j in junk {
                    let _ = fs::remove_file(j);
                }
            }
        }
        if fs::remove_dir(parent).is_err() {
            break;
        }
        p = parent.to_path_buf();
    }
}

pub fn run(
    conn: &Connection,
    p: &Profile,
    resolve: &dyn Fn(i64) -> Result<Vec<i64>>,
    progress: &dyn Fn(Progress),
    cancel: &AtomicBool,
) -> Result<Report> {
    let dest = PathBuf::from(&p.dest);
    if !dest.is_dir() {
        bail!("{} isn't there. Is the device connected?", dest.display());
    }
    let mut report = Report::default();
    let mut m = load_manifest(&dest);

    // Plays on a Rockbox player come back first, while the manifest still
    // knows every file it played.
    if let Some(root) = rockbox_root(&dest) {
        let offset = p.rockbox_offset_min.unwrap_or(p.local_offset_min);
        report.plays = import_rockbox_plays(conn, &dest, &root, &mut m, offset)?;
        report.plays_imported = report.plays.len();
        save_manifest(&dest, &m)?;
    }

    let (tracks, lists) = selection(conn, p, resolve)?;
    // Songs only on a server are downloaded straight into place.
    let mut remote: HashMap<i64, crate::mirror::Remote> = HashMap::new();
    let tracks: Vec<Track> = tracks
        .into_iter()
        .filter_map(|t| match crate::mirror::local_file(conn, &t) {
            Some(f) => Some(Track { path: f.to_string_lossy().into_owned(), ..t }),
            None => match crate::mirror::remote_for_sync(conn, t.id, p.convert.is_some()) {
                Ok(Some(r)) => {
                    remote.insert(t.id, r);
                    Some(t)
                }
                Ok(None) => None,
                Err(e) => {
                    report.failed.push(format!("{} - {}: {e:#}", t.artist, t.title));
                    None
                }
            },
        })
        .collect();
    let twins = server_twins(&tracks, &|id| remote.contains_key(&id));
    remote.retain(|id, _| !twins.contains_key(id));
    let tracks: Vec<Track> = tracks.into_iter().filter(|t| !twins.contains_key(&t.id)).collect();
    let (mut checked, mut offline) = (HashSet::new(), HashSet::new());
    for r in remote.values() {
        if checked.insert(r.source) && !crate::mirror::reachable(r) {
            offline.insert(r.source);
        }
    }
    let mut offline_tracks: HashMap<i64, Track> = HashMap::new();
    let tracks: Vec<Track> = if offline.is_empty() {
        tracks
    } else {
        let before = tracks.len();
        let mut kept = Vec::with_capacity(tracks.len());
        for t in tracks {
            if remote.get(&t.id).is_some_and(|r| offline.contains(&r.source)) {
                offline_tracks.insert(t.id, t);
            } else {
                kept.push(t);
            }
        }
        report.failed.push(format!("{} server songs were skipped: the server can't be reached right now", before - kept.len()));
        kept
    };
    let convs: Vec<Option<Convert>> = tracks.iter().map(|t| conversion(p, t)).collect();
    let exts: Vec<Option<&str>> = tracks
        .iter()
        .zip(&convs)
        .map(|(t, c)| c.map(|c| c.ext()).or_else(|| remote.get(&t.id).map(|r| r.ext.as_str())))
        .collect();
    let paths = assign_paths(&tracks, &exts);
    let wanted: HashSet<&str> = paths.iter().map(String::as_str).collect();

    // What needs copying or converting, and what may be removed.
    let mut todo = Vec::new();
    for ((t, rel), conv) in tracks.iter().zip(&paths).zip(&convs) {
        let r = remote.get(&t.id);
        let (size, mtime) = match (r, fs::metadata(&t.path)) {
            (Some(r), _) => (r.size, 0),
            (None, Ok(md)) => (md.len(), crate::meta::file_mtime(Path::new(&t.path))),
            (None, Err(e)) => {
                report.failed.push(format!("{}: {e}", t.path));
                continue;
            }
        };
        let target = native(&dest, rel);
        let have = fs::metadata(&target).ok();
        let key = conv.map(|c| c.key()).or_else(|| r.map(|r| r.key.clone())).unwrap_or_default();
        let current = m.files.get(rel).is_some_and(|e| {
            e.track_id == t.id
                && e.size == size
                && e.mtime == mtime
                && e.conv == key
                && have.as_ref().is_some_and(|md| md.len() == e.out_size.unwrap_or(size))
        });
        if current {
            report.unchanged += 1;
        } else if have.is_some()
            && !m.files.contains_key(rel)
            && (conv.is_some() || r.is_some() || have.as_ref().map(|md| md.len()) != Some(size))
        {
            // Someone else's file is in the way; never overwrite it.
            report.failed.push(format!("{}: a different file is already there", target.display()));
        } else {
            // Converted files are estimated from their length.
            let estimate = match (conv, r.and_then(|r| r.kbps)) {
                (Some(c), _) => (t.duration * c.bytes_per_sec() as f64) as u64,
                (None, Some(kbps)) => (t.duration * kbps as f64 * 125.0) as u64,
                (None, None) => size,
            };
            todo.push(Job { track: t, rel: rel.clone(), size, mtime, conv: *conv, remote: r, key, estimate });
        }
    }
    // Files a previous sync put there that aren't wanted now: with "remove
    // unselected", all of them; otherwise only those of tracks that are still
    // chosen but go to a new path (converted to another format, say), so
    // there are never two copies of one track.
    let chosen: HashSet<i64> = tracks.iter().map(|t| t.id).collect();
    let stale: Vec<String> = m
        .files
        .iter()
        .filter(|(k, e)| {
            !wanted.contains(k.as_str())
                && !offline_tracks.contains_key(&e.track_id)
                && (p.remove_unselected || chosen.contains(&e.track_id))
        })
        .map(|(k, _)| k.clone())
        .collect();

    // Enough room? Files being replaced and removed free up their space.
    let need: u64 = todo.iter().map(|j| j.estimate).sum();
    let freed: u64 = todo
        .iter()
        .map(|j| &j.rel)
        .chain(stale.iter())
        .filter(|rel| m.files.contains_key(*rel))
        .filter_map(|rel| fs::metadata(native(&dest, rel)).ok().map(|md| md.len()))
        .sum();
    let free = fs2::available_space(&dest).unwrap_or(u64::MAX);
    if need > free.saturating_add(freed) {
        bail!(
            "Not enough space: this sync needs {:.1} GB more and {:.1} GB is free. Choose fewer playlists, or turn on removing files no longer chosen.",
            need.saturating_sub(freed) as f64 / 1e9,
            free as f64 / 1e9
        );
    }

    // Remove first, to make room.
    for rel in &stale {
        let path = native(&dest, rel);
        if !inside(&dest, &path) {
            m.files.remove(rel);
            continue;
        }
        match fs::remove_file(&path) {
            Ok(()) => report.removed += 1,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                report.failed.push(format!("{}: {e}", path.display()));
                continue;
            }
        }
        m.files.remove(rel);
        prune_dirs(&dest, rel);
    }
    save_manifest(&dest, &m)?;

    // Copy and convert. Converting is slow and uses one core per file, so
    // those run several at a time; plain copies go one by one, which is
    // what flash drives and players cope with best.
    let total = todo.len();
    let workers = if todo.iter().any(|j| j.conv.is_some()) {
        std::thread::available_parallelism().map_or(2, |n| n.get().saturating_sub(1).max(1))
    } else {
        1
    };
    let next = std::sync::atomic::AtomicUsize::new(0);
    let (tx, rx) = std::sync::mpsc::channel::<(usize, Result<u64>)>();
    progress(Progress { done: 0, total, current: todo.first().map(|j| j.rel.clone()).unwrap_or_default() });
    std::thread::scope(|scope| -> Result<()> {
        for _ in 0..workers.min(total) {
            let (tx, next, todo, dest) = (tx.clone(), &next, &todo, &dest);
            scope.spawn(move || {
                loop {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    let Some(job) = todo.get(i) else { break };
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    if tx.send((i, write_one(dest, job, cancel))).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        let mut last_save = Instant::now();
        for (done, (i, result)) in rx.iter().enumerate() {
            let job = &todo[i];
            match result {
                Ok(bytes) => {
                    report.copied += 1;
                    report.bytes_copied += bytes;
                    let out_size = (job.conv.is_some() || job.remote.is_some()).then_some(bytes);
                    m.files.insert(
                        job.rel.clone(),
                        Entry { track_id: job.track.id, size: job.size, mtime: job.mtime, conv: job.key.clone(), out_size },
                    );
                }
                Err(_) if cancel.load(Ordering::Relaxed) => report.cancelled = true,
                Err(e) => report.failed.push(format!("{}: {e:#}", job.track.path)),
            }
            progress(Progress { done: done + 1, total, current: job.rel.clone() });
            if (done + 1) % SAVE_EVERY == 0 || last_save.elapsed().as_secs() >= 5 {
                save_manifest(&dest, &m)?;
                last_save = Instant::now();
            }
        }
        Ok(())
    })?;
    report.cancelled |= cancel.load(Ordering::Relaxed);
    progress(Progress { done: total, total, current: String::new() });

    // Playlists, with the files that made it onto the device.
    if !report.cancelled {
        let mut by_id: HashMap<i64, (&Track, &str)> =
            tracks.iter().zip(&paths).map(|(t, rel)| (t.id, (t, rel.as_str()))).collect();
        for (rel, e) in &m.files {
            if let Some(t) = offline_tracks.get(&e.track_id) {
                by_id.entry(t.id).or_insert((t, rel.as_str()));
            }
        }
        let mut written = Vec::new();
        for (name, ids) in &lists {
            let entries: Vec<(&Track, &str)> = ids
                .iter()
                .map(|id| twins.get(id).unwrap_or(id))
                .filter_map(|id| by_id.get(id).copied())
                .filter(|(_, rel)| m.files.contains_key(*rel))
                .collect();
            match write_playlist(&dest, name, &entries) {
                Ok(rel) => written.push(rel),
                Err(e) => report.failed.push(format!("playlist {name}: {e:#}")),
            }
        }
        for old in m.playlists.iter().filter(|p| !written.contains(p)) {
            let path = native(&dest, old);
            if inside(&dest, &path) {
                let _ = fs::remove_file(path);
            }
        }
        report.playlists = written.len();
        m.playlists = written;
    }
    save_manifest(&dest, &m)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_fat_safe() {
        assert_eq!(safe_name("AC/DC: Live?", "x"), "AC_DC_ Live_");
        assert_eq!(safe_name("  Dots...  ", "x"), "Dots");
        assert_eq!(safe_name("", "Unknown"), "Unknown");
        assert_eq!(safe_name("CON", "x"), "_CON");
        assert_eq!(safe_name("com1.txt", "x"), "_com1.txt");
        assert_eq!(safe_name("Console", "x"), "Console");
        assert_eq!(safe_name(&"é".repeat(200), "x").chars().count(), MAX_NAME);
    }

    #[test]
    fn layout_and_collisions() {
        let t = |path: &str, title: &str, no: Option<u32>, disc: Option<u32>| Track {
            path: path.into(),
            title: title.into(),
            artist: "Feat Artist".into(),
            album_artist: "Band".into(),
            album: "Album".into(),
            track_no: no,
            disc_no: disc,
            ..Default::default()
        };
        let tracks = [
            t("/a/x.FLAC", "Song", Some(1), Some(1)),
            t("/a/y.flac", "song", Some(1), Some(1)),
            t("/a/z.mp3", "", None, Some(2)),
        ];
        let paths = assign_paths(&tracks, &[None, None, None]);
        assert_eq!(paths, ["Band/Album/01 Song.flac", "Band/Album/01 song (2).flac", "Band/Album/2-z.mp3"]);
    }

    #[test]
    fn server_songs_with_a_local_file_arent_downloaded() {
        let t = |id: i64, title: &str, duration: f64| Track { id, title: title.into(), artist: "MJ".into(), duration, ..Default::default() };
        let tracks = [t(1, "Bad", 247.1), t(2, "bad", 247.0), t(3, "Speed Demon", 241.0), t(4, "Bad", 300.0)];
        let twins = server_twins(&tracks, &|id| id != 1);
        assert_eq!(twins.get(&2), Some(&1));
        assert_eq!(twins.len(), 1);
    }

    fn setup(name: &str) -> (PathBuf, Connection, Vec<i64>) {
        let root = std::env::temp_dir().join(format!("hc-sync-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("music")).unwrap();
        fs::create_dir_all(root.join("stick")).unwrap();
        let conn = Connection::open_in_memory().unwrap();
        db::migrate(&conn).unwrap();
        let mut ids = Vec::new();
        for (i, title) in ["One", "Two", "Three"].iter().enumerate() {
            let path = root.join("music").join(format!("{title}.mp3"));
            fs::write(&path, vec![i as u8; 1000 + i]).unwrap();
            let t = Track {
                path: path.to_string_lossy().into(),
                title: title.to_string(),
                artist: "Artist".into(),
                album: "Album".into(),
                track_no: Some(i as u32 + 1),
                duration: 200.0,
                mtime: crate::meta::file_mtime(&path),
                ..Default::default()
            };
            ids.push(db::upsert_track(&conn, &t).unwrap());
        }
        (root, conn, ids)
    }

    fn playlist(conn: &mut Connection, name: &str, ids: &[i64]) -> i64 {
        conn.execute("INSERT INTO playlists (name, kind, created) VALUES (?1, 'manual', 0)", [name]).unwrap();
        let id = conn.last_insert_rowid();
        db::set_playlist_track_ids(conn, id, ids).unwrap();
        id
    }

    fn sync(conn: &Connection, p: &Profile) -> Report {
        let resolve = |id| db::manual_playlist_track_ids(conn, id);
        run(conn, p, &resolve, &|_| {}, &AtomicBool::new(false)).unwrap()
    }

    #[test]
    fn copies_only_changes_and_removes_only_its_own_files() {
        let (root, mut conn, ids) = setup("basic");
        let stick = root.join("stick");
        fs::write(stick.join("my notes.txt"), "mine").unwrap();
        let road = playlist(&mut conn, "Road: Trip", &ids[..2]);
        let mut p = Profile { dest: stick.to_string_lossy().into(), whole_library: false, playlists: vec![road], remove_unselected: true, convert: None, ..Default::default() };

        let r = sync(&conn, &p);
        assert_eq!((r.copied, r.unchanged, r.removed, r.playlists), (2, 0, 0, 1), "{r:?}");
        assert_eq!(fs::read(stick.join("Artist/Album/01 One.mp3")).unwrap().len(), 1000);
        let m3u = fs::read_to_string(stick.join("Road_ Trip.m3u8")).unwrap();
        assert!(m3u.contains("\nArtist/Album/01 One.mp3\n") && m3u.contains("Artist/Album/02 Two.mp3"), "{m3u}");

        // Nothing changed: nothing copied.
        let r = sync(&conn, &p);
        assert_eq!((r.copied, r.unchanged), (0, 2), "{r:?}");

        // A changed source file is copied again.
        let one = root.join("music/One.mp3");
        fs::write(&one, vec![9u8; 1500]).unwrap();
        conn.execute("UPDATE tracks SET mtime = ?2 WHERE id = ?1", rusqlite::params![ids[0], crate::meta::file_mtime(&one)]).unwrap();
        let r = sync(&conn, &p);
        assert_eq!((r.copied, r.unchanged), (1, 1), "{r:?}");
        assert_eq!(fs::read(stick.join("Artist/Album/01 One.mp3")).unwrap().len(), 1500);

        // A different playlist: the old files and playlist go, the user's file stays.
        p.playlists = vec![playlist(&mut conn, "Third", &ids[2..])];
        let r = sync(&conn, &p);
        assert_eq!((r.copied, r.removed, r.playlists), (1, 2, 1), "{r:?}");
        assert!(!stick.join("Artist/Album/01 One.mp3").exists());
        assert!(!stick.join("Road_ Trip.m3u8").exists());
        assert!(stick.join("Artist/Album/03 Three.mp3").exists());
        assert_eq!(fs::read_to_string(stick.join("my notes.txt")).unwrap(), "mine");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn inbox_tracks_stay_off_the_device() {
        let (root, mut conn, ids) = setup("inbox");
        let stick = root.join("stick");
        conn.execute("UPDATE tracks SET inbox = 1 WHERE id = ?1", [ids[1]]).unwrap();
        let mix = playlist(&mut conn, "Mix", &ids);
        let p = Profile { dest: stick.to_string_lossy().into(), whole_library: true, playlists: vec![mix], remove_unselected: true, convert: None, ..Default::default() };
        let r = sync(&conn, &p);
        assert_eq!(r.copied, 2, "{r:?}");
        assert!(!stick.join("Artist/Album/02 Two.mp3").exists());
        assert!(!fs::read_to_string(stick.join("Mix.m3u8")).unwrap().contains("Two"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn converts_lossless_files_and_follows_a_new_format() {
        let (root, mut conn, ids) = setup("convert");
        let stick = root.join("stick");
        let wav = root.join("music/Wave.wav");
        crate::kaseki::tests::write_wav(&wav, 44_100, 44_100, |i| ((i % 100) as i16 - 50) * 300);
        let t = Track {
            path: wav.to_string_lossy().into(),
            title: "Wave".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            track_no: Some(4),
            duration: 1.0,
            format: "WAV".into(),
            bit_depth: Some(16),
            sample_rate: Some(44_100),
            mtime: crate::meta::file_mtime(&wav),
            ..Default::default()
        };
        let wave = db::upsert_track(&conn, &t).unwrap();
        let list = playlist(&mut conn, "Mix", &[ids[0], wave]);
        let mp3 = Convert { format: convert::Format::Mp3, quality: convert::Quality::High };
        let mut p = Profile {
            dest: stick.to_string_lossy().into(),
            whole_library: true,
            playlists: vec![list],
            remove_unselected: false,
            convert: Some(mp3),
            ..Default::default()
        };

        // The WAV becomes an MP3; the (lossy) MP3s are copied as they are.
        let r = sync(&conn, &p);
        assert_eq!((r.copied, r.failed.len()), (4, 0), "{r:?}");
        assert!(stick.join("Artist/Album/04 Wave.mp3").exists());
        assert_eq!(fs::read(stick.join("Artist/Album/01 One.mp3")).unwrap().len(), 1000);
        let m3u = fs::read_to_string(stick.join("Mix.m3u8")).unwrap();
        assert!(m3u.contains("Artist/Album/04 Wave.mp3"), "{m3u}");

        // Nothing changed: nothing converted again.
        let r = sync(&conn, &p);
        assert_eq!((r.copied, r.unchanged), (0, 4), "{r:?}");

        // Another format: converted again, and the old file goes even without
        // "remove unselected", so the track isn't on the drive twice.
        p.convert = Some(Convert { format: convert::Format::Vorbis, quality: convert::Quality::Smaller });
        let r = sync(&conn, &p);
        assert_eq!((r.copied, r.unchanged, r.removed), (1, 3, 1), "{r:?}");
        assert!(stick.join("Artist/Album/04 Wave.ogg").exists());
        assert!(!stick.join("Artist/Album/04 Wave.mp3").exists());
        assert!(fs::read_to_string(stick.join("Mix.m3u8")).unwrap().contains("Artist/Album/04 Wave.ogg"));

        // Back to plain copying: the WAV itself goes on the drive.
        p.convert = None;
        let r = sync(&conn, &p);
        assert_eq!((r.copied, r.removed), (1, 1), "{r:?}");
        assert!(stick.join("Artist/Album/04 Wave.wav").exists());
        let _ = fs::remove_dir_all(&root);
    }

    /// Sync real files through a format, to check the results with other tools:
    /// HONEYCOMB_CONVERT_SRC=dir HONEYCOMB_CONVERT_DEST=dir HONEYCOMB_CONVERT_FORMAT=mp3 \
    ///   cargo test --lib real_conversion -- --ignored --nocapture
    #[test]
    #[ignore]
    fn real_conversion() {
        let src = std::env::var("HONEYCOMB_CONVERT_SRC").expect("HONEYCOMB_CONVERT_SRC");
        let dest = std::env::var("HONEYCOMB_CONVERT_DEST").expect("HONEYCOMB_CONVERT_DEST");
        let format: convert::Format =
            serde_json::from_value(serde_json::json!(std::env::var("HONEYCOMB_CONVERT_FORMAT").unwrap())).unwrap();
        let conn = Connection::open_in_memory().unwrap();
        db::migrate(&conn).unwrap();
        for e in walkdir::WalkDir::new(&src).into_iter().filter_map(|e| e.ok()).filter(|e| e.file_type().is_file()) {
            if let Ok(t) = crate::meta::read_track(e.path()) {
                db::upsert_track(&conn, &t).unwrap();
            }
        }
        let c = Convert { format, quality: convert::Quality::High };
        let p = Profile { dest, whole_library: true, playlists: vec![], remove_unselected: false, convert: Some(c), ..Default::default() };
        let started = Instant::now();
        let r = sync(&conn, &p);
        println!("{r:?} in {:.1} s", started.elapsed().as_secs_f64());
        assert!(r.failed.is_empty());
    }

    #[test]
    fn never_overwrites_a_file_it_did_not_write() {
        let (root, conn, _) = setup("theirs");
        let stick = root.join("stick");
        fs::create_dir_all(stick.join("Artist/Album")).unwrap();
        fs::write(stick.join("Artist/Album/01 One.mp3"), "someone else's").unwrap();
        let p = Profile { dest: stick.to_string_lossy().into(), whole_library: true, playlists: vec![], remove_unselected: true, convert: None, ..Default::default() };
        let r = sync(&conn, &p);
        assert_eq!(r.copied, 2);
        assert_eq!(r.failed.len(), 1, "{r:?}");
        assert_eq!(fs::read_to_string(stick.join("Artist/Album/01 One.mp3")).unwrap(), "someone else's");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cancelling_leaves_no_partial_files() {
        let (root, conn, _) = setup("cancel");
        let stick = root.join("stick");
        let p = Profile { dest: stick.to_string_lossy().into(), whole_library: true, playlists: vec![], remove_unselected: false, convert: None, ..Default::default() };
        let cancel = AtomicBool::new(true);
        let resolve = |id| db::manual_playlist_track_ids(&conn, id);
        let r = run(&conn, &p, &resolve, &|_| {}, &cancel).unwrap();
        assert!(r.cancelled && r.copied == 0);
        let leftovers: Vec<_> = walkdir::WalkDir::new(&stick)
            .into_iter()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().to_string_lossy().ends_with(".part"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_tampered_manifest_cannot_reach_outside() {
        let (root, mut conn, ids) = setup("tampered");
        let stick = root.join("stick");
        let outside = root.join("outside.txt");
        let elsewhere = root.join("elsewhere.m3u8");
        fs::write(&outside, "keep me").unwrap();
        fs::write(&elsewhere, "keep me too").unwrap();
        // A manifest someone edited on the drive.
        let manifest = serde_json::json!({
            "files": {
                "../outside.txt": { "trackId": 1, "size": 7, "mtime": 0 },
                "Artist/../../outside.txt": { "trackId": 1, "size": 7, "mtime": 0 },
                "..\\outside.txt": { "trackId": 1, "size": 7, "mtime": 0 },
            },
            "playlists": [elsewhere.to_string_lossy(), "../elsewhere.m3u8"],
        });
        fs::write(stick.join(MANIFEST), manifest.to_string()).unwrap();
        let only = playlist(&mut conn, "Only", &ids[..1]);
        let p = Profile { dest: stick.to_string_lossy().into(), whole_library: false, playlists: vec![only], remove_unselected: true, convert: None, ..Default::default() };
        let r = sync(&conn, &p);
        assert_eq!((r.copied, r.removed), (1, 0), "{r:?}");
        assert_eq!(fs::read_to_string(&outside).unwrap(), "keep me");
        assert_eq!(fs::read_to_string(&elsewhere).unwrap(), "keep me too");
        let _ = fs::remove_dir_all(&root);
    }

    /// A folder on the drive that links elsewhere is never written through
    /// or deleted through.
    #[cfg(unix)]
    #[test]
    fn symlinked_folders_on_the_drive_are_not_followed() {
        let (root, conn, _) = setup("symlink");
        let stick = root.join("stick");
        let victim = root.join("victim");
        fs::create_dir_all(victim.join("Album")).unwrap();
        fs::write(victim.join("Album/01 One.mp3"), vec![0u8; 1000]).unwrap();
        std::os::unix::fs::symlink(&victim, stick.join("Artist")).unwrap();
        let manifest = serde_json::json!({
            "files": { "Artist/Album/01 One.mp3": { "trackId": 999, "size": 1000, "mtime": 0 } },
        });
        fs::write(stick.join(MANIFEST), manifest.to_string()).unwrap();
        let p = Profile { dest: stick.to_string_lossy().into(), whole_library: false, playlists: vec![], remove_unselected: true, convert: None, ..Default::default() };
        // Nothing chosen: the manifest's file is "stale" and would be removed.
        let r = sync(&conn, &p);
        assert_eq!(r.removed, 0, "{r:?}");
        assert!(victim.join("Album/01 One.mp3").exists());
        // Syncing the library doesn't write through the link either.
        let p = Profile { whole_library: true, ..p };
        let r = sync(&conn, &p);
        assert!(r.failed.iter().any(|f| f.contains("outside the destination")), "{r:?}");
        assert_eq!(fs::read(victim.join("Album/01 One.mp3")).unwrap(), vec![0u8; 1000]);
        let _ = fs::remove_dir_all(&root);
    }

    /// The same when the linked folder doesn't have the album folder yet, and
    /// for a `.part` file on the drive that links to a file elsewhere.
    #[cfg(unix)]
    #[test]
    fn links_planted_before_the_first_sync_are_not_followed() {
        let (root, conn, _) = setup("planted");
        let stick = root.join("stick");
        let victim = root.join("victim");
        fs::create_dir_all(&victim).unwrap();
        std::os::unix::fs::symlink(&victim, stick.join("Artist")).unwrap();
        let p = Profile { dest: stick.to_string_lossy().into(), whole_library: true, ..Default::default() };
        let r = sync(&conn, &p);
        assert!(r.failed.iter().any(|f| f.contains("outside the destination")), "{r:?}");
        assert_eq!(fs::read_dir(&victim).unwrap().count(), 0, "nothing is created through the link");

        fs::remove_file(stick.join("Artist")).unwrap();
        fs::create_dir_all(stick.join("Artist/Album")).unwrap();
        let precious = victim.join("precious.txt");
        fs::write(&precious, b"keep me").unwrap();
        std::os::unix::fs::symlink(&precious, stick.join("Artist/Album/01 One.mp3.part")).unwrap();
        let r = sync(&conn, &p);
        assert!(r.failed.is_empty(), "{r:?}");
        assert_eq!(fs::read(&precious).unwrap(), b"keep me");
        assert_eq!(fs::read(stick.join("Artist/Album/01 One.mp3")).unwrap().len(), 1000);
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn manifest_and_playlists_replace_links_instead_of_following_them() {
        let (root, conn, _) = setup("planted-links");
        let stick = root.join("stick");
        fs::create_dir_all(&stick).unwrap();
        let precious = root.join("precious.txt");
        fs::write(&precious, b"keep me").unwrap();
        std::os::unix::fs::symlink(&precious, stick.join(MANIFEST)).unwrap();
        std::os::unix::fs::symlink(&precious, stick.join(format!("{MANIFEST}.part"))).unwrap();
        let p = Profile { dest: stick.to_string_lossy().into(), whole_library: true, ..Default::default() };
        let r = sync(&conn, &p);
        assert!(r.failed.is_empty(), "{r:?}");
        assert_eq!(fs::read(&precious).unwrap(), b"keep me");
        assert!(!fs::symlink_metadata(stick.join(MANIFEST)).unwrap().is_symlink());

        std::os::unix::fs::symlink(&precious, stick.join("Mix.m3u8")).unwrap();
        write_playlist(&stick, "Mix", &[]).unwrap();
        assert_eq!(fs::read(&precious).unwrap(), b"keep me");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn artists_and_albums_pick_their_tracks() {
        let (root, conn, ids) = setup("artists");
        let add = |path: &str, artist: &str, album_artist: &str, album: &str| {
            let t = Track { path: path.into(), artist: artist.into(), album_artist: album_artist.into(), album: album.into(), ..Default::default() };
            db::upsert_track(&conn, &t).unwrap()
        };
        let feat = add("/m/feat.mp3", "Guest", "Band", "Live"); // counts as Band's
        let other = add("/m/other.mp3", "Band", "", "Other");
        let same_name = add("/m/same.mp3", "Someone Else", "", "Album");
        let waiting = add("/m/new.mp3", "Band", "", "Live");
        conn.execute("UPDATE tracks SET inbox = 1 WHERE id = ?1", [waiting]).unwrap();
        let picked = |p: &Profile| {
            let resolve = |id| db::manual_playlist_track_ids(&conn, id);
            let mut got: Vec<i64> = selection(&conn, p, &resolve).unwrap().0.iter().map(|t| t.id).collect();
            got.sort();
            got
        };

        let p = Profile { artists: vec!["Band".into()], ..Default::default() };
        assert_eq!(picked(&p), [feat, other], "by album artist first; Inbox tracks stay off");
        let p = Profile { albums: vec![AlbumPick { artist: "Artist".into(), album: "Album".into() }], ..Default::default() };
        assert_eq!(picked(&p), ids, "an album isn't mixed up with another artist's album of the same name");
        assert!(!picked(&p).contains(&same_name));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn reads_plays_back_from_rockbox() {
        let (root, conn, ids) = setup("rockbox");
        let player = root.join("stick");
        fs::create_dir_all(player.join(".rockbox")).unwrap();
        let music = player.join("Music");
        fs::create_dir_all(&music).unwrap();
        let p = Profile { dest: music.to_string_lossy().into(), whole_library: true, playlists: vec![], remove_unselected: false, convert: None, ..Default::default() };
        sync(&conn, &p);

        let log = player.join(".rockbox/playback.log");
        fs::write(
            &log,
            "# Rockbox playback log\n\
             1700000000:200000:200000:/Music/Artist/Album/01 One.mp3\n\
             1700000500:10000:200000:/Music/Artist/Album/02 Two.mp3\n\
             1700001000:150000:200000:/music/artist/album/01 one.mp3\n\
             1700002000:150000:200000:/Music/Other/Not synced.mp3\n",
        )
        .unwrap();
        let r = sync(&conn, &p);
        assert_eq!(r.plays_imported, 2, "skipped Two (10 s of 200) and the unknown file");
        assert_eq!(
            r.plays,
            vec![
                DevicePlay { track_id: ids[0], played_at: 1700000000 },
                DevicePlay { track_id: ids[0], played_at: 1700001000 },
            ]
        );
        let one = db::track_by_id(&conn, ids[0]).unwrap().unwrap();
        assert_eq!((one.play_count, one.last_played), (2, Some(1700001000)));
        assert_eq!(db::track_by_id(&conn, ids[1]).unwrap().unwrap().play_count, 0);

        // The same lines aren't counted twice; new ones are.
        let r = sync(&conn, &p);
        assert_eq!(r.plays_imported, 0);
        assert!(r.plays.is_empty());
        let mut f = fs::OpenOptions::new().append(true).open(&log).unwrap();
        writeln!(f, "1700003000:120000:200000:/Music/Artist/Album/02 Two.mp3").unwrap();
        let r = sync(&conn, &p);
        assert_eq!(r.plays_imported, 1);
        assert_eq!(r.plays, vec![DevicePlay { track_id: ids[1], played_at: 1700003000 }]);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rockbox_plays_apply_clock_offset() {
        let old: Profile = serde_json::from_str(r#"{"dest":"/x","wholeLibrary":true,"playlists":[],"removeUnselected":false}"#).unwrap();
        assert_eq!((old.rockbox_offset_min, old.local_offset_min), (None, 0));

        let (root, conn, ids) = setup("rockbox-offset");
        let player = root.join("stick");
        fs::create_dir_all(player.join(".rockbox")).unwrap();
        let music = player.join("Music");
        fs::create_dir_all(&music).unwrap();
        let mut p = Profile {
            dest: music.to_string_lossy().into(),
            whole_library: true,
            rockbox_offset_min: Some(120),
            local_offset_min: -300,
            ..Default::default()
        };
        sync(&conn, &p);

        let log = player.join(".rockbox/playback.log");
        fs::write(&log, "1700000000:200000:200000:/Music/Artist/Album/01 One.mp3\n").unwrap();
        let r = sync(&conn, &p);
        assert_eq!(r.plays_imported, 1);
        assert_eq!(r.plays, vec![DevicePlay { track_id: ids[0], played_at: 1699992800 }]);
        assert_eq!(db::track_by_id(&conn, ids[0]).unwrap().unwrap().last_played, Some(1699992800));

        // Same line isn't returned again on the next sync.
        let r = sync(&conn, &p);
        assert_eq!(r.plays_imported, 0);
        assert!(r.plays.is_empty());

        // With rockbox_offset_min None, local_offset_min (-300) shifts the other way.
        p.rockbox_offset_min = None;
        let mut f = fs::OpenOptions::new().append(true).open(&log).unwrap();
        writeln!(f, "1700000000:200000:200000:/Music/Artist/Album/02 Two.mp3").unwrap();
        let r = sync(&conn, &p);
        assert_eq!(r.plays_imported, 1);
        assert_eq!(r.plays, vec![DevicePlay { track_id: ids[1], played_at: 1700018000 }]);
        assert_eq!(db::track_by_id(&conn, ids[1]).unwrap().unwrap().last_played, Some(1700018000));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn server_twins_in_playlists_map_to_local_file() {
        let t = |id: i64, title: &str, duration: f64| Track { id, title: title.into(), artist: "MJ".into(), duration, ..Default::default() };
        let tracks = [t(1, "Bad", 247.1), t(2, "bad", 247.0)];
        let twins = server_twins(&tracks, &|id| id == 2);
        assert_eq!(twins.get(&2), Some(&1));
        let paths = vec!["MJ/Album/01 Bad.mp3".to_string()];
        let filtered_tracks: Vec<Track> = tracks.into_iter().filter(|t| !twins.contains_key(&t.id)).collect();
        let by_id: HashMap<i64, (&Track, &str)> =
            filtered_tracks.iter().zip(&paths).map(|(t, rel)| (t.id, (t, rel.as_str()))).collect();
        let playlist_ids = vec![2]; // playlist contains the remote twin id
        let entries: Vec<(&Track, &str)> = playlist_ids
            .iter()
            .map(|id| twins.get(id).unwrap_or(id))
            .filter_map(|id| by_id.get(id).copied())
            .collect();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].1, "MJ/Album/01 Bad.mp3");
    }

    #[test]
    fn prune_dirs_cleans_metadata_files() {
        let root = std::env::temp_dir().join(format!("hc-prune-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let sub = root.join("Artist").join("Album");
        fs::create_dir_all(&sub).unwrap();
        let ds_store = sub.join(".DS_Store");
        fs::write(&ds_store, b"macOS metadata").unwrap();
        prune_dirs(&root, "Artist/Album/file.mp3");
        assert!(!sub.exists());
        assert!(!root.join("Artist").exists());
        assert!(root.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn offline_server_keeps_previously_synced_tracks_and_playlists() {
        let (root, mut conn, ids) = setup("offline-server");
        let stick = root.join("stick");
        crate::mirror::migrate(&conn).unwrap();
        // Server on an unreachable port.
        conn.execute("INSERT INTO sources (id, name, url, username) VALUES (99, 'Away', 'http://127.0.0.1:9', 'u')", []).unwrap();
        crate::secrets::set(&conn, "secret.server.99.password", "pw").unwrap();
        let remote_t = Track {
            path: crate::mirror::path_for(99, "s1"),
            title: "Remote Song".into(),
            artist: "Remote Artist".into(),
            album: "Remote Album".into(),
            track_no: Some(1),
            duration: 180.0,
            ..Default::default()
        };
        let rid = db::upsert_track(&conn, &remote_t).unwrap();
        conn.execute(
            "INSERT INTO remote_tracks (track_id, source_id, remote_id, suffix, size) VALUES (?1, 99, 's1', 'flac', 1234)",
            [rid],
        )
        .unwrap();
        // Pretend the remote song was synced to the device on an earlier run.
        let rel = "Remote Artist/Remote Album/01 Remote Song.flac";
        let synced = native(&stick, rel);
        fs::create_dir_all(synced.parent().unwrap()).unwrap();
        fs::write(&synced, vec![42u8; 1234]).unwrap();
        let mut m = Manifest::default();
        m.files.insert(rel.into(), Entry { track_id: rid, size: 1234, mtime: 0, conv: "server".into(), out_size: Some(1234) });
        save_manifest(&stick, &m).unwrap();

        let mix = playlist(&mut conn, "Mix", &[ids[0], rid]);
        let p = Profile {
            dest: stick.to_string_lossy().into(),
            whole_library: false,
            playlists: vec![mix],
            remove_unselected: true,
            ..Default::default()
        };
        let r = sync(&conn, &p);
        assert_eq!(r.removed, 0, "offline server tracks must not be deleted: {r:?}");
        assert!(synced.is_file(), "previously synced file stays on device");
        assert!(load_manifest(&stick).files.contains_key(rel), "manifest keeps the offline track");
        let m3u = fs::read_to_string(stick.join("Mix.m3u8")).unwrap();
        assert!(m3u.contains(rel), "playlist keeps the offline track: {m3u}");
        let _ = fs::remove_dir_all(&root);
    }
}
