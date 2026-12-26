//! Play queue sync with Subsonic / OpenSubsonic servers.
//!
//! Saves run on a dedicated background thread with debouncing and never hold
//! the library's shared connection during network requests. Failed saves are
//! dropped (logged once per server until the next success) rather than queued
//! in `remote_outbox`.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use tauri::{AppHandle, Manager};

use crate::subsonic::{Client, PlayQueue, parse_time};
use crate::{AppState, CmdResult, db, err, mirror};

const DEBOUNCE: Duration = Duration::from_secs(5);
const SAVE_TIMEOUT: Duration = Duration::from_secs(10);
const END_THRESHOLD_SECS: f64 = 5.0;

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub track_ids: Vec<i64>,
    pub current: usize,
    pub position_secs: f64,
    pub duration: f64,
    pub playing: bool,
    pub taken_at: Instant,
}

impl Snapshot {
    fn current_position(&self) -> f64 {
        let pos = if self.playing {
            self.position_secs + self.taken_at.elapsed().as_secs_f64()
        } else {
            self.position_secs
        };
        let pos = pos.max(0.0);
        if self.duration > 0.0 { pos.min(self.duration) } else { pos }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PreparedSave {
    pub source_id: i64,
    pub remote_ids: Vec<String>,
    pub current: usize,
    pub position_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteQueue {
    pub source_id: i64,
    pub source_name: String,
    pub track_ids: Vec<i64>,
    pub current: usize,
    pub position: f64,
    pub changed: Option<i64>,
    pub changed_by: Option<String>,
}

pub fn enabled(conn: &Connection) -> bool {
    conn.query_row("SELECT value FROM settings WHERE key = 'queueSync'", [], |r| r.get::<_, String>(0))
        .optional()
        .ok()
        .flatten()
        .is_some_and(|v| v == "on")
}

/// Filter a queue down to the songs of the currently playing track's server.
/// Returns None if the current track is local or out of range.
pub fn prepare_save(
    conn: &Connection,
    track_ids: &[i64],
    current: usize,
    position_secs: f64,
) -> Result<Option<PreparedSave>> {
    let Some(&cur_id) = track_ids.get(current) else {
        return Ok(None);
    };
    let Some((source_id, _)) = mirror::remote_of(conn, cur_id)? else {
        return Ok(None);
    };
    // A song that's gone from the server would be left out of its answer without moving the index.
    let mut stmt = conn.prepare_cached(
        "SELECT remote_id FROM remote_tracks WHERE track_id = ?1 AND source_id = ?2 AND state != 'local-only'",
    )?;
    let mut remote_ids = Vec::new();
    let mut mapped_current = None;
    for (i, &tid) in track_ids.iter().enumerate() {
        let rid: Option<String> = stmt.query_row(params![tid, source_id], |r| r.get(0)).optional()?;
        if let Some(rid) = rid {
            if i == current {
                mapped_current = Some(remote_ids.len());
            }
            remote_ids.push(rid);
        }
    }
    let Some(current) = mapped_current else {
        return Ok(None);
    };
    let position_ms = if position_secs.is_finite() && position_secs > 0.0 {
        (position_secs * 1000.0).round() as u64
    } else {
        0
    };
    Ok(Some(PreparedSave { source_id, remote_ids, current, position_ms }))
}

/// Map a server's play queue onto songs currently in the library.
pub fn resolve_play_queue(
    conn: &Connection,
    source_id: i64,
    source_name: &str,
    pq: &PlayQueue,
) -> Result<Option<RemoteQueue>> {
    if pq.entry.is_empty() {
        return Ok(None);
    }
    let has_current = pq.current_index.is_some() || pq.current_id.is_some();
    let raw_current = pq
        .current_index
        .filter(|&i| i < pq.entry.len())
        .or_else(|| pq.current_id.as_deref().and_then(|cid| pq.entry.iter().position(|s| s.id == cid)));

    let mut stmt = conn.prepare_cached(
        "SELECT r.track_id, t.duration FROM remote_tracks r JOIN tracks t ON t.id = r.track_id
         WHERE r.source_id = ?1 AND r.remote_id = ?2",
    )?;

    let mut tracks: Vec<(i64, f64)> = Vec::with_capacity(pq.entry.len());
    let mut found_current: Option<usize> = None;
    let mut next_after_missing: Option<usize> = None;

    for (raw_i, song) in pq.entry.iter().enumerate() {
        if song.id.is_empty() {
            continue;
        }
        let row: Option<(i64, f64)> = stmt
            .query_row(params![source_id, song.id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let Some((track_id, duration)) = row else {
            continue;
        };
        let duration = if duration > 0.0 { duration } else { song.duration.unwrap_or(0.0) };
        let mapped = tracks.len();
        tracks.push((track_id, duration));
        if raw_current == Some(raw_i) {
            found_current = Some(mapped);
        } else if raw_current.is_some_and(|rc| raw_i > rc) && next_after_missing.is_none() {
            next_after_missing = Some(mapped);
        }
    }

    if tracks.is_empty() {
        return Ok(None);
    }

    let raw_pos = (pq.position_ms as f64 / 1000.0).max(0.0);
    let (mut current, mut position) = match (raw_current, found_current, next_after_missing) {
        (Some(_), Some(idx), _) => (idx, raw_pos),
        (Some(_), None, Some(next)) => (next, 0.0),
        (Some(_), None, None) => (0, 0.0),
        (None, _, _) => (0, if has_current { 0.0 } else { raw_pos }),
    };

    let dur = tracks[current].1;
    if position > 0.0 && dur > 0.0 && dur - position <= END_THRESHOLD_SECS {
        if current + 1 < tracks.len() {
            current += 1;
            position = 0.0;
        } else {
            return Ok(None);
        }
    }

    Ok(Some(RemoteQueue {
        source_id,
        source_name: source_name.to_string(),
        track_ids: tracks.into_iter().map(|(id, _)| id).collect(),
        current,
        position,
        changed: pq.changed.as_deref().and_then(parse_time),
        changed_by: pq.changed_by.clone(),
    }))
}

/// Choose the newest resolvable queue by `changed` across all servers.
pub fn pick_newest(conn: &Connection, queues: &[(i64, String, PlayQueue)]) -> Result<Option<RemoteQueue>> {
    let mut best: Option<RemoteQueue> = None;
    for (source_id, source_name, pq) in queues {
        let Some(candidate) = resolve_play_queue(conn, *source_id, source_name, pq)? else {
            continue;
        };
        let newer = match &best {
            None => true,
            Some(cur) => match (candidate.changed, cur.changed) {
                (Some(a), Some(b)) => a > b,
                (Some(_), None) => true,
                _ => false,
            },
        };
        if newer {
            best = Some(candidate);
        }
    }
    Ok(best)
}

pub fn fetch(db_path: &Path) -> Result<Option<RemoteQueue>> {
    let clients: Vec<(i64, String, Client)> = {
        let conn = db::open(db_path)?;
        if !enabled(&conn) {
            return Ok(None);
        }
        let sources = mirror::sources(&conn)?;
        if sources.is_empty() {
            return Ok(None);
        }
        sources
            .into_iter()
            .filter_map(|s| match mirror::client(&conn, s.id) {
                Ok(c) => Some((s.id, s.name, c)),
                Err(e) => {
                    eprintln!("queuesync: client for {}: {e:#}", s.name);
                    None
                }
            })
            .collect()
    };
    if clients.is_empty() {
        return Ok(None);
    }

    let fetched: Vec<(i64, String, PlayQueue)> = std::thread::scope(|scope| {
        let handles: Vec<_> = clients
            .into_iter()
            .map(|(id, name, client)| {
                scope.spawn(move || match client.get_play_queue() {
                    Ok(Some(pq)) => Some((id, name, pq)),
                    Ok(None) => None,
                    Err(e) => {
                        eprintln!("queuesync: fetching queue from {name}: {e:#}");
                        None
                    }
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok().flatten()).collect()
    });

    if fetched.is_empty() {
        return Ok(None);
    }

    let conn = db::open(db_path)?;
    if !enabled(&conn) {
        return Ok(None);
    }
    pick_newest(&conn, &fetched)
}

fn send_save(
    db_path: &Path,
    track_ids: &[i64],
    current: usize,
    position_secs: f64,
    timeout: Option<Duration>,
) -> std::result::Result<Option<i64>, (i64, anyhow::Error)> {
    let (client, prepared) = {
        let conn = db::open(db_path).map_err(|e| (0, e))?;
        if !enabled(&conn) {
            return Ok(None);
        }
        let Some(prepared) = prepare_save(&conn, track_ids, current, position_secs).map_err(|e| (0, e))? else {
            return Ok(None);
        };
        let client = mirror::client(&conn, prepared.source_id).map_err(|e| (prepared.source_id, e))?;
        (client, prepared)
    };
    client
        .save_play_queue(&prepared.remote_ids, prepared.current, prepared.position_ms, timeout)
        .map_err(|e| (prepared.source_id, e))?;
    Ok(Some(prepared.source_id))
}

#[derive(Default)]
struct SaverState {
    pending: Option<Snapshot>,
    deadline: Option<Instant>,
    sending: bool,
    exiting: bool,
    exit_deadline: Option<Instant>,
}

struct Saver {
    db_path: PathBuf,
    state: Mutex<SaverState>,
    wake: Condvar,
    done: Condvar,
}

static SAVER: OnceLock<Arc<Saver>> = OnceLock::new();

pub fn init(db_path: PathBuf) {
    let saver = Arc::new(Saver {
        db_path,
        state: Mutex::new(SaverState::default()),
        wake: Condvar::new(),
        done: Condvar::new(),
    });
    if SAVER.set(saver.clone()).is_ok() {
        let _ = std::thread::Builder::new()
            .name("queue-sync".into())
            .spawn(move || saver.run());
    }
}

pub fn schedule(snap: Snapshot, debounce: bool) {
    let Some(s) = SAVER.get() else { return };
    let mut st = s.state.lock().unwrap_or_else(|e| e.into_inner());
    if st.exiting {
        return;
    }
    let now = Instant::now();
    st.deadline = Some(if debounce {
        now + DEBOUNCE
    } else {
        st.deadline.filter(|&d| d > now).unwrap_or(now)
    });
    st.pending = Some(snap);
    s.wake.notify_one();
}

pub fn cancel() {
    let Some(s) = SAVER.get() else { return };
    let mut st = s.state.lock().unwrap_or_else(|e| e.into_inner());
    st.pending = None;
    st.deadline = None;
}

pub fn flush_on_exit(max_wait: Duration) {
    let Some(s) = SAVER.get() else { return };
    let mut st = s.state.lock().unwrap_or_else(|e| e.into_inner());
    st.exiting = true;
    if st.pending.is_none() && !st.sending {
        s.wake.notify_one();
        return;
    }
    let end = Instant::now() + max_wait;
    st.exit_deadline = Some(end);
    s.wake.notify_one();
    while st.pending.is_some() || st.sending {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        st = s.done.wait_timeout(st, left).unwrap_or_else(|e| e.into_inner()).0;
    }
}

impl Saver {
    fn run(&self) {
        let mut logged_err: HashSet<i64> = HashSet::new();
        loop {
            let (snap, timeout) = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if st.pending.is_some() {
                        let ready = st.exiting || st.deadline.is_none_or(|d| Instant::now() >= d);
                        if ready {
                            let snap = st.pending.take().unwrap();
                            st.deadline = None;
                            let timeout = if st.exiting {
                                let left = st
                                    .exit_deadline
                                    .map(|d| d.saturating_duration_since(Instant::now()))
                                    .unwrap_or(Duration::ZERO);
                                if left.is_zero() {
                                    self.done.notify_all();
                                    return;
                                }
                                Some(left)
                            } else {
                                Some(SAVE_TIMEOUT)
                            };
                            st.sending = true;
                            break (snap, timeout);
                        }
                        let wait = st.deadline.unwrap().saturating_duration_since(Instant::now());
                        st = self.wake.wait_timeout(st, wait).unwrap_or_else(|e| e.into_inner()).0;
                    } else {
                        if st.exiting {
                            self.done.notify_all();
                            return;
                        }
                        st = self.wake.wait(st).unwrap_or_else(|e| e.into_inner());
                    }
                }
            };

            let pos = snap.current_position();
            match send_save(&self.db_path, &snap.track_ids, snap.current, pos, timeout) {
                Ok(Some(source_id)) => {
                    logged_err.remove(&source_id);
                }
                Ok(None) => {}
                Err((source_id, e)) => {
                    if logged_err.insert(source_id) {
                        eprintln!("queuesync: saving queue: {e:#}");
                    }
                }
            }

            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.sending = false;
            self.done.notify_all();
            if st.exiting && st.pending.is_none() {
                return;
            }
        }
    }
}

#[tauri::command]
pub async fn remote_queue(app: AppHandle) -> CmdResult<Option<RemoteQueue>> {
    tauri::async_runtime::spawn_blocking(move || {
        let db_path = app.state::<AppState>().db_path.clone();
        fetch(&db_path).map_err(err)
    })
    .await
    .map_err(err)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Track;
    use crate::secrets;
    use crate::subsonic::Song;
    use crate::subsonic::tests::{fake_requests, ok};
    use std::sync::atomic::{AtomicI64, Ordering};

    static NEXT_SOURCE: AtomicI64 = AtomicI64::new(20_000);

    fn next_source() -> i64 {
        NEXT_SOURCE.fetch_add(1, Ordering::Relaxed)
    }

    fn setup_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        db::migrate(&conn).unwrap();
        mirror::migrate(&conn).unwrap();
        conn
    }

    fn add_server(conn: &Connection, id: i64, name: &str, url: &str, extensions: &str) {
        conn.execute(
            "INSERT INTO sources (id, name, url, username, extensions) VALUES (?1, ?2, ?3, 'u', ?4)",
            params![id, name, url, extensions],
        )
        .unwrap();
        secrets::set(conn, &format!("secret.server.{id}.password"), "pw").unwrap();
    }

    fn add_local_track(conn: &Connection, path: &str, duration: f64) -> i64 {
        db::upsert_track(conn, &Track { path: path.into(), title: path.into(), duration, ..Default::default() }).unwrap()
    }

    fn add_remote_track(conn: &Connection, source: i64, rid: &str, duration: f64, state: &str) -> i64 {
        let id = db::upsert_track(
            conn,
            &Track { path: mirror::path_for(source, rid), title: rid.into(), artist: "Ann".into(), duration, ..Default::default() },
        )
        .unwrap();
        conn.execute(
            "INSERT INTO remote_tracks (track_id, source_id, remote_id, state) VALUES (?1, ?2, ?3, ?4)",
            params![id, source, rid, state],
        )
        .unwrap();
        id
    }

    fn entry_song(id: &str, duration: Option<f64>) -> Song {
        Song { id: id.into(), title: id.into(), artist: "Ann".into(), duration, ..Default::default() }
    }

    #[test]
    fn prepare_save_leaves_out_local_and_other_servers_and_keeps_offline_copies() {
        let conn = setup_db();
        let s1 = next_source();
        let s2 = next_source();
        add_server(&conn, s1, "Main", "http://127.0.0.1:1", "");
        add_server(&conn, s2, "Other", "http://127.0.0.1:2", "");

        let local = add_local_track(&conn, "/music/local.flac", 200.0);
        let a1 = add_remote_track(&conn, s1, "a1", 180.0, "remote");
        let b1 = add_remote_track(&conn, s2, "b1", 190.0, "remote");
        let a2_offline = add_remote_track(&conn, s1, "a2", 210.0, "pinned");
        let gone = add_remote_track(&conn, s1, "gone", 210.0, "local-only");
        let queue = [local, a1, b1, a2_offline, a1, gone];

        // Playing a local song saves nothing.
        assert_eq!(prepare_save(&conn, &queue, 0, 30.0).unwrap(), None);

        // Playing an offline copy of server 1's song counts as server 1's song.
        let p = prepare_save(&conn, &queue, 3, 95.4).unwrap().unwrap();
        assert_eq!(p.source_id, s1);
        assert_eq!(p.remote_ids, ["a1", "a2", "a1"]);
        assert_eq!(p.current, 1);
        assert_eq!(p.position_ms, 95_400);

        // Duplicate occurrence keeps the exact current index.
        let p = prepare_save(&conn, &queue, 4, 12.0).unwrap().unwrap();
        assert_eq!(p.current, 2);

        // A song the server no longer has stays out and doesn't shift the place.
        assert_eq!(prepare_save(&conn, &queue, 5, 12.0).unwrap(), None);
        let p = prepare_save(&conn, &[gone, a1], 1, 12.0).unwrap().unwrap();
        assert_eq!((p.remote_ids, p.current), (vec!["a1".to_string()], 0));

        // Playing server 2's song keeps only server 2's songs.
        let p = prepare_save(&conn, &queue, 2, 0.0).unwrap().unwrap();
        assert_eq!(p.source_id, s2);
        assert_eq!(p.remote_ids, ["b1"]);
        assert_eq!(p.current, 0);
        assert_eq!(p.position_ms, 0);
    }

    #[test]
    fn resolve_play_queue_skips_missing_songs_and_moves_to_next_when_current_missing() {
        let conn = setup_db();
        let s1 = next_source();
        add_server(&conn, s1, "Main", "http://127.0.0.1:1", "");
        let a = add_remote_track(&conn, s1, "a", 180.0, "remote");
        let c = add_remote_track(&conn, s1, "c", 200.0, "remote");
        let d = add_remote_track(&conn, s1, "d", 220.0, "pinned");

        let entries = vec![entry_song("a", None), entry_song("b", None), entry_song("c", None), entry_song("d", None)];

        // Missing song before current shifts the index and preserves position.
        let pq = PlayQueue { current_index: Some(2), position_ms: 45_000, entry: entries.clone(), ..Default::default() };
        let r = resolve_play_queue(&conn, s1, "Main", &pq).unwrap().unwrap();
        assert_eq!(r.track_ids, [a, c, d]);
        assert_eq!((r.current, r.position), (1, 45.0));

        // Missing current song starts at the next existing song from 0.
        let pq = PlayQueue { current_index: Some(1), position_ms: 90_000, entry: entries.clone(), ..Default::default() };
        let r = resolve_play_queue(&conn, s1, "Main", &pq).unwrap().unwrap();
        assert_eq!(r.track_ids, [a, c, d]);
        assert_eq!((r.current, r.position), (1, 0.0));

        // Same when legacy `current_id` points to a song missing from the library.
        let pq = PlayQueue { current_id: Some("b".into()), position_ms: 90_000, entry: entries, ..Default::default() };
        let r = resolve_play_queue(&conn, s1, "Main", &pq).unwrap().unwrap();
        assert_eq!(r.track_ids, [a, c, d]);
        assert_eq!((r.current, r.position), (1, 0.0));

        // When no songs are in the library, return None.
        let pq = PlayQueue { current_index: Some(0), entry: vec![entry_song("gone1", None), entry_song("gone2", None)], ..Default::default() };
        assert_eq!(resolve_play_queue(&conn, s1, "Main", &pq).unwrap(), None);
    }

    #[test]
    fn resolve_play_queue_handles_last_five_seconds() {
        let conn = setup_db();
        let s1 = next_source();
        add_server(&conn, s1, "Main", "http://127.0.0.1:1", "");
        let a = add_remote_track(&conn, s1, "a", 180.0, "remote");
        let b = add_remote_track(&conn, s1, "b", 200.0, "remote");
        let short = add_remote_track(&conn, s1, "short", 3.0, "remote");
        let entries = vec![entry_song("a", None), entry_song("b", None)];

        // Exactly 5 seconds from the end counts as the start of the next song.
        let pq = PlayQueue { current_index: Some(0), position_ms: 175_000, entry: entries.clone(), ..Default::default() };
        let r = resolve_play_queue(&conn, s1, "Main", &pq).unwrap().unwrap();
        assert_eq!((r.track_ids.as_slice(), r.current, r.position), ([a, b].as_slice(), 1, 0.0));

        // 5.1 seconds before the end stays on the current song.
        let pq = PlayQueue { current_index: Some(0), position_ms: 174_900, entry: entries.clone(), ..Default::default() };
        let r = resolve_play_queue(&conn, s1, "Main", &pq).unwrap().unwrap();
        assert_eq!((r.current, r.position), (0, 174.9));

        // Last 5 seconds of the last song means the queue is finished.
        let pq = PlayQueue { current_index: Some(1), position_ms: 196_000, entry: entries, ..Default::default() };
        assert_eq!(resolve_play_queue(&conn, s1, "Main", &pq).unwrap(), None);

        // A short song at 0:00 is at its start, not its end.
        let pq = PlayQueue { current_index: Some(0), position_ms: 0, entry: vec![entry_song("short", None), entry_song("b", None)], ..Default::default() };
        let r = resolve_play_queue(&conn, s1, "Main", &pq).unwrap().unwrap();
        assert_eq!((r.track_ids.as_slice(), r.current, r.position), ([short, b].as_slice(), 0, 0.0));
    }

    #[test]
    fn pick_newest_chooses_latest_changed_with_library_songs() {
        let conn = setup_db();
        let s1 = next_source();
        let s2 = next_source();
        add_server(&conn, s1, "Older", "http://127.0.0.1:1", "");
        add_server(&conn, s2, "Newer", "http://127.0.0.1:2", "");
        let a = add_remote_track(&conn, s1, "a", 180.0, "remote");
        let b = add_remote_track(&conn, s2, "b", 180.0, "remote");

        let q_old = PlayQueue {
            current_index: Some(0),
            position_ms: 30_000,
            changed: Some("2026-12-20T10:00:00Z".into()),
            entry: vec![entry_song("a", None)],
            ..Default::default()
        };
        let q_new = PlayQueue {
            current_index: Some(0),
            position_ms: 60_000,
            changed: Some("2026-12-20T12:00:00Z".into()),
            entry: vec![entry_song("b", None)],
            ..Default::default()
        };
        let r = pick_newest(&conn, &[(s1, "Older".into(), q_old.clone()), (s2, "Newer".into(), q_new)]).unwrap().unwrap();
        assert_eq!((r.source_id, r.track_ids.as_slice()), (s2, [b].as_slice()));

        // A newer queue whose songs aren't in the library loses to an older one that has songs.
        let q_missing = PlayQueue {
            current_index: Some(0),
            changed: Some("2026-12-21T00:00:00Z".into()),
            entry: vec![entry_song("nope", None)],
            ..Default::default()
        };
        let r = pick_newest(&conn, &[(s1, "Older".into(), q_old), (s2, "Newer".into(), q_missing)]).unwrap().unwrap();
        assert_eq!((r.source_id, r.track_ids.as_slice()), (s1, [a].as_slice()));
    }

    #[test]
    fn save_and_fetch_respect_queue_sync_setting_with_fake_server() {
        let dir = std::env::temp_dir().join(format!("hc-qsync-{}-{}", std::process::id(), next_source()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("library.db");

        let (url, log) = fake_requests(Arc::new(|ep, _| match ep {
            "getPlayQueueByIndex" => (
                200,
                ok(r#""playQueueByIndex":{"currentIndex":1,"position":65000,"changed":"2026-12-20T15:00:00Z","changedBy":"Other","entry":[{"id":"s1"},{"id":"s2"}]}"#),
            ),
            _ => (200, ok("")),
        }));

        let s1 = next_source();
        let (t1, t2) = {
            let conn = db::open(&db_path).unwrap();
            db::migrate(&conn).unwrap();
            mirror::migrate(&conn).unwrap();
            add_server(&conn, s1, "Navidrome", &url, "indexBasedQueue");
            let t1 = add_remote_track(&conn, s1, "s1", 200.0, "remote");
            let t2 = add_remote_track(&conn, s1, "s2", 200.0, "remote");
            (t1, t2)
        };
        let set = |v: &str| db::set_setting(&db::open(&db_path).unwrap(), "queueSync", v).unwrap();

        // Never set and off both mean that the server hears nothing.
        for value in [None, Some("off")] {
            if let Some(v) = value {
                set(v);
            }
            assert_eq!(send_save(&db_path, &[t1, t2], 1, 65.0, None).unwrap(), None);
            assert_eq!(fetch(&db_path).unwrap(), None);
            assert!(log.lock().unwrap().is_empty(), "sent something while {value:?}");
        }

        set("on");
        assert_eq!(send_save(&db_path, &[t1, t2], 1, 65.0, None).unwrap(), Some(s1));
        {
            let log = log.lock().unwrap();
            assert_eq!(log.len(), 1);
            assert_eq!(log[0].endpoint, "savePlayQueueByIndex");
            assert_eq!(log[0].params["id"], ["s1", "s2"]);
            assert_eq!(log[0].params["currentIndex"], ["1"]);
            assert_eq!(log[0].params["position"], ["65000"]);
        }

        let got = fetch(&db_path).unwrap().unwrap();
        assert_eq!(got.source_id, s1);
        assert_eq!(got.source_name, "Navidrome");
        assert_eq!(got.track_ids, [t1, t2]);
        assert_eq!((got.current, got.position), (1, 65.0));
        assert_eq!(got.changed, parse_time("2026-12-20T15:00:00Z"));
        assert_eq!(got.changed_by.as_deref(), Some("Other"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
