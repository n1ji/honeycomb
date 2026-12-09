//! Background library scanning.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use anyhow::Result;
use serde::Serialize;
use tauri::{AppHandle, Emitter};
use walkdir::WalkDir;

use crate::{db, meta};

/// Rows written per transaction.
const BATCH: usize = 200;
/// Longest the scanner waits for the next file with a transaction open. Slow
/// files would otherwise keep the write lock for many seconds, past what the
/// player waits to save a play.
const BATCH_TIME: std::time::Duration = std::time::Duration::from_millis(250);

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Progress {
    done: usize,
    total: usize,
    current: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Finished {
    pub added_or_updated: usize,
    pub removed: usize,
    pub errors: usize,
    pub inboxed: usize,
    /// Library folders that couldn't be read (a drive that isn't plugged in,
    /// a share that's offline). Their tracks are kept as they are.
    pub unreachable: Vec<String>,
}

/// Scan every library folder on a background thread. Unchanged files (same
/// mtime) are skipped; files that disappeared are removed from the library.
pub fn spawn_scan(app: AppHandle, db_path: PathBuf, scanning: Arc<AtomicBool>) {
    if scanning.swap(true, Ordering::SeqCst) {
        // The running scan may already be past what changed (a folder added
        // or removed meanwhile), so it's followed by another.
        AGAIN.store(true, Ordering::SeqCst);
        return;
    }
    std::thread::spawn(move || {
        run_until_settled(&scanning, &AGAIN, || {
            let progress = |p: Progress| {
                let _ = app.emit("scan-progress", p);
            };
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| scan(&db_path, &progress)));
            match result {
                Ok(Ok(f)) => {
                    let _ = app.emit("scan-finished", f);
                }
                Ok(Err(e)) => {
                    let _ = app.emit("scan-error", e.to_string());
                }
                Err(_) => {
                    let _ = app.emit("scan-error", "the scanner crashed".to_string());
                }
            }
        });
    });
}

/// A scan was asked for while one was running.
static AGAIN: AtomicBool = AtomicBool::new(false);

/// Run `once`, then again for as long as another run was asked for in the
/// meantime. `scanning` is set on entry and cleared when this returns, unless
/// a scan started elsewhere has taken over.
fn run_until_settled(scanning: &AtomicBool, again: &AtomicBool, mut once: impl FnMut()) {
    loop {
        // Requests from before this run starts are covered by it.
        again.store(false, Ordering::SeqCst);
        once();
        scanning.store(false, Ordering::SeqCst);
        if !again.swap(false, Ordering::SeqCst) || scanning.swap(true, Ordering::SeqCst) {
            return;
        }
    }
}

pub(crate) fn scan(db_path: &Path, progress: &dyn Fn(Progress)) -> Result<Finished> {
    let started = std::time::Instant::now();
    let conn = db::open(db_path)?;
    let folders = db::folders(&conn)?;
    let established: Vec<PathBuf> = db::scanned_folders(&conn)?.into_iter().map(PathBuf::from).collect();

    let ignored: HashSet<String> = db::ignored(&conn)?.into_iter().map(|(p, _)| p).collect();
    let known: HashMap<String, i64> = {
        let mut stmt = conn.prepare("SELECT path, mtime FROM tracks WHERE path NOT LIKE 'subsonic://%'")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };

    // Not finding a file only means it's gone if its folder could be read.
    // Folders (and subfolders) that couldn't are collected here, and nothing
    // under them is dropped from the library.
    let mut unreachable: Vec<PathBuf> = Vec::new();
    let mut files: Vec<PathBuf> = Vec::new();
    let mut synced: Vec<PathBuf> = Vec::new();
    for folder in &folders {
        let root = Path::new(folder);
        // A drive that isn't plugged in, or a share that's offline.
        if std::fs::read_dir(root).is_err() {
            unreachable.push(root.to_path_buf());
            continue;
        }
        let mut found = 0;
        for entry in WalkDir::new(root).follow_links(true) {
            match entry {
                Ok(e) if e.file_name() == crate::sync::MANIFEST => synced.extend(e.path().parent().map(crate::sync::synced_files).unwrap_or_default()),
                Ok(e) if e.file_type().is_file() && meta::is_audio(e.path()) => {
                    found += 1;
                    let p = e.into_path();
                    if !ignored.contains(p.to_string_lossy().as_ref()) {
                        files.push(p);
                    }
                }
                Ok(_) => {}
                // A subfolder that can't be opened (no permission, a failing disk).
                Err(e) => unreachable.extend(e.path().map(Path::to_path_buf)),
            }
        }
        // An empty folder that used to hold music is far more often a mount
        // point with nothing mounted on it (Linux leaves those in place) than
        // a collection deleted to the last file.
        if found == 0 && known.keys().any(|p| Path::new(p).starts_with(root)) {
            unreachable.push(root.to_path_buf());
        }
    }
    // Copies a sync wrote are the library's own songs again, not new ones.
    if !synced.is_empty() {
        let synced: HashSet<PathBuf> = synced.into_iter().collect();
        files.retain(|f| !synced.contains(f));
    }
    let kept = |p: &str| unreachable.iter().any(|u| Path::new(p).starts_with(u));

    // Files that failed before are skipped until their mtime changes.
    let unreadable: HashMap<String, i64> = {
        let mut stmt = conn.prepare("SELECT path, mtime FROM unreadable")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };

    let walked = started.elapsed();
    let total = files.len();
    let seen: HashSet<String> = files.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    let todo: Vec<&PathBuf> = files
        .iter()
        .filter(|p| {
            let (path, mtime) = (p.to_string_lossy(), meta::file_mtime(p));
            known.get(path.as_ref()) != Some(&mtime) && unreadable.get(path.as_ref()) != Some(&mtime)
        })
        .collect();

    // Reading tags is the slow part, so it runs on several threads while this
    // thread writes results to the database in batches.
    let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 8);
    let next = AtomicUsize::new(0);
    let dir_art: Mutex<HashMap<PathBuf, bool>> = Mutex::new(HashMap::new());
    let mut changed = 0;
    let mut errors = 0;
    let mut inboxed = 0;
    // Rows first inserted by this scan, and whether they went to the inbox.
    let mut fresh: Vec<(i64, bool)> = Vec::new();

    std::thread::scope(|s| -> Result<()> {
        let (tx, rx) = mpsc::sync_channel(256);
        for _ in 0..workers {
            let tx = tx.clone();
            let (todo, next, dir_art) = (&todo, &next, &dir_art);
            s.spawn(move || {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(path) = todo.get(i) else { break };
                    let has_folder_art = |p: &Path| {
                        let dir = p.parent().map(Path::to_path_buf).unwrap_or_default();
                        if let Some(&v) = dir_art.lock().unwrap().get(&dir) {
                            return v;
                        }
                        let v = meta::folder_art(p).is_some();
                        dir_art.lock().unwrap().insert(dir, v);
                        v
                    };
                    let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        meta::read_track_with(path, &has_folder_art)
                    }));
                    let result = match read {
                        Ok(r) => r.map_err(|e| why_unreadable(path, &e)),
                        Err(_) => Err("The tag reader crashed on this file".to_string()),
                    };
                    if tx.send((path.to_string_lossy().into_owned(), result)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);

        let mut write_time = std::time::Duration::ZERO;
        let mut done = total - todo.len();
        let mut in_batch = 0;
        conn.execute_batch("BEGIN")?;
        loop {
            let (path, track) = match rx.recv_timeout(BATCH_TIME) {
                Ok(m) => m,
                // Slow files: let go of the write lock while waiting.
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if in_batch > 0 {
                        conn.execute_batch("COMMIT; BEGIN")?;
                        in_batch = 0;
                    }
                    match rx.recv() {
                        Ok(m) => m,
                        Err(_) => break,
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            let w = std::time::Instant::now();
            match track {
                Ok(t) => {
                    let id = db::upsert_track(&conn, &t)?;
                    let is_new = !known.contains_key(&t.path);
                    let to_inbox = is_new && established.iter().any(|f| Path::new(&t.path).starts_with(f));
                    if to_inbox {
                        conn.execute("UPDATE tracks SET inbox = 1 WHERE id = ?1", [id])?;
                        inboxed += 1;
                    }
                    if is_new {
                        fresh.push((id, to_inbox));
                    }
                    if unreadable.contains_key(&t.path) {
                        conn.execute("DELETE FROM unreadable WHERE path = ?1", [&t.path])?;
                    }
                    changed += 1;
                }
                Err(why) => {
                    conn.execute(
                        "INSERT OR REPLACE INTO unreadable (path, mtime, error) VALUES (?1, ?2, ?3)",
                        rusqlite::params![path, meta::file_mtime(Path::new(&path)), why],
                    )?;
                    errors += 1;
                }
            }
            done += 1;
            in_batch += 1;
            if in_batch >= BATCH {
                conn.execute_batch("COMMIT; BEGIN")?;
                in_batch = 0;
            }
            write_time += w.elapsed();
            if done % 25 == 0 || done == total {
                progress(Progress { done, total, current: path });
            }
        }
        conn.execute_batch("COMMIT")?;
        eprintln!(
            "scan: walk {:?}, {} files to read, {} workers, db writes {:?}, total {:?}",
            walked, todo.len(), workers, write_time, started.elapsed()
        );
        Ok(())
    })?;

    // Drop tracks whose files are gone or no longer under a library folder.
    let mut stale: Vec<&String> = known.keys().filter(|p| !seen.contains(*p) && !kept(p)).collect();
    conn.execute_batch("BEGIN")?;
    // A cover.jpg added later leaves the songs' own mtime alone, so songs
    // without art look for one again.
    let bare: Vec<String> = conn
        .prepare("SELECT path FROM tracks WHERE has_art = 0 AND path NOT LIKE 'subsonic://%'")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut dir_art = dir_art.into_inner().unwrap_or_else(|e| e.into_inner());
    for p in bare.iter().filter(|p| seen.contains(*p)) {
        let path = Path::new(p);
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
        if *dir_art.entry(dir).or_insert_with(|| meta::folder_art(path).is_some()) {
            conn.execute("UPDATE tracks SET has_art = 1 WHERE path = ?1", [p])?;
            changed += 1;
        }
    }
    let moved = find_moves(&conn, &stale, &fresh)?;
    for (old, _, new, new_inboxed) in &moved {
        // The old row keeps its id, stats, inbox state and playlist spots and
        // takes the new file's path and tags; the duplicate row goes.
        let Some(t) = db::track_by_id(&conn, *new)? else { continue };
        conn.execute("DELETE FROM tracks WHERE id = ?1", [new])?;
        conn.execute(
            "UPDATE tracks SET path = ?2, title = ?3, artist = ?4, album_artist = ?5, album = ?6,
                genre = ?7, composer = ?8, comment = ?9, year = ?10, track_no = ?11, disc_no = ?12,
                duration = ?13, bitrate = ?14, sample_rate = ?15, format = ?16, mtime = ?17, has_art = ?18,
                bit_depth = ?19, rg_track_gain = ?20, rg_track_peak = ?21, rg_album_gain = ?22, rg_album_peak = ?23
             WHERE id = ?1",
            rusqlite::params![
                old, t.path, t.title, t.artist, t.album_artist, t.album, t.genre, t.composer, t.comment,
                t.year, t.track_no, t.disc_no, t.duration, t.bitrate, t.sample_rate, t.format, t.mtime,
                t.has_art, t.bit_depth, t.rg.track_gain, t.rg.track_peak, t.rg.album_gain, t.rg.album_peak
            ],
        )?;
        if *new_inboxed {
            inboxed -= 1;
        }
    }
    let moved_from: HashSet<&String> = moved.iter().map(|m| &m.1).collect();
    stale.retain(|p| !moved_from.contains(p));
    for p in &stale {
        conn.execute("DELETE FROM tracks WHERE path = ?1", [p])?;
    }
    for p in unreadable.keys().filter(|p| !seen.contains(*p) && !kept(p)) {
        conn.execute("DELETE FROM unreadable WHERE path = ?1", [p])?;
    }
    // A folder that couldn't be read hasn't had its first scan yet; marking it
    // would send its whole contents to the Inbox once it's back.
    for folder in folders.iter().filter(|f| !unreachable.iter().any(|u| u == Path::new(f))) {
        conn.execute("UPDATE folders SET scanned = 1 WHERE path = ?1", [folder])?;
    }
    conn.execute_batch("COMMIT")?;

    Ok(Finished {
        added_or_updated: changed,
        removed: stale.len(),
        errors,
        inboxed,
        unreachable: unreachable.iter().map(|p| p.to_string_lossy().into_owned()).collect(),
    })
}

/// A short reason a file couldn't be read, for Settings → Library.
fn why_unreadable(path: &Path, e: &anyhow::Error) -> String {
    match std::fs::metadata(path) {
        Ok(m) if m.len() == 0 => "The file is empty (0 bytes), maybe an unfinished download".to_string(),
        _ => e.root_cause().to_string(),
    }
}

/// Pair tracks whose files vanished with tracks first found in this scan that
/// look like the same file moved: same title, artist, album and audio format
/// (there's no file size in the library, so format, bitrate and sample rate
/// stand in for it) and a duration within half a second. Only one-to-one pairs
/// count. Returns (old id, old path, new id, new row went to the inbox).
fn find_moves(
    conn: &rusqlite::Connection,
    stale: &[&String],
    fresh: &[(i64, bool)],
) -> Result<Vec<(i64, String, i64, bool)>> {
    if stale.is_empty() || fresh.is_empty() {
        return Ok(Vec::new());
    }
    type Key = (String, String, String, String, Option<u32>, Option<u32>);
    let key = |t: &crate::models::Track| -> Key {
        (t.title.clone(), t.artist.clone(), t.album.clone(), t.format.clone(), t.bitrate, t.sample_rate)
    };
    let inboxed_ids: HashSet<i64> = fresh.iter().filter(|f| f.1).map(|f| f.0).collect();
    let mut new_by_key: HashMap<Key, Vec<(crate::models::Track, bool)>> = HashMap::new();
    for t in db::tracks_by_ids(conn, &fresh.iter().map(|f| f.0).collect::<Vec<_>>())? {
        let inboxed = inboxed_ids.contains(&t.id);
        new_by_key.entry(key(&t)).or_default().push((t, inboxed));
    }
    let mut old = Vec::new();
    for p in stale {
        if let Some(id) = db::track_id_by_path(conn, p)? {
            old.extend(db::track_by_id(conn, id)?);
        }
    }
    let mut old_by_key: HashMap<Key, Vec<&crate::models::Track>> = HashMap::new();
    for o in &old {
        old_by_key.entry(key(o)).or_default().push(o);
    }
    let close = |a: &crate::models::Track, b: &crate::models::Track| (a.duration - b.duration).abs() <= 0.5;
    let mut pairs = Vec::new();
    for (k, old_group) in &old_by_key {
        let Some(new_group) = new_by_key.get(k) else { continue };
        for o in old_group {
            let mut hits = new_group.iter().filter(|(n, _)| close(o, n));
            let (Some((n, inboxed)), None) = (hits.next(), hits.next()) else { continue };
            let rivals = old_group.iter().filter(|o2| close(o2, n)).count();
            if rivals == 1 {
                pairs.push((o.id, o.path.clone(), n.id, *inboxed));
            }
        }
    }
    Ok(pairs)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny valid 16-bit mono WAV (0.1 s of silence).
    fn write_wav(path: &Path) {
        let samples = 4410u32;
        let data_len = samples * 2;
        let mut b = Vec::new();
        b.extend_from_slice(b"RIFF");
        b.extend_from_slice(&(36 + data_len).to_le_bytes());
        b.extend_from_slice(b"WAVEfmt ");
        b.extend_from_slice(&16u32.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes()); // PCM
        b.extend_from_slice(&1u16.to_le_bytes()); // mono
        b.extend_from_slice(&44100u32.to_le_bytes());
        b.extend_from_slice(&(44100u32 * 2).to_le_bytes());
        b.extend_from_slice(&2u16.to_le_bytes());
        b.extend_from_slice(&16u16.to_le_bytes());
        b.extend_from_slice(b"data");
        b.extend_from_slice(&data_len.to_le_bytes());
        b.resize(b.len() + data_len as usize, 0);
        std::fs::write(path, b).unwrap();
    }

    fn inbox_names(conn: &rusqlite::Connection) -> Vec<String> {
        db::all_tracks(conn)
            .unwrap()
            .into_iter()
            .filter(|t| t.inbox)
            .map(|t| Path::new(&t.path).file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn songs_a_sync_wrote_inside_a_music_folder_arent_added_twice() {
        let root = std::env::temp_dir().join(format!("hc-synced-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dest = root.join("Offline");
        std::fs::create_dir_all(dest.join("Al")).unwrap();
        write_wav(&root.join("mine.wav"));
        write_wav(&dest.join("Al").join("copy.wav"));
        write_wav(&dest.join("own.wav"));
        let manifest = r#"{"files":{"Al/copy.wav":{"trackId":1,"size":1,"mtime":0}}}"#;
        std::fs::write(dest.join(crate::sync::MANIFEST), manifest).unwrap();
        let db_path = root.join("library.db");
        let conn = db::open(&db_path).unwrap();
        db::migrate(&conn).unwrap();
        conn.execute("INSERT INTO folders (path) VALUES (?1)", [root.to_string_lossy()]).unwrap();
        scan(&db_path, &|_| {}).unwrap();
        let mut names: Vec<String> =
            db::all_tracks(&conn).unwrap().iter().map(|t| Path::new(&t.path).file_name().unwrap().to_string_lossy().into_owned()).collect();
        names.sort();
        assert_eq!(names, ["mine.wav", "own.wav"], "the synced copy is left out, files of your own there aren't");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_cover_added_later_is_found() {
        let root = std::env::temp_dir().join(format!("hc-cover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        write_wav(&root.join("song.wav"));
        let db_path = root.join("library.db");
        let conn = db::open(&db_path).unwrap();
        db::migrate(&conn).unwrap();
        conn.execute("INSERT INTO folders (path) VALUES (?1)", [root.to_string_lossy()]).unwrap();
        let has_art = || db::all_tracks(&conn).unwrap()[0].has_art;
        scan(&db_path, &|_| {}).unwrap();
        assert!(!has_art());
        std::fs::write(root.join("cover.jpg"), [0xFF, 0xD8, 0xFF]).unwrap();
        let f = scan(&db_path, &|_| {}).unwrap();
        assert!(has_art());
        assert_eq!(f.added_or_updated, 1, "so the window reloads");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn new_files_in_scanned_folders_go_to_inbox() {
        let root = std::env::temp_dir().join(format!("hc-inbox-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (music, more) = (root.join("music"), root.join("more"));
        std::fs::create_dir_all(&music).unwrap();
        std::fs::create_dir_all(&more).unwrap();
        write_wav(&music.join("old.wav"));
        let db_path = root.join("library.db");
        let conn = db::open(&db_path).unwrap();
        db::migrate(&conn).unwrap();
        let add = |f: &Path| {
            conn.execute("INSERT INTO folders (path) VALUES (?1)", [f.to_string_lossy()]).unwrap();
        };
        let quiet = |_: Progress| {};

        // A folder's first scan fills the library but not the inbox.
        add(&music);
        let f = scan(&db_path, &quiet).unwrap();
        assert_eq!((f.added_or_updated, f.inboxed), (1, 0));

        // A file that turns up later lands in the inbox; a newly added folder doesn't.
        write_wav(&music.join("new.wav"));
        write_wav(&more.join("other.wav"));
        add(&more);
        let f = scan(&db_path, &quiet).unwrap();
        assert_eq!((f.added_or_updated, f.inboxed), (2, 1));
        assert_eq!(inbox_names(&conn), ["new.wav"]);

        // Rescanning leaves it there; nothing else is added.
        let f = scan(&db_path, &quiet).unwrap();
        assert_eq!((f.added_or_updated, f.inboxed), (0, 0));
        assert_eq!(inbox_names(&conn), ["new.wav"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn moved_files_keep_their_row() {
        let root = std::env::temp_dir().join(format!("hc-move-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let music = root.join("music");
        std::fs::create_dir_all(&music).unwrap();
        let before = music.join("song.wav");
        write_wav(&before);
        let tags = crate::models::TagEdit {
            title: Some("Song".into()),
            artist: Some("Artist".into()),
            album: Some("Album".into()),
            ..Default::default()
        };
        meta::write_tags(&before, &tags).unwrap();
        let db_path = root.join("library.db");
        let conn = db::open(&db_path).unwrap();
        db::migrate(&conn).unwrap();
        conn.execute("INSERT INTO folders (path) VALUES (?1)", [music.to_string_lossy()]).unwrap();
        let quiet = |_: Progress| {};
        scan(&db_path, &quiet).unwrap();

        let id = db::track_id_by_path(&conn, &before.to_string_lossy()).unwrap().unwrap();
        conn.execute("UPDATE tracks SET rating = 7, loved = 1 WHERE id = ?1", [id]).unwrap();
        db::record_play(&conn, id, 1_700_000_000).unwrap();
        conn.execute("INSERT INTO playlists (name, created) VALUES ('Mix', 0)", []).unwrap();
        let pl = conn.last_insert_rowid();
        conn.execute("INSERT INTO playlist_tracks (playlist_id, track_id, position) VALUES (?1, ?2, 0)", [pl, id])
            .unwrap();
        let old = db::track_by_id(&conn, id).unwrap().unwrap();

        // Renamed and moved into a subfolder: same row, new path, nothing in the inbox.
        std::fs::create_dir_all(music.join("sub")).unwrap();
        let after = music.join("sub").join("renamed.wav");
        std::fs::rename(&before, &after).unwrap();
        let f = scan(&db_path, &quiet).unwrap();
        assert_eq!((f.removed, f.inboxed), (0, 0));
        let tracks = db::all_tracks(&conn).unwrap();
        assert_eq!(tracks.len(), 1);
        let t = &tracks[0];
        assert_eq!(t.id, id);
        assert_eq!(t.path, after.to_string_lossy());
        assert_eq!(
            (t.rating, t.loved, t.play_count, t.last_played, t.date_added, t.inbox),
            (7, true, 1, Some(1_700_000_000), old.date_added, false)
        );
        assert_eq!(db::manual_playlist_track_ids(&conn, pl).unwrap(), [id]);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A library folder on a drive that isn't plugged in (or a share that's
    /// offline) must not cost its tracks their ratings, play counts and
    /// playlist spots.
    #[test]
    fn unreachable_folders_keep_their_tracks() {
        let root = std::env::temp_dir().join(format!("hc-offline-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (home, drive) = (root.join("home"), root.join("drive"));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&drive).unwrap();
        write_wav(&home.join("here.wav"));
        write_wav(&drive.join("away.wav"));
        let db_path = root.join("library.db");
        let conn = db::open(&db_path).unwrap();
        db::migrate(&conn).unwrap();
        for f in [&home, &drive] {
            conn.execute("INSERT INTO folders (path) VALUES (?1)", [f.to_string_lossy()]).unwrap();
        }
        let quiet = |_: Progress| {};
        scan(&db_path, &quiet).unwrap();
        let away = db::track_id_by_path(&conn, &drive.join("away.wav").to_string_lossy()).unwrap().unwrap();
        conn.execute("UPDATE tracks SET rating = 9 WHERE id = ?1", [away]).unwrap();
        let rating = |conn: &rusqlite::Connection| -> Option<u8> {
            db::track_by_id(conn, away).unwrap().map(|t| t.rating)
        };

        // Unplugged on macOS and Windows: the folder is gone.
        let parked = root.join("parked");
        std::fs::rename(&drive, &parked).unwrap();
        let f = scan(&db_path, &quiet).unwrap();
        assert_eq!(f.removed, 0);
        assert_eq!(f.unreachable, [drive.to_string_lossy()]);
        assert_eq!(rating(&conn), Some(9), "the track and its rating survive");

        // Unmounted on Linux: the mount point is still there, but empty.
        std::fs::create_dir_all(&drive).unwrap();
        let f = scan(&db_path, &quiet).unwrap();
        assert_eq!(f.removed, 0);
        assert_eq!(f.unreachable, [drive.to_string_lossy()]);
        assert_eq!(rating(&conn), Some(9));

        // Plugged back in: same row, nothing new, nothing in the inbox.
        std::fs::remove_dir(&drive).unwrap();
        std::fs::rename(&parked, &drive).unwrap();
        let f = scan(&db_path, &quiet).unwrap();
        assert_eq!((f.added_or_updated, f.removed, f.inboxed), (0, 0, 0));
        assert!(f.unreachable.is_empty());
        assert_eq!(rating(&conn), Some(9));

        // A file that's really deleted from a folder that still has others goes.
        write_wav(&drive.join("extra.wav"));
        scan(&db_path, &quiet).unwrap();
        std::fs::remove_file(drive.join("away.wav")).unwrap();
        let f = scan(&db_path, &quiet).unwrap();
        assert_eq!(f.removed, 1);
        assert_eq!(rating(&conn), None);

        // Removing the folder from the library still drops its tracks.
        conn.execute("DELETE FROM folders WHERE path = ?1", [drive.to_string_lossy()]).unwrap();
        let f = scan(&db_path, &quiet).unwrap();
        assert_eq!(f.removed, 1);
        assert_eq!(db::all_tracks(&conn).unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_scan_asked_for_during_a_scan_runs_afterwards() {
        let (scanning, again) = (AtomicBool::new(true), AtomicBool::new(false));
        let mut runs = 0;
        run_until_settled(&scanning, &again, || {
            runs += 1;
            // Two folders are added while the first scan runs; one more scan covers both.
            if runs == 1 {
                again.store(true, Ordering::SeqCst);
                again.store(true, Ordering::SeqCst);
            }
        });
        assert_eq!(runs, 2);
        assert!(!scanning.load(Ordering::SeqCst), "the next request starts a scan again");

        // With nothing asked for meanwhile, it runs once.
        scanning.store(true, Ordering::SeqCst);
        let mut runs = 0;
        run_until_settled(&scanning, &again, || runs += 1);
        assert_eq!(runs, 1);
    }

    #[test]
    fn ignored_inbox_files_stay_out_until_unignored() {
        let root = std::env::temp_dir().join(format!("hc-ignore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let music = root.join("music");
        std::fs::create_dir_all(&music).unwrap();
        write_wav(&music.join("kept.wav"));
        let db_path = root.join("library.db");
        let mut conn = db::open(&db_path).unwrap();
        db::migrate(&conn).unwrap();
        conn.execute("INSERT INTO folders (path) VALUES (?1)", [music.to_string_lossy()]).unwrap();
        let quiet = |_: Progress| {};
        scan(&db_path, &quiet).unwrap();
        let junk = music.join("junk.wav");
        write_wav(&junk);
        scan(&db_path, &quiet).unwrap();
        let kept = db::track_id_by_path(&conn, &music.join("kept.wav").to_string_lossy()).unwrap().unwrap();
        let junk_id = db::track_id_by_path(&conn, &junk.to_string_lossy()).unwrap().unwrap();

        // Only Inbox tracks can be ignored; a library track is left alone.
        let removed = db::ignore_inbox_tracks(&mut conn, &[kept, junk_id]).unwrap();
        assert_eq!(removed, [junk_id]);
        assert_eq!(db::all_tracks(&conn).unwrap().len(), 1);
        assert_eq!(db::ignored(&conn).unwrap().len(), 1);

        // Rescans skip the ignored file even though it's still on disk.
        let f = scan(&db_path, &quiet).unwrap();
        assert_eq!((f.added_or_updated, f.inboxed, f.removed), (0, 0, 0));
        assert!(db::track_id_by_path(&conn, &junk.to_string_lossy()).unwrap().is_none());

        // Un-ignored, it comes back into the Inbox on the next scan.
        db::unignore(&mut conn, &[junk.to_string_lossy().into_owned()]).unwrap();
        let f = scan(&db_path, &quiet).unwrap();
        assert_eq!((f.added_or_updated, f.inboxed), (1, 1));
        assert_eq!(inbox_names(&conn), ["junk.wav"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn unreadable_files_are_remembered_until_they_change() {
        let root = std::env::temp_dir().join(format!("hc-unreadable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let music = root.join("music");
        std::fs::create_dir_all(&music).unwrap();
        write_wav(&music.join("good.wav"));
        let broken = music.join("broken.wav");
        std::fs::write(&broken, b"").unwrap();
        let db_path = root.join("library.db");
        let conn = db::open(&db_path).unwrap();
        db::migrate(&conn).unwrap();
        conn.execute("INSERT INTO folders (path) VALUES (?1)", [music.to_string_lossy()]).unwrap();
        let quiet = |_: Progress| {};

        // The broken file is counted once and remembered with the reason.
        let f = scan(&db_path, &quiet).unwrap();
        assert_eq!((f.added_or_updated, f.errors), (1, 1));
        let bad = db::unreadable(&conn).unwrap();
        assert_eq!(bad.len(), 1);
        assert_eq!(bad[0].0, broken.to_string_lossy());
        assert!(bad[0].1.contains("empty"), "reason: {}", bad[0].1);

        // Rescans don't read it again while it's unchanged.
        let f = scan(&db_path, &quiet).unwrap();
        assert_eq!((f.added_or_updated, f.errors), (0, 0));
        assert_eq!(db::unreadable(&conn).unwrap().len(), 1);

        // Once the file changes (a finished download, a fix), it's read again.
        write_wav(&broken);
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::File::options().write(true).open(&broken).unwrap().set_modified(later).unwrap();
        let f = scan(&db_path, &quiet).unwrap();
        assert_eq!((f.added_or_updated, f.errors), (1, 0));
        assert!(db::unreadable(&conn).unwrap().is_empty());

        // A broken file that's deleted is forgotten.
        let gone = music.join("gone.mp3");
        std::fs::write(&gone, b"not audio").unwrap();
        scan(&db_path, &quiet).unwrap();
        assert_eq!(db::unreadable(&conn).unwrap().len(), 1);
        std::fs::remove_file(&gone).unwrap();
        scan(&db_path, &quiet).unwrap();
        assert!(db::unreadable(&conn).unwrap().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }
}
