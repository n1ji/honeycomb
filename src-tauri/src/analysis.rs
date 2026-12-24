//! Measures the library's songs with Hakari, one at a time in the background,
//! and keeps the numbers in the `analysis` table. Runs while the Sound
//! analysis plugin is on.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::Result;
use rusqlite::{Connection, params};
use serde::Serialize;
use tauri::{AppHandle, Emitter, State};

use crate::{AppState, db, kaseki::Source, mirror};

/// How much of each song is listened to, from its middle.
const LISTEN_SECS: f64 = 60.0;
/// Results go to the window in batches; each one makes it sort the library again.
const SHOW_EVERY: Duration = Duration::from_secs(10);

static WANTED: AtomicBool = AtomicBool::new(false);
static WORKER: Mutex<Worker> = Mutex::new(Worker { running: false, again: false });

struct Worker {
    running: bool,
    /// Asked to start while running: look for new songs once more at the end.
    again: bool,
}

struct Job {
    id: i64,
    /// None: a server song, fetched in part to be measured.
    file: Option<PathBuf>,
    mtime: i64,
    duration: f64,
}

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Progress {
    done: usize,
    total: usize,
    running: bool,
    /// Track id, bpm, grit, punch, density.
    measured: Vec<(i64, Option<f32>, Option<f32>, Option<f32>, Option<f32>)>,
}

/// Measure what hasn't been measured yet.
#[tauri::command]
pub fn analysis_start(app: AppHandle, state: State<AppState>) {
    WANTED.store(true, Ordering::SeqCst);
    let mut w = WORKER.lock().unwrap_or_else(|e| e.into_inner());
    if w.running {
        w.again = true;
        return;
    }
    w.running = true;
    let db_path = state.db_path.clone();
    std::thread::spawn(move || {
        loop {
            if let Err(e) = run(&app, &db_path) {
                eprintln!("analysis: {e:#}");
            }
            let mut w = WORKER.lock().unwrap_or_else(|e| e.into_inner());
            if !std::mem::take(&mut w.again) || !WANTED.load(Ordering::SeqCst) {
                w.running = false;
                break;
            }
        }
    });
}

#[tauri::command]
pub fn analysis_stop() {
    WANTED.store(false, Ordering::SeqCst);
}

fn run(app: &AppHandle, db_path: &Path) -> Result<()> {
    let conn = db::open(db_path)?;
    let jobs = jobs(&conn)?;
    let mut p = Progress { total: jobs.len(), running: true, ..Default::default() };
    let _ = app.emit("analysis-progress", &p);
    let mut shown = Instant::now();
    let mut server_errors = 0;
    let slice = std::env::temp_dir().join(format!("honeycomb-analysis-{}.mp3", std::process::id()));
    for job in jobs {
        if !WANTED.load(Ordering::SeqCst) {
            break;
        }
        p.done += 1;
        let sound = match &job.file {
            // A drive that isn't plugged in: try again another time.
            Some(f) if !f.is_file() => None,
            Some(f) => Some(measure(f, job.duration)),
            // A few failures in a row: the server is away, leave its songs for another time.
            None if server_errors >= 3 => None,
            None => match mirror::fetch_slice(&conn, job.id, (job.duration - LISTEN_SECS) / 2.0, LISTEN_SECS, &slice) {
                Ok(()) => {
                    server_errors = 0;
                    Some(measure(&slice, LISTEN_SECS))
                }
                Err(e) => {
                    server_errors += 1;
                    eprintln!("analysis: song {}: {e:#}", job.id);
                    None
                }
            },
        };
        if let Some(sound) = sound {
            let (bpm, grit, punch, density) = match sound {
                Some(s) => (s.bpm, Some(s.grit), Some(s.punch), Some(s.density)),
                None => (None, None, None, None),
            };
            // The song may have left the library in the meantime.
            let saved = conn.execute(
                "INSERT OR REPLACE INTO analysis (track_id, version, mtime, bpm, grit, punch, density)
                 SELECT id, ?2, ?3, ?4, ?5, ?6, ?7 FROM tracks WHERE id = ?1",
                params![job.id, hakari::VERSION, job.mtime, bpm, grit, punch, density],
            )?;
            if saved > 0 {
                p.measured.push((job.id, bpm, grit, punch, density));
            }
        }
        if shown.elapsed() > SHOW_EVERY {
            let _ = app.emit("analysis-progress", &p);
            p.measured.clear();
            shown = Instant::now();
        }
    }
    let _ = std::fs::remove_file(&slice);
    p.running = false;
    let _ = app.emit("analysis-progress", &p);
    Ok(())
}

/// Songs never measured, measured by an older Hakari, or changed since. Server
/// songs that have to be downloaded come last.
fn jobs(conn: &Connection) -> Result<Vec<Job>> {
    let mut remote: std::collections::HashMap<i64, PathBuf> = mirror::local_audio(conn).unwrap_or_default().into_iter().collect();
    let mut stmt = conn.prepare(
        "SELECT t.id, t.path, t.mtime, t.duration FROM tracks t LEFT JOIN analysis a ON a.track_id = t.id
         WHERE t.inbox = 0 AND (a.track_id IS NULL OR a.version < ?1 OR a.mtime <> t.mtime)
         ORDER BY t.play_count DESC, t.id",
    )?;
    let rows = stmt.query_map([hakari::VERSION], |r| Ok((r.get(0)?, r.get::<_, String>(1)?, r.get(2)?, r.get(3)?)))?;
    let mut out = Vec::new();
    for row in rows {
        let (id, path, mtime, duration) = row?;
        let file = if mirror::is_remote(&path) { remote.remove(&id) } else { Some(PathBuf::from(path)) };
        out.push(Job { id, file, mtime, duration });
    }
    out.sort_by_key(|j| j.file.is_none());
    Ok(out)
}

fn measure(file: &Path, duration: f64) -> Option<hakari::Sound> {
    // Decoders for unusual files have been known to panic.
    catch_unwind(AssertUnwindSafe(|| {
        let mut src = Source::open(&file.to_string_lossy()).ok()?;
        src.seek((duration - LISTEN_SECS) / 2.0)?;
        let (mut mono, mut rate) = (Vec::new(), 0);
        while let Some((samples, ch, r)) = src.decode_next() {
            // A chained stream can change rate partway.
            if rate != 0 && r != rate {
                break;
            }
            rate = r;
            mono.extend(samples.chunks_exact(ch).map(|f| f.iter().sum::<f32>() / ch as f32));
            if mono.len() as f64 >= LISTEN_SECS * rate as f64 {
                break;
            }
        }
        hakari::measure(&mono, rate.max(1))
    }))
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn songs_are_measured_once_and_again_after_a_change() {
        let conn = Connection::open_in_memory().unwrap();
        db::migrate(&conn).unwrap();
        mirror::migrate(&conn).unwrap();
        conn.execute_batch(
            "INSERT INTO tracks (id, path, date_added, mtime) VALUES (1, '/a.flac', 0, 5), (2, '/b.flac', 0, 5), (3, '/c.flac', 0, 5);
             UPDATE tracks SET inbox = 1 WHERE id = 3;",
        )
        .unwrap();
        let ids = || jobs(&conn).unwrap().iter().map(|j| j.id).collect::<Vec<_>>();
        assert_eq!(ids(), [1, 2], "the Inbox waits");
        conn.execute("INSERT INTO analysis VALUES (1, ?1, 5, 120.5, 80, 60, 70), (2, ?1, 5, NULL, 10, 20, 30)", [hakari::VERSION]).unwrap();
        assert!(ids().is_empty());
        let t = db::track_by_id(&conn, 1).unwrap().unwrap();
        assert_eq!((t.bpm, t.grit, t.punch, t.density), (Some(120.5), Some(80.0), Some(60.0), Some(70.0)));
        conn.execute("UPDATE tracks SET mtime = 6 WHERE id = 2", []).unwrap();
        assert_eq!(ids(), [2]);
        let rules = serde_json::from_str(r#"{"match":"all","rules":[{"field":"bpm","op":"gt","value":"120"}],"sortBy":"bpm","desc":false,"limit":null}"#).unwrap();
        assert_eq!(crate::smart::evaluate(&conn, &rules).unwrap(), [1]);
    }

    /// Prints what Hakari hears in real files, one path per line in the list:
    /// `HONEYCOMB_SOUND_LIST=files.txt cargo test --release --lib sound_of_real_files -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn sound_of_real_files() {
        let Ok(list) = std::env::var("HONEYCOMB_SOUND_LIST") else { return };
        for f in std::fs::read_to_string(list).unwrap().lines() {
            let t = Instant::now();
            let secs = crate::meta::read_track(Path::new(f)).map(|t| t.duration).unwrap_or(0.0);
            println!("{}  {:>4} ms  {}", show(measure(Path::new(f), secs)), t.elapsed().as_millis(), f.rsplit('/').next().unwrap());
        }
    }

    /// Measures every song of a Navidrome from a piece of each:
    /// `HONEYCOMB_NAVIDROME=http://… HONEYCOMB_NAVIDROME_LOGIN=user:pass cargo test --lib server_slices -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn server_slices() {
        let (Ok(url), Ok(login)) = (std::env::var("HONEYCOMB_NAVIDROME"), std::env::var("HONEYCOMB_NAVIDROME_LOGIN")) else { return };
        let (user, pass) = login.split_once(':').unwrap();
        let dir = std::env::temp_dir().join(format!("honeycomb-slices-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        mirror::init(&dir.join("library.db"), &dir);
        let mut conn = db::open(&dir.join("library.db")).unwrap();
        db::migrate(&conn).unwrap();
        mirror::migrate(&conn).unwrap();
        let source = mirror::add_source(&conn, &url, user, pass).unwrap();
        let pulled = mirror::pull(&mirror::client(&conn, source).unwrap(), &|_| {}).unwrap();
        mirror::apply(&mut conn, source, &pulled, 0).unwrap();
        let slice = dir.join("slice.mp3");
        for job in jobs(&conn).unwrap() {
            assert!(job.file.is_none());
            mirror::fetch_slice(&conn, job.id, (job.duration - LISTEN_SECS) / 2.0, LISTEN_SECS, &slice).unwrap();
            let kb = std::fs::metadata(&slice).unwrap().len() / 1024;
            let title = db::track_by_id(&conn, job.id).unwrap().unwrap().title;
            println!("{}  {kb:>4} KB  {title}", show(measure(&slice, LISTEN_SECS)));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn show(s: Option<hakari::Sound>) -> String {
        s.map_or("-".into(), |s| format!("{:>6} grit {:>3} punch {:>3} density {:>3}", s.bpm.map_or("-".into(), |b| format!("{b:.1}")), s.grit, s.punch, s.density))
    }
}
