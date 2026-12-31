//! Servers as library sources. A server's songs are mirrored into `tracks`
//! as rows whose path is `subsonic://<source>/<song id>`, so browsing,
//! search and smart playlists work as for files. The server owns their
//! ratings, loved flags, play counts and playlists: changes made here wait in
//! `remote_outbox` until the server has taken them.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Serialize;

use crate::models::{Track, now_secs};
use crate::stream::{self, Opened};
use crate::subsonic::{Auth, Client, NotFound, Playlist, Song, parse_time};
use crate::{db, secrets};

pub const SCHEME: &str = "subsonic://";
const PAGE: usize = 500;
const STREAM_CACHE_MAX: u64 = 1024 * 1024 * 1024;

pub fn migrate(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS sources (
            id INTEGER PRIMARY KEY,
            kind TEXT NOT NULL DEFAULT 'subsonic',
            name TEXT NOT NULL,
            url TEXT NOT NULL,
            username TEXT NOT NULL,
            auth TEXT NOT NULL DEFAULT 'password',
            server TEXT NOT NULL DEFAULT '',
            version TEXT NOT NULL DEFAULT '',
            extensions TEXT NOT NULL DEFAULT '',
            last_sync INTEGER,
            error TEXT
        );
        CREATE TABLE IF NOT EXISTS remote_tracks (
            track_id INTEGER PRIMARY KEY REFERENCES tracks(id) ON DELETE CASCADE,
            source_id INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
            remote_id TEXT NOT NULL,
            album_id TEXT,
            cover_id TEXT,
            suffix TEXT NOT NULL DEFAULT '',
            size INTEGER,
            -- remote, downloading, pinned, local-only
            state TEXT NOT NULL DEFAULT 'remote',
            file TEXT,
            UNIQUE (source_id, remote_id)
        );
        CREATE INDEX IF NOT EXISTS idx_remote_album ON remote_tracks(source_id, album_id);
        CREATE TABLE IF NOT EXISTS remote_playlists (
            playlist_id INTEGER PRIMARY KEY REFERENCES playlists(id) ON DELETE CASCADE,
            source_id INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
            remote_id TEXT NOT NULL,
            readonly INTEGER NOT NULL DEFAULT 0
        );
        -- Albums kept offline, so songs added to them later are kept too.
        CREATE TABLE IF NOT EXISTS remote_pins (
            source_id INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
            album_id TEXT NOT NULL,
            PRIMARY KEY (source_id, album_id)
        );
        CREATE TABLE IF NOT EXISTS remote_outbox (
            id INTEGER PRIMARY KEY,
            source_id INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
            kind TEXT NOT NULL,
            target TEXT NOT NULL,
            value INTEGER NOT NULL DEFAULT 0,
            at INTEGER NOT NULL
        );",
    )?;
    if conn.prepare("SELECT readonly FROM remote_playlists LIMIT 0").is_err() {
        conn.execute("ALTER TABLE remote_playlists ADD COLUMN readonly INTEGER NOT NULL DEFAULT 0", [])?;
    }
    if conn.prepare("SELECT missing FROM sources LIMIT 0").is_err() {
        conn.execute("ALTER TABLE sources ADD COLUMN missing INTEGER NOT NULL DEFAULT 0", [])?;
    }
    if conn.prepare("SELECT waited FROM remote_outbox LIMIT 0").is_err() {
        conn.execute("ALTER TABLE remote_outbox ADD COLUMN waited INTEGER", [])?;
    }
    Ok(())
}

struct Ctx {
    db_path: PathBuf,
    data_dir: PathBuf,
    clients: Mutex<HashMap<i64, Client>>,
}

static CTX: OnceLock<Ctx> = OnceLock::new();
static WORK: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

pub fn init(db_path: &Path, data_dir: &Path) {
    let _ = CTX.set(Ctx { db_path: db_path.into(), data_dir: data_dir.into(), clients: Mutex::default() });
}

fn ctx() -> Result<&'static Ctx> {
    CTX.get().ok_or_else(|| anyhow!("server sources aren't set up"))
}

pub fn poke() {
    *WORK.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
    WORK.1.notify_all();
}

pub fn wait_for_work(timeout: Duration) {
    let mut w = WORK.0.lock().unwrap_or_else(|e| e.into_inner());
    if !*w {
        w = WORK.1.wait_timeout(w, timeout).unwrap_or_else(|e| e.into_inner()).0;
    }
    *w = false;
}

fn cert_key(id: i64) -> String {
    format!("secret.server.{id}.certificate")
}

fn secret_key(id: i64) -> String {
    format!("secret.server.{id}.password")
}

fn cert_file(id: i64) -> Option<PathBuf> {
    Some(CTX.get()?.data_dir.join("certs").join(format!("{id}.p12")))
}

/// The client certificate saved for a server, and its password.
fn saved_cert(conn: &Connection, id: i64) -> Option<(Vec<u8>, String)> {
    let p12 = fs::read(cert_file(id)?).ok()?;
    Some((p12, secrets::get(conn, &cert_key(id)).unwrap_or_default()))
}

fn forget_cert(conn: &Connection, id: i64) {
    let _ = secrets::delete(conn, &cert_key(id));
    if let Some(f) = cert_file(id) {
        let _ = fs::remove_file(f);
    }
}

pub fn client(conn: &Connection, id: i64) -> Result<Client> {
    if let Some(c) = CTX.get().and_then(|x| x.clients.lock().ok()?.get(&id).cloned()) {
        return Ok(c);
    }
    let (url, user, auth, extensions): (String, String, String, String) = conn
        .query_row("SELECT url, username, auth, extensions FROM sources WHERE id = ?1", [id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })
        .optional()?
        .ok_or_else(|| anyhow!("no such server"))?;
    let secret = secrets::get(conn, &secret_key(id)).ok_or_else(|| anyhow!("The password for {url} isn't in the keychain any more. Sign in again in Settings → Library."))?;
    let mut c = Client::new(&url, &user, if auth == "apikey" { Auth::ApiKey(secret) } else { Auth::Password(secret) });
    let has = |ext| extensions.split(',').any(|e| e.trim() == ext);
    c.form_post = has("formPost");
    c.song_lyrics = has("songLyrics");
    c.index_based_queue = has("indexBasedQueue");
    if let Some((p12, pw)) = saved_cert(conn, id) {
        c = c.with_identity(&p12, &pw)?;
    }
    if let Some(x) = CTX.get() {
        x.clients.lock().unwrap_or_else(|e| e.into_inner()).insert(id, c.clone());
    }
    Ok(c)
}

fn forget_client(id: i64) {
    if let Some(x) = CTX.get() {
        x.clients.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceRow {
    pub id: i64,
    pub name: String,
    pub url: String,
    pub username: String,
    pub server: String,
    pub version: String,
    pub last_sync: Option<i64>,
    pub error: Option<String>,
    pub tracks: i64,
    pub pinned: i64,
    pub waiting: i64,
    /// Songs the server stopped listing that were kept, because there were so many.
    pub missing: i64,
}

pub fn sources(conn: &Connection) -> Result<Vec<SourceRow>> {
    let mut stmt = conn.prepare(
        "SELECT s.id, s.name, s.url, s.username, s.server, s.version, s.last_sync, s.error,
            (SELECT COUNT(*) FROM remote_tracks r WHERE r.source_id = s.id),
            (SELECT COUNT(*) FROM remote_tracks r WHERE r.source_id = s.id AND r.state IN ('pinned', 'local-only')),
            (SELECT COUNT(*) FROM remote_outbox o WHERE o.source_id = s.id), s.missing
         FROM sources s ORDER BY s.id",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(SourceRow {
            id: r.get(0)?,
            name: r.get(1)?,
            url: r.get(2)?,
            username: r.get(3)?,
            server: r.get(4)?,
            version: r.get(5)?,
            last_sync: r.get(6)?,
            error: r.get(7)?,
            tracks: r.get(8)?,
            pinned: r.get(9)?,
            waiting: r.get(10)?,
            missing: r.get(11)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn add_source(conn: &Connection, url: &str, username: &str, password: &str) -> Result<i64> {
    add_source_with(conn, url, username, password, None)
}

/// `cert` is a client certificate: the .p12 file's bytes and its password.
/// A server that's already there only gets the new login and keeps its songs:
/// that's how people sign in again after the keychain lost the old one.
pub fn add_source_with(conn: &Connection, url: &str, username: &str, password: &str, cert: Option<(&[u8], &str)>) -> Result<i64> {
    let blank = Client::new(url, username, Auth::Password(String::new()));
    let known: Option<i64> = conn
        .query_row("SELECT id FROM sources WHERE url = ?1 AND username = ?2", params![blank.base, username], |r| r.get(0))
        .optional()?;
    // No certificate picked: the one from last time, unless its password is gone too.
    let saved = known.filter(|_| cert.is_none()).and_then(|id| saved_cert(conn, id));
    let locked = saved.as_ref().is_some_and(|(p12, pw)| blank.with_identity(p12, pw).is_err());
    let cert = cert.or(saved.as_ref().filter(|_| !locked).map(|(p12, pw)| (p12.as_slice(), pw.as_str())));
    let make = |auth: Auth| -> Result<Client> {
        let c = Client::new(url, username, auth);
        match cert {
            Some((p12, pw)) => c.with_identity(p12, pw),
            None => Ok(c),
        }
    };
    let probe = make(Auth::Password(password.into()))?;
    let first = probe.ping();
    let (client, info) = match first {
        Ok(info) if !username.is_empty() => (probe, info),
        _ => {
            let keyed = make(Auth::ApiKey(password.into()))?;
            match keyed.ping() {
                Ok(info) if info.extensions.iter().any(|e| e == "apiKeyAuthentication") => (keyed, info),
                _ => (probe, first.map_err(|e| if locked { anyhow!("{e}. This server had a client certificate: choose it again too.") } else { e })?),
            }
        }
    };
    let host = client.base.split("://").nth(1).unwrap_or(&client.base).to_string();
    let auth = if matches!(client.auth, Auth::ApiKey(_)) { "apikey" } else { "password" };
    let extensions = info.extensions.join(",");
    let mut chars = info.kind.chars();
    let name = match chars.next() {
        None => host.clone(),
        Some(c) => format!("{}{} on {host}", c.to_uppercase(), chars.as_str()),
    };
    let id = match known {
        Some(id) => id,
        None => {
            conn.execute(
                "INSERT INTO sources (name, url, username, auth, server, version, extensions) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![name, client.base, username, auth, info.kind, info.version, extensions],
            )?;
            conn.last_insert_rowid()
        }
    };
    let stored = (|| -> Result<()> {
        secrets::set(conn, &secret_key(id), password).map_err(|e| anyhow!(e))?;
        if let Some((p12, pw)) = cert {
            let dir = ctx()?.data_dir.join("certs");
            fs::create_dir_all(&dir)?;
            fs::write(dir.join(format!("{id}.p12")), p12)?;
            secrets::set(conn, &cert_key(id), pw).map_err(|e| anyhow!(e))?;
        }
        Ok(())
    })();
    if let Err(e) = stored {
        if known.is_none() {
            conn.execute("DELETE FROM sources WHERE id = ?1", [id])?;
            let _ = secrets::delete(conn, &secret_key(id));
        }
        bail!(e);
    }
    if known.is_some() {
        if cert.is_none() {
            forget_cert(conn, id);
        }
        conn.execute(
            "UPDATE sources SET auth = ?2, server = ?3, version = ?4, extensions = ?5, error = NULL WHERE id = ?1",
            params![id, auth, info.kind, info.version, extensions],
        )?;
        forget_client(id);
    }
    Ok(id)
}

pub fn set_error(conn: &Connection, id: i64, error: Option<&str>) -> Result<()> {
    conn.execute("UPDATE sources SET error = ?2 WHERE id = ?1", params![id, error])?;
    Ok(())
}

pub fn remove_source(conn: &mut Connection, id: i64, keep: Option<&Path>) -> Result<RemoveReport> {
    let kept_files: Vec<(i64, String, Track)> = {
        let mut stmt = conn.prepare(
            "SELECT track_id, file FROM remote_tracks
             WHERE source_id = ?1 AND file IS NOT NULL AND state IN ('pinned', 'local-only')",
        )?;
        let rows = stmt.query_map([id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        let rows: Vec<(i64, String)> = rows.collect::<rusqlite::Result<_>>()?;
        let mut out = Vec::new();
        for (tid, file) in rows {
            if let Some(t) = db::track_by_id(conn, tid)? {
                out.push((tid, file, t));
            }
        }
        out
    };
    let mut report = RemoveReport::default();
    if let Some(dir) = keep {
        // Each file is saved as a local song as soon as it has moved, so a
        // full disk halfway leaves the rest with the server, ready to retry.
        let folder = dir.to_string_lossy().to_string();
        if !kept_files.is_empty() {
            conn.execute("INSERT OR IGNORE INTO folders (path, scanned) VALUES (?1, 1)", [&folder])?;
            report.folder = Some(folder);
        }
        for (track_id, file, t) in &kept_files {
            let dest = unique_path(&dir.join(safe(&t.album_artist_or_artist())).join(safe(&t.album)).join(file_name(t, file)));
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            if fs::rename(file, &dest).is_err() {
                if let Err(e) = fs::copy(file, &dest) {
                    let _ = fs::remove_file(&dest);
                    return Err(e).with_context(|| format!("Couldn't keep {}", t.title));
                }
                let _ = fs::remove_file(file);
            }
            let tx = conn.transaction()?;
            tx.execute(
                "UPDATE tracks SET path = ?2, mtime = ?3 WHERE id = ?1",
                params![track_id, dest.to_string_lossy(), crate::meta::file_mtime(&dest)],
            )?;
            tx.execute("DELETE FROM remote_tracks WHERE track_id = ?1", [track_id])?;
            tx.commit()?;
            report.kept += 1;
        }
    }
    let tx = conn.transaction()?;
    if keep.is_none() {
        for (_, file, _) in &kept_files {
            if fs::remove_file(file).is_ok() {
                report.deleted += 1;
            }
        }
    }
    report.removed =
        tx.execute("DELETE FROM tracks WHERE id IN (SELECT track_id FROM remote_tracks WHERE source_id = ?1)", [id])?;
    tx.execute("DELETE FROM sources WHERE id = ?1", [id])?;
    tx.commit()?;
    let _ = secrets::delete(conn, &secret_key(id));
    forget_cert(conn, id);
    forget_client(id);
    if let Ok(c) = ctx() {
        let _ = fs::remove_dir_all(c.data_dir.join("offline").join(id.to_string()));
        let prefix = format!("{id}-");
        for e in fs::read_dir(c.data_dir.join("covers")).into_iter().flatten().flatten() {
            if e.file_name().to_string_lossy().starts_with(&prefix) {
                let _ = fs::remove_file(e.path());
            }
        }
    }
    Ok(report)
}

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveReport {
    pub kept: usize,
    pub deleted: usize,
    pub removed: usize,
    pub folder: Option<String>,
}

impl Track {
    fn album_artist_or_artist(&self) -> String {
        if self.album_artist.is_empty() { self.artist.clone() } else { self.album_artist.clone() }
    }
}

fn safe(s: &str) -> String {
    crate::sync::safe_name(s, "Unknown")
}

fn file_name(t: &Track, file: &str) -> String {
    let ext = Path::new(file).extension().and_then(|e| e.to_str()).unwrap_or("bin");
    let title = if t.title.is_empty() { "Untitled".to_string() } else { safe(&t.title) };
    match t.track_no {
        Some(n) => format!("{n:02} {title}.{ext}"),
        None => format!("{title}.{ext}"),
    }
}

fn unique_path(p: &Path) -> PathBuf {
    if !p.exists() {
        return p.to_path_buf();
    }
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
    (2..).map(|n| p.with_file_name(format!("{stem} ({n}).{ext}"))).find(|q| !q.exists()).unwrap_or_else(|| p.into())
}

pub struct Pulled {
    pub songs: Vec<Song>,
    pub playlists: Vec<Playlist>,
}

pub fn pull(client: &Client, progress: &dyn Fn(usize)) -> Result<Pulled> {
    let mut songs = Vec::new();
    loop {
        let page = client.songs_page(songs.len(), PAGE)?;
        let n = page.len();
        songs.extend(page);
        progress(songs.len());
        if n < PAGE {
            break;
        }
    }
    if songs.is_empty() {
        let mut offset = 0;
        loop {
            let ids = client.album_ids_page(offset, PAGE)?;
            for id in &ids {
                songs.extend(client.album(id)?.song);
                progress(songs.len());
            }
            if ids.len() < PAGE {
                break;
            }
            offset += ids.len();
        }
    }
    songs.retain(|s| !s.is_video.unwrap_or(false) && !s.id.is_empty());
    let mut playlists = Vec::new();
    for p in client.playlists()? {
        let mut full = client.playlist(&p.id)?;
        if p.readonly.unwrap_or(false) {
            full.readonly = Some(true);
        }
        playlists.push(full);
    }
    Ok(Pulled { songs, playlists })
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SyncReport {
    pub added: usize,
    pub removed: usize,
    pub tracks: usize,
    pub playlists: usize,
    pub missing: usize,
    /// New paths of songs whose id changed, by track id.
    #[serde(skip)]
    pub renamed: HashMap<i64, String>,
}

/// A hash of a server's songs and linked playlists as stored here, to tell whether a sync changed anything.
pub fn fingerprint(conn: &Connection, source: i64) -> Result<u64> {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let mut stmt = conn.prepare("SELECT t.* FROM tracks t JOIN remote_tracks r ON r.track_id = t.id WHERE r.source_id = ?1 ORDER BY t.id")?;
    let cols = stmt.column_count();
    let mut rows = stmt.query([source])?;
    while let Some(row) = rows.next()? {
        for i in 0..cols {
            format!("{:?}", row.get_ref(i)?).hash(&mut h);
        }
    }
    "playlists".hash(&mut h);
    let mut pls = conn.prepare(
        "SELECT p.id, p.name, r.readonly
         FROM playlists p
         JOIN remote_playlists r ON r.playlist_id = p.id
         WHERE r.source_id = ?1
         ORDER BY p.id",
    )?;
    let mut tracks = conn.prepare("SELECT track_id FROM playlist_tracks WHERE playlist_id = ?1 ORDER BY position")?;
    let mut pl_rows = pls.query([source])?;
    while let Some(row) = pl_rows.next()? {
        let id: i64 = row.get(0)?;
        let name: String = row.get(1)?;
        let readonly: bool = row.get(2)?;
        (id, name, readonly).hash(&mut h);
        let mut tids = tracks.query([id])?;
        let mut count = 0usize;
        while let Some(tr) = tids.next()? {
            tr.get::<_, i64>(0)?.hash(&mut h);
            count += 1;
        }
        count.hash(&mut h);
    }
    Ok(h.finish())
}

pub fn path_for(source: i64, remote_id: &str) -> String {
    format!("{SCHEME}{source}/{remote_id}")
}

pub fn parse_path(path: &str) -> Option<(i64, &str)> {
    let (sid, rid) = path.strip_prefix(SCHEME)?.split_once('/')?;
    Some((sid.parse().ok()?, rid))
}

pub fn is_remote(path: &str) -> bool {
    path.starts_with(SCHEME)
}

fn to_track(source: i64, s: &Song) -> Track {
    let pick = |a: &Option<String>, b: &str| a.clone().filter(|x| !x.is_empty()).unwrap_or_else(|| b.to_string());
    Track {
        id: 0,
        path: path_for(source, &s.id),
        title: s.title.clone(),
        artist: pick(&s.display_artist, &s.artist),
        album_artist: s.display_album_artist.clone().unwrap_or_default(),
        album: s.album.clone(),
        genre: s.genre.clone().unwrap_or_default(),
        composer: s.display_composer.clone().unwrap_or_default(),
        comment: s.comment.clone().unwrap_or_default(),
        year: s.year.filter(|y| *y > 0),
        track_no: s.track.filter(|n| *n > 0),
        disc_no: s.disc_number.filter(|n| *n > 0),
        duration: s.duration.unwrap_or(0.0),
        bitrate: s.bit_rate.filter(|b| *b > 0),
        sample_rate: s.sampling_rate.filter(|r| *r > 0),
        format: s.suffix.clone().unwrap_or_default().to_ascii_uppercase(),
        rating: 0,
        play_count: 0,
        last_played: None,
        date_added: s.created.as_deref().and_then(parse_time).unwrap_or_else(now_secs),
        mtime: 0,
        has_art: s.cover_art.is_some(),
        loved: false,
        inbox: false,
        bit_depth: s.bit_depth.filter(|b| *b > 0),
        rg: Default::default(),
        bpm: None,
        grit: None,
        punch: None,
        density: None,
    }
}

/// More songs gone at once than people usually delete: the server is probably
/// still scanning, or can't reach one of its drives.
fn too_many_gone(gone: usize, had: usize) -> bool {
    (gone > 10 && gone * 2 > had) || (gone > 50 && gone * 10 > had)
}

/// Songs the server now lists under another id: (track id, old id, the song).
/// Songs that look the same are paired only if there are as many as before.
fn renamed<'a>(
    conn: &Connection,
    source: i64,
    known: &HashMap<String, (i64, String)>,
    songs: &'a [Song],
) -> Result<Vec<(i64, String, &'a Song)>> {
    let listed: HashSet<&str> = songs.iter().map(|s| s.id.as_str()).collect();
    let mut gone: Vec<(i64, &String)> = known.iter().filter(|(rid, _)| !listed.contains(rid.as_str())).map(|(rid, (id, _))| (*id, rid)).collect();
    if gone.is_empty() {
        return Ok(Vec::new());
    }
    gone.sort();
    let key = |t: Track| (t.title, t.artist, t.album, t.disc_no, t.track_no, t.duration.round() as i64);
    let mut new: HashMap<_, Vec<&Song>> = HashMap::new();
    let mut counted = HashSet::new();
    for s in songs.iter().filter(|s| !known.contains_key(&s.id)) {
        if counted.insert(&s.id) {
            new.entry(key(to_track(source, s))).or_default().push(s);
        }
    }
    let mut old: HashMap<_, Vec<i64>> = HashMap::new();
    for t in db::tracks_by_ids(conn, &gone.iter().map(|g| g.0).collect::<Vec<_>>())? {
        let id = t.id;
        old.entry(key(t)).or_default().push(id);
    }
    let old_ids: HashMap<i64, &String> = gone.into_iter().collect();
    let mut pairs = Vec::new();
    for (k, ids) in old {
        if let Some(songs) = new.get(&k).filter(|n| n.len() == ids.len()) {
            pairs.extend(ids.iter().zip(songs).map(|(id, s)| (*id, old_ids[id].clone(), *s)));
        }
    }
    Ok(pairs)
}

/// Bring the library in line with what the server sent. If too many songs are
/// missing from it, they and the playlists stay as they were, until the user
/// has `agreed` to lose that many.
pub fn apply(conn: &mut Connection, source: i64, pulled: &Pulled, agreed: usize) -> Result<SyncReport> {
    let tx = conn.transaction()?;
    let mut report = SyncReport::default();
    let mut known: HashMap<String, (i64, String)> = {
        let mut stmt = tx.prepare("SELECT remote_id, track_id, state FROM remote_tracks WHERE source_id = ?1")?;
        let rows = stmt.query_map([source], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    // A server mid-rescan, or with its music drive missing, answers with
    // nothing; taking that at its word would empty playlists.
    if pulled.songs.is_empty() && !known.is_empty() {
        bail!("The server sent no songs, so its songs were kept. Try again once it has finished scanning.");
    }
    for (id, old, s) in renamed(&tx, source, &known, &pulled.songs)? {
        let path = path_for(source, &s.id);
        tx.execute("UPDATE tracks SET path = ?2 WHERE id = ?1", params![id, path])?;
        tx.execute(
            "INSERT OR IGNORE INTO remote_pins (source_id, album_id)
             SELECT p.source_id, ?2 FROM remote_tracks r
             JOIN remote_pins p ON p.source_id = r.source_id AND p.album_id = r.album_id
             WHERE r.track_id = ?1 AND ?2 IS NOT NULL",
            params![id, s.album_id],
        )?;
        tx.execute("UPDATE remote_tracks SET remote_id = ?2 WHERE track_id = ?1", params![id, s.id])?;
        tx.execute(
            "UPDATE remote_outbox SET target = ?3 WHERE source_id = ?1 AND target = ?2 AND kind IN ('play', 'love', 'rating')",
            params![source, old, s.id],
        )?;
        if let Some(row) = known.remove(&old) {
            known.insert(s.id.clone(), row);
        }
        report.renamed.insert(id, path);
    }
    // Changes still on their way to the server win over what it just said.
    let waiting: HashMap<(String, String), i64> = {
        let mut stmt = tx.prepare("SELECT kind, target, COUNT(*) FROM remote_outbox WHERE source_id = ?1 GROUP BY kind, target")?;
        let rows = stmt.query_map([source], |r| Ok(((r.get(0)?, r.get(1)?), r.get(2)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let pending = |kind: &str, id: &str| waiting.get(&(kind.to_string(), id.to_string())).copied().unwrap_or(0);
    let mut seen = HashSet::new();
    let mut ids: HashMap<String, i64> = HashMap::new();
    {
        let mut state = tx.prepare(
            "UPDATE tracks SET
                rating = CASE WHEN ?2 THEN rating ELSE ?3 END,
                loved = CASE WHEN ?4 THEN loved ELSE ?5 END,
                play_count = ?6,
                last_played = CASE WHEN ?7 IS NULL THEN last_played ELSE MAX(COALESCE(last_played, 0), ?7) END
             WHERE id = ?1",
        )?;
        let mut link = tx.prepare(
            "INSERT INTO remote_tracks (track_id, source_id, remote_id, album_id, cover_id, suffix, size)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(track_id) DO UPDATE SET album_id = excluded.album_id, cover_id = excluded.cover_id,
                suffix = excluded.suffix, size = excluded.size,
                state = CASE WHEN state = 'local-only' THEN 'pinned' ELSE state END",
        )?;
        for s in &pulled.songs {
            if !seen.insert(s.id.clone()) {
                continue;
            }
            let id = db::upsert_track(&tx, &to_track(source, s))?;
            if !known.contains_key(&s.id) {
                report.added += 1;
            }
            let rating = s.user_rating.unwrap_or(0).min(5) * 2;
            let plays = s.play_count.unwrap_or(0) as i64 + pending("play", &s.id);
            let played = s.played.as_deref().and_then(parse_time);
            state.execute(params![
                id,
                pending("rating", &s.id) > 0,
                rating,
                pending("love", &s.id) > 0,
                s.starred.is_some(),
                plays,
                played
            ])?;
            link.execute(params![id, source, s.id, s.album_id, s.cover_art, s.suffix.clone().unwrap_or_default(), s.size.map(|n| n as i64)])?;
            ids.insert(s.id.clone(), id);
        }
    }
    let (offline, gone): (Vec<_>, Vec<_>) =
        known.iter().filter(|(rid, _)| !seen.contains(*rid)).map(|(_, row)| row).partition(|(_, state)| state == "pinned" || state == "local-only");
    if gone.len() > agreed && too_many_gone(gone.len(), known.len()) {
        report.missing = gone.len();
    } else {
        for (track_id, _) in offline {
            tx.execute("UPDATE remote_tracks SET state = 'local-only' WHERE track_id = ?1", [track_id])?;
        }
        for (track_id, _) in &gone {
            tx.execute("DELETE FROM tracks WHERE id = ?1", [track_id])?;
        }
        report.removed = gone.len();
        report.playlists = apply_playlists(&tx, source, &pulled.playlists, &ids, &waiting)?;
    }
    tx.execute(
        "UPDATE remote_tracks SET state = 'downloading'
         WHERE source_id = ?1 AND state = 'remote'
           AND album_id IN (SELECT album_id FROM remote_pins WHERE source_id = ?1)",
        [source],
    )?;
    tx.execute(
        "UPDATE sources SET last_sync = ?2, error = NULL, missing = ?3 WHERE id = ?1",
        params![source, now_secs(), report.missing as i64],
    )?;
    tx.commit()?;
    report.tracks = seen.len();
    Ok(report)
}

fn apply_playlists(
    tx: &Transaction,
    source: i64,
    lists: &[Playlist],
    ids: &HashMap<String, i64>,
    waiting: &HashMap<(String, String), i64>,
) -> Result<usize> {
    let linked: HashMap<String, i64> = {
        let mut stmt = tx.prepare("SELECT remote_id, playlist_id FROM remote_playlists WHERE source_id = ?1")?;
        let rows = stmt.query_map([source], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut seen = HashSet::new();
    for p in lists {
        seen.insert(p.id.clone());
        let readonly = p.readonly.unwrap_or(false);
        let (local, existing) = match linked.get(&p.id) {
            Some(&id) => {
                tx.execute("UPDATE remote_playlists SET readonly = ?2 WHERE playlist_id = ?1", params![id, readonly])?;
                if waiting.contains_key(&("playlist".to_string(), id.to_string())) {
                    continue;
                }
                tx.execute("UPDATE playlists SET name = ?2 WHERE id = ?1", params![id, p.name])?;
                (id, true)
            }
            None => {
                tx.execute(
                    "INSERT INTO playlists (name, kind, created) VALUES (?1, 'manual', ?2)",
                    params![p.name, p.changed.as_deref().and_then(parse_time).unwrap_or_else(now_secs)],
                )?;
                let id = tx.last_insert_rowid();
                tx.execute(
                    "INSERT INTO remote_playlists (playlist_id, source_id, remote_id, readonly) VALUES (?1, ?2, ?3, ?4)",
                    params![id, source, p.id, readonly],
                )?;
                (id, false)
            }
        };
        let server: Vec<i64> = p.entry.iter().filter_map(|s| ids.get(&s.id).copied()).collect();
        let merged = if existing {
            let old: Vec<(i64, bool)> = {
                let mut stmt = tx.prepare_cached(
                    "SELECT p.track_id, r.track_id IS NOT NULL
                     FROM playlist_tracks p
                     LEFT JOIN remote_tracks r ON r.track_id = p.track_id AND r.source_id = ?2
                     WHERE p.playlist_id = ?1
                     ORDER BY p.position",
                )?;
                let rows = stmt.query_map(params![local, source], |r| Ok((r.get(0)?, r.get(1)?)))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            merge_playlist(&old, &server)
        } else {
            server
        };
        tx.execute("DELETE FROM playlist_tracks WHERE playlist_id = ?1", [local])?;
        let mut ins = tx.prepare_cached("INSERT INTO playlist_tracks (playlist_id, track_id, position) VALUES (?1, ?2, ?3)")?;
        for (pos, tid) in merged.iter().enumerate() {
            ins.execute(params![local, tid, pos as i64])?;
        }
    }
    for (rid, local) in &linked {
        if !seen.contains(rid) && !waiting.contains_key(&("playlist".to_string(), local.to_string())) {
            tx.execute("DELETE FROM playlists WHERE id = ?1", [local])?;
        }
    }
    Ok(seen.len())
}

/// Merge a server's playlist with entries from `old` that aren't from this source.
/// Each item in `old` is `(track_id, from_this_source)`.
fn merge_playlist(old: &[(i64, bool)], server: &[i64]) -> Vec<i64> {
    if !old.iter().any(|&(_, ours)| !ours) {
        return server.to_vec();
    }
    let mut seen: HashMap<i64, usize> = HashMap::new();
    let mut pos: HashMap<(i64, usize), usize> = HashMap::new();
    for (i, &tid) in server.iter().enumerate() {
        let n = seen.entry(tid).or_insert(0);
        pos.insert((tid, *n), i);
        *n += 1;
    }
    seen.clear();
    let mut start: Vec<i64> = Vec::new();
    let mut after: Vec<Vec<i64>> = vec![Vec::new(); server.len()];
    let mut anchor: Option<usize> = None;
    for &(tid, ours) in old {
        if ours {
            let n = seen.entry(tid).or_insert(0);
            if let Some(&i) = pos.get(&(tid, *n)) {
                anchor = Some(i);
            }
            *n += 1;
        } else {
            match anchor {
                Some(i) => after[i].push(tid),
                None => start.push(tid),
            }
        }
    }
    let mut out = Vec::with_capacity(server.len() + start.len() + after.iter().map(Vec::len).sum::<usize>());
    out.extend(start);
    for (&tid, kept) in server.iter().zip(after) {
        out.push(tid);
        out.extend(kept);
    }
    out
}

pub fn states(conn: &Connection) -> Result<(Vec<i64>, Vec<String>)> {
    let mut stmt = conn.prepare("SELECT track_id, state FROM remote_tracks")?;
    let mut ids = Vec::new();
    let mut st = Vec::new();
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (i, s) = row?;
        ids.push(i);
        st.push(s);
    }
    Ok((ids, st))
}

pub(crate) fn remote_of(conn: &Connection, track_id: i64) -> Result<Option<(i64, String)>> {
    Ok(conn
        .query_row("SELECT source_id, remote_id FROM remote_tracks WHERE track_id = ?1", [track_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?)
}

pub fn track_client(conn: &Connection, track_id: i64) -> Result<Option<(Client, String)>> {
    let Some((source, rid)) = remote_of(conn, track_id)? else {
        return Ok(None);
    };
    Ok(Some((client(conn, source)?, rid)))
}

fn queue(conn: &Connection, source: i64, kind: &str, target: &str, value: i64, replace: bool) -> Result<()> {
    if replace {
        conn.execute("DELETE FROM remote_outbox WHERE source_id = ?1 AND kind = ?2 AND target = ?3", params![source, kind, target])?;
    }
    conn.execute(
        "INSERT INTO remote_outbox (source_id, kind, target, value, at) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![source, kind, target, value, now_secs()],
    )?;
    Ok(())
}

pub fn note_play(conn: &Connection, track_id: i64, when: i64) -> Result<()> {
    if let Some((source, rid)) = remote_of(conn, track_id)? {
        queue(conn, source, "play", &rid, when, false)?;
        poke();
    }
    Ok(())
}

/// Tell the song's server it started playing. Not queued: once the song is
/// over there's nothing left to tell.
pub fn now_playing(track_id: i64) {
    let Ok(c) = ctx() else { return };
    std::thread::spawn(move || {
        let sent = (|| -> Result<()> {
            let conn = db::open(&c.db_path)?;
            let Some((source, rid)) = remote_of(&conn, track_id)? else { return Ok(()) };
            client(&conn, source)?.now_playing(&rid)
        })();
        if let Err(e) = sent {
            eprintln!("mirror: now playing: {e:#}");
        }
    });
}

pub fn queue_love(conn: &Connection, ids: &[i64], loved: bool) -> Result<()> {
    let mut any = false;
    for id in ids {
        if let Some((source, rid)) = remote_of(conn, *id)? {
            queue(conn, source, "love", &rid, loved as i64, true)?;
            any = true;
        }
    }
    if any {
        poke();
    }
    Ok(())
}

/// Subsonic ratings are whole stars, so half stars round up (C3), here too.
pub fn queue_rating(conn: &Connection, ids: &[i64], rating: u8) -> Result<()> {
    let stars = rating.min(10).div_ceil(2);
    let mut any = false;
    for id in ids {
        if let Some((source, rid)) = remote_of(conn, *id)? {
            queue(conn, source, "rating", &rid, stars as i64, true)?;
            conn.execute("UPDATE tracks SET rating = ?2 WHERE id = ?1", params![id, stars * 2])?;
            any = true;
        }
    }
    if any {
        poke();
    }
    Ok(())
}

fn playlist_source(conn: &Connection, playlist: i64) -> Result<Option<i64>> {
    if let Some(s) = conn.query_row("SELECT source_id FROM remote_playlists WHERE playlist_id = ?1", [playlist], |r| r.get(0)).optional()? {
        return Ok(Some(s));
    }
    let kind: Option<String> = conn.query_row("SELECT kind FROM playlists WHERE id = ?1", [playlist], |r| r.get(0)).optional()?;
    if kind.as_deref() != Some("manual") {
        return Ok(None);
    }
    let (n, local, sources, source): (i64, i64, i64, Option<i64>) = conn.query_row(
        "SELECT COUNT(*), SUM(r.track_id IS NULL), COUNT(DISTINCT r.source_id), MIN(r.source_id)
         FROM playlist_tracks p LEFT JOIN remote_tracks r ON r.track_id = p.track_id WHERE p.playlist_id = ?1",
        [playlist],
        |r| Ok((r.get(0)?, r.get::<_, Option<i64>>(1)?.unwrap_or(0), r.get(2)?, r.get(3)?)),
    )?;
    Ok(if n > 0 && local == 0 && sources == 1 { source } else { None })
}

pub fn queue_playlist(conn: &Connection, playlist: i64) -> Result<()> {
    if let Some(source) = playlist_source(conn, playlist)? {
        queue(conn, source, "playlist", &playlist.to_string(), 0, true)?;
        poke();
    }
    Ok(())
}

pub fn queue_playlist_delete(conn: &Connection, playlist: i64) -> Result<()> {
    let linked: Option<(i64, String)> = conn
        .query_row("SELECT source_id, remote_id FROM remote_playlists WHERE playlist_id = ?1", [playlist], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    conn.execute("DELETE FROM remote_outbox WHERE kind = 'playlist' AND target = ?1", [playlist.to_string()])?;
    if let Some((source, rid)) = linked {
        queue(conn, source, "playlist-delete", &rid, 0, true)?;
        poke();
    }
    Ok(())
}

struct Waiting {
    id: i64,
    source: i64,
    kind: String,
    target: String,
    value: i64,
    /// The next sync may still find its song: it has a new id, or is missing.
    unsure: bool,
    synced: i64,
}

#[derive(Debug, Default)]
pub struct Flushed {
    pub sent: usize,
    pub refused: Vec<String>,
}

/// Send what's waiting, oldest first. A change the server refuses is dropped,
/// unless it's for a song the next sync may still find: then it's tried again
/// after that sync. One that couldn't be sent stops that server's queue until
/// next time.
pub fn flush(conn: &Connection) -> Result<Flushed> {
    // The worker and syncs both flush; two at once would send each change twice.
    static FLUSHING: Mutex<()> = Mutex::new(());
    let _one = FLUSHING.lock().unwrap_or_else(|e| e.into_inner());
    let rows: Vec<Waiting> = {
        let mut stmt = conn.prepare(
            "SELECT o.id, o.source_id, o.kind, o.target, o.value, o.at > COALESCE(s.last_sync, 0) OR s.missing > 0, COALESCE(s.last_sync, 0)
             FROM remote_outbox o JOIN sources s ON s.id = o.source_id
             WHERE o.waited IS NOT COALESCE(s.last_sync, 0) ORDER BY o.id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(Waiting {
                id: r.get(0)?,
                source: r.get(1)?,
                kind: r.get(2)?,
                target: r.get(3)?,
                value: r.get(4)?,
                unsure: r.get(5)?,
                synced: r.get(6)?,
            })
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut out = Flushed::default();
    let mut stopped: HashSet<i64> = HashSet::new();
    for w in rows {
        if stopped.contains(&w.source) {
            continue;
        }
        let result = client(conn, w.source).and_then(|c| send(conn, &c, &w));
        match result {
            Ok(()) => {
                conn.execute("DELETE FROM remote_outbox WHERE id = ?1", [w.id])?;
                set_error(conn, w.source, None)?;
                out.sent += 1;
            }
            Err(e) if w.unsure && e.is::<NotFound>() => {
                conn.execute("UPDATE remote_outbox SET waited = ?2 WHERE id = ?1", [w.id, w.synced])?;
            }
            Err(e) if e.to_string().starts_with("The server refused") => {
                let msg = e.to_string();
                eprintln!("mirror: dropping {} {}: {msg}", w.kind, w.target);
                conn.execute("DELETE FROM remote_outbox WHERE id = ?1", [w.id])?;
                // Nothing new for a song that only has its offline copy left.
                if !(e.is::<NotFound>() && only_here(conn, &w)?) {
                    out.refused.push(refused_message(conn, &w, &msg));
                }
            }
            Err(e) => {
                set_error(conn, w.source, Some(&e.to_string()))?;
                stopped.insert(w.source);
            }
        }
    }
    Ok(out)
}

fn only_here(conn: &Connection, w: &Waiting) -> Result<bool> {
    let song = matches!(w.kind.as_str(), "play" | "love" | "rating");
    let mut stmt = conn.prepare_cached("SELECT 1 FROM remote_tracks WHERE source_id = ?1 AND remote_id = ?2 AND state = 'local-only'")?;
    Ok(song && stmt.exists(params![w.source, w.target])?)
}

fn refused_reason(msg: &str) -> &str {
    let body = msg.strip_prefix("The server refused ").unwrap_or(msg);
    let reason = body.split_once(": ").map_or(body, |(_, r)| r);
    reason.trim().trim_end_matches('.')
}

fn refused_message(conn: &Connection, w: &Waiting, err: &str) -> String {
    let reason = refused_reason(err);
    match w.kind.as_str() {
        "playlist" => {
            let name: Option<String> = w
                .target
                .parse::<i64>()
                .ok()
                .and_then(|id| {
                    conn.query_row("SELECT name FROM playlists WHERE id = ?1", [id], |r| r.get::<_, String>(0))
                        .optional()
                        .ok()
                        .flatten()
                })
                .filter(|s| !s.is_empty());
            match name {
                Some(name) => format!(
                    r#"The server refused the change to the playlist "{name}": {reason}. It goes back to the server's version at the next sync."#
                ),
                None => format!(
                    "The server refused the change to a playlist: {reason}. It goes back to the server's version at the next sync."
                ),
            }
        }
        "playlist-delete" => {
            format!("The server refused to delete a playlist: {reason}. It comes back at the next sync.")
        }
        "love" | "rating" | "play" => {
            let title: Option<String> = conn
                .query_row(
                    "SELECT t.title FROM remote_tracks r JOIN tracks t ON t.id = r.track_id
                     WHERE r.source_id = ?1 AND r.remote_id = ?2",
                    params![w.source, w.target],
                    |r| r.get::<_, String>(0),
                )
                .optional()
                .ok()
                .flatten()
                .filter(|s| !s.is_empty());
            match title {
                Some(title) => format!(r#"The server refused a change to "{title}": {reason}."#),
                None => format!("The server refused a change to a song: {reason}."),
            }
        }
        _ => format!("The server refused a change: {reason}."),
    }
}

/// Navidrome says ok to a heart or play for a song it doesn't know, so the
/// song is asked for first. None if the server can't be asked.
fn ask_for(c: &Client, id: &str) -> Result<Option<Song>> {
    match c.song(id) {
        Err(e) if !e.is::<NotFound>() && ["The server refused", "The server answered with error 4"].iter().any(|m| e.to_string().starts_with(m)) => Ok(None),
        r => r.map(Some),
    }
}

fn send(conn: &Connection, c: &Client, w: &Waiting) -> Result<()> {
    match w.kind.as_str() {
        "play" => {
            // The server may have it already: only its answer got lost last time.
            let last = ask_for(c, &w.target)?.and_then(|s| parse_time(&s.played?));
            if last == Some(w.value) { Ok(()) } else { c.scrobble(&w.target, w.value) }
        }
        "love" => {
            ask_for(c, &w.target)?;
            c.star(&w.target, w.value != 0)
        }
        "rating" => c.set_rating(&w.target, w.value as u8),
        "playlist-delete" => c.delete_playlist(&w.target),
        "playlist" => {
            let local: i64 = w.target.parse()?;
            let Some(name) = conn.query_row("SELECT name FROM playlists WHERE id = ?1", [local], |r| r.get::<_, String>(0)).optional()? else {
                return Ok(());
            };
            let songs: Vec<String> = {
                let mut stmt = conn.prepare(
                    "SELECT r.remote_id FROM playlist_tracks p JOIN remote_tracks r ON r.track_id = p.track_id
                     WHERE p.playlist_id = ?1 AND r.source_id = ?2 ORDER BY p.position",
                )?;
                let rows = stmt.query_map(params![local, w.source], |r| r.get(0))?;
                rows.collect::<rusqlite::Result<_>>()?
            };
            let linked: Option<String> =
                conn.query_row("SELECT remote_id FROM remote_playlists WHERE playlist_id = ?1", [local], |r| r.get(0)).optional()?;
            let (_, short) = c.save_playlist(linked.as_deref(), &name, &songs, |rid| {
                if linked.is_none() {
                    conn.execute(
                        "INSERT OR REPLACE INTO remote_playlists (playlist_id, source_id, remote_id) VALUES (?1, ?2, ?3)",
                        params![local, w.source, rid],
                    )?;
                }
                Ok(())
            })?;
            // Songs with new ids are left out too, so the list goes again after the next sync.
            if short && w.unsure {
                return Err(NotFound("The server refused createPlaylist: it doesn't know all the songs".into()).into());
            }
            Ok(())
        }
        k => bail!("The server refused an unknown change ({k})"),
    }
}

pub fn pin(conn: &Connection, ids: &[i64], albums: bool) -> Result<usize> {
    if albums {
        for id in ids {
            conn.execute(
                "INSERT OR IGNORE INTO remote_pins (source_id, album_id)
                 SELECT source_id, album_id FROM remote_tracks WHERE track_id = ?1 AND album_id IS NOT NULL",
                [id],
            )?;
        }
        conn.execute(
            "UPDATE remote_tracks SET state = 'downloading' WHERE state = 'remote'
               AND EXISTS (SELECT 1 FROM remote_pins p WHERE p.source_id = remote_tracks.source_id AND p.album_id = remote_tracks.album_id)",
            [],
        )?;
    }
    let mut stmt = conn.prepare_cached("UPDATE remote_tracks SET state = 'downloading' WHERE track_id = ?1 AND state = 'remote'")?;
    for id in ids {
        stmt.execute([id])?;
    }
    poke();
    Ok(conn.query_row("SELECT COUNT(*) FROM remote_tracks WHERE state = 'downloading'", [], |r| r.get::<_, i64>(0))? as usize)
}

pub fn unpin(conn: &Connection, ids: &[i64]) -> Result<()> {
    for id in ids {
        let row: Option<(Option<String>, i64, Option<String>)> = conn
            .query_row("SELECT file, source_id, album_id FROM remote_tracks WHERE track_id = ?1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .optional()?;
        let Some((file, source, album)) = row else { continue };
        conn.execute("DELETE FROM remote_pins WHERE source_id = ?1 AND album_id = ?2", params![source, album])?;
        let state: String = conn.query_row("SELECT state FROM remote_tracks WHERE track_id = ?1", [id], |r| r.get(0))?;
        if state == "local-only" {
            conn.execute("DELETE FROM tracks WHERE id = ?1", [id])?;
        } else {
            conn.execute("UPDATE remote_tracks SET state = 'remote', file = NULL WHERE track_id = ?1", [id])?;
        }
        if let Some(f) = file {
            let _ = fs::remove_file(f);
        }
    }
    Ok(())
}

pub fn download_next(conn: &Connection) -> Result<Option<i64>> {
    let next: Option<(i64, i64, String, String)> = conn
        .query_row(
            "SELECT track_id, source_id, remote_id, suffix FROM remote_tracks WHERE state = 'downloading' ORDER BY track_id LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((track_id, source, rid, suffix)) = next else { return Ok(None) };
    let c = ctx()?;
    let tc = transcode(conn, "serverOffline");
    let ext = ext_or(tc.as_ref().map_or(&suffix, |(fmt, _)| fmt));
    let dest = c.data_dir.join("offline").join(source.to_string()).join(format!("{}.{ext}", safe(&rid)));
    fs::create_dir_all(dest.parent().unwrap_or(&c.data_dir))?;
    // Played at the same quality already? Then the stream cache has it.
    let cached = stream_cache_path(source, &rid, &suffix, tc.as_ref())?;
    if fs::rename(&cached, &dest).is_err() || !dest.is_file() {
        let client = client(conn, source)?;
        let request = match &tc {
            Some((fmt, kbps)) => client.stream(&rid, Some((fmt, *kbps))),
            None => client.download(&rid),
        };
        let resp = match request.call() {
            Ok(r) => r,
            // The server answered but won't send this one: unpin it so the rest still come.
            Err(e @ ureq::Error::Status(..)) => {
                conn.execute("UPDATE remote_tracks SET state = 'remote' WHERE track_id = ?1", [track_id])?;
                eprintln!("mirror: not keeping {rid} offline: {}", crate::subsonic::describe(&e));
                return Ok(Some(track_id));
            }
            Err(e) => bail!("Downloading failed: {}", crate::subsonic::describe(&e)),
        };
        if resp.content_type().contains("json") {
            conn.execute("UPDATE remote_tracks SET state = 'remote' WHERE track_id = ?1", [track_id])?;
            eprintln!("mirror: the server refused to send {rid}");
            return Ok(Some(track_id));
        }
        let part = dest.with_extension("part");
        let mut out = fs::File::create(&part)?;
        std::io::copy(&mut resp.into_reader(), &mut out).context("The download broke off")?;
        fs::rename(&part, &dest)?;
    }
    conn.execute(
        "UPDATE remote_tracks SET state = 'pinned', file = ?2 WHERE track_id = ?1 AND state = 'downloading'",
        params![track_id, dest.to_string_lossy()],
    )?;
    Ok(Some(track_id))
}

/// A server song headed for a device sync folder.
pub struct Remote {
    pub source: i64,
    client: Client,
    rid: String,
    transcode: Option<(String, u32)>,
    /// The extension of what arrives.
    pub ext: String,
    /// Its size on the server, and what the manifest records it as.
    pub size: u64,
    pub key: String,
    pub kbps: Option<u32>,
}

/// How a server song is fetched for a sync: the original when `original` (the
/// device converts it itself), else at the "Keep offline as" quality.
pub fn remote_for_sync(conn: &Connection, track_id: i64, original: bool) -> Result<Option<Remote>> {
    let Some((source, rid, suffix, size)) = conn
        .query_row("SELECT source_id, remote_id, suffix, COALESCE(size, 0) FROM remote_tracks WHERE track_id = ?1", [track_id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?))
        })
        .optional()?
    else {
        return Ok(None);
    };
    let transcode = if original { None } else { transcode(conn, "serverOffline") };
    let (ext, key) = match &transcode {
        Some((fmt, kbps)) => (fmt.clone(), format!("server-{fmt}{kbps}")),
        None => (ext_or(&suffix).to_ascii_lowercase(), "server".to_string()),
    };
    let kbps = transcode.as_ref().map(|t| t.1);
    Ok(Some(Remote { source, client: client(conn, source)?, rid, transcode, ext, size: size.max(0) as u64, key, kbps }))
}

/// Whether the server of `r` answers at all, checked once before a sync.
pub fn reachable(r: &Remote) -> bool {
    r.client.ping().is_ok()
}

/// Download `r` into `out`.
pub fn fetch(r: &Remote, out: &mut impl std::io::Write, cancel: &std::sync::atomic::AtomicBool) -> Result<u64> {
    let req = match &r.transcode {
        Some((fmt, kbps)) => r.client.stream(&r.rid, Some((fmt, *kbps))),
        None => r.client.download(&r.rid),
    };
    let resp = req.call().map_err(|e| anyhow!("{}", crate::subsonic::describe(&e)))?;
    if resp.content_type().contains("json") || resp.content_type().contains("xml") {
        bail!("The server refused to send it");
    }
    let mut body = resp.into_reader();
    let mut buf = vec![0u8; 1 << 16];
    let mut total = 0u64;
    loop {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            bail!("cancelled");
        }
        let n = body.read(&mut buf).context("The download broke off")?;
        if n == 0 {
            return Ok(total);
        }
        out.write_all(&buf[..n])?;
        total += n as u64;
    }
}

/// The server's file extension, if it's a plain one. It goes into file names,
/// so anything else (`../`, slashes) becomes "bin".
fn ext_or(suffix: &str) -> &str {
    let plain = !suffix.is_empty() && suffix.len() <= 5 && suffix.bytes().all(|b| b.is_ascii_alphanumeric());
    if plain { suffix } else { "bin" }
}

/// The format and bitrate a setting asks the server to convert to (`serverStream`
/// for playing, `serverOffline` for offline copies), or None for the original.
fn transcode(conn: &Connection, key: &str) -> Option<(String, u32)> {
    let v: String = conn.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0)).optional().ok()??;
    let (fmt, kbps) = v.split_once('-')?;
    Some((fmt.to_string(), kbps.parse().ok()?))
}

fn stream_cache_path(source: i64, rid: &str, suffix: &str, transcode: Option<&(String, u32)>) -> Result<PathBuf> {
    let dir = ctx()?.data_dir.join("stream-cache");
    Ok(match transcode {
        Some((fmt, kbps)) => dir.join(format!("{source}-{}-{fmt}{kbps}.{}", safe(rid), ext_or(fmt))),
        None => dir.join(format!("{source}-{}.{}", safe(rid), ext_or(suffix))),
    })
}

/// Server songs whose audio is already on this computer (kept offline, or
/// streamed not long ago), with the file. Nothing is downloaded.
pub fn local_audio(conn: &Connection) -> Result<Vec<(i64, PathBuf)>> {
    let tc = transcode(conn, "serverStream");
    let mut stmt = conn.prepare("SELECT track_id, source_id, remote_id, suffix, file FROM remote_tracks")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, Option<String>>(4)?)))?;
    let mut out = Vec::new();
    for row in rows {
        let (id, source, rid, suffix, file) = row?;
        let cached = stream_cache_path(source, &rid, &suffix, tc.as_ref())?;
        if let Some(f) = file.map(PathBuf::from).into_iter().chain([cached]).find(|f| f.is_file()) {
            out.push((id, f));
        }
    }
    Ok(out)
}

/// Writes `secs` of a server song from `start` on, converted to small MP3, into
/// `dest`. Servers that can't start partway send the beginning.
pub fn fetch_slice(conn: &Connection, track_id: i64, start: f64, secs: f64, dest: &Path) -> Result<()> {
    const KBPS: u32 = 64;
    let (source, rid) = remote_of(conn, track_id)?.ok_or_else(|| anyhow!("not a server song"))?;
    let req = client(conn, source)?.stream(&rid, Some(("mp3", KBPS))).query("timeOffset", &(start.max(0.0) as u64).to_string());
    let resp = req.call().map_err(|e| anyhow!("{}", crate::subsonic::describe(&e)))?;
    if resp.content_type().contains("json") || resp.content_type().contains("xml") {
        bail!("The server refused to send it");
    }
    let limit = (secs * KBPS as f64 * 125.0) as u64 + (64 << 10);
    let mut out = fs::File::create(dest)?;
    std::io::copy(&mut resp.into_reader().take(limit), &mut out).context("The download broke off")?;
    Ok(())
}

struct Playable {
    track_id: i64,
    source: i64,
    rid: String,
    suffix: String,
    file: Option<String>,
}

fn playable(conn: &Connection, path: &str) -> Result<Playable> {
    let (source, rid) = parse_path(path).ok_or_else(|| anyhow!("not a server song"))?;
    let (track_id, suffix, file) = conn
        .query_row("SELECT track_id, suffix, file FROM remote_tracks WHERE source_id = ?1 AND remote_id = ?2", params![source, rid], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?))
        })
        .optional()?
        .ok_or_else(|| anyhow!("This song isn't in the library any more"))?;
    Ok(Playable { track_id, source, rid: rid.to_string(), suffix, file })
}

/// Kaseki's opener for server songs: the offline copy when there is one, else
/// a stream that plays while it downloads.
pub fn resolve(path: &str) -> Option<Result<(Box<dyn symphonia::core::io::MediaSource>, String), String>> {
    if !is_remote(path) {
        return None;
    }
    Some(open_audio(path).map_err(|e| format!("{e:#}")))
}

fn open_audio(path: &str) -> Result<(Box<dyn symphonia::core::io::MediaSource>, String)> {
    let c = ctx()?;
    let conn = db::open(&c.db_path)?;
    let p = playable(&conn, path)?;
    if let Some((f, path)) = p.file.as_deref().and_then(|f| Some((fs::File::open(f).ok()?, Path::new(f)))) {
        // A converted copy's extension is its real format, not the server's.
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or(&p.suffix).to_ascii_lowercase();
        return Ok((Box::new(f), ext));
    }
    let tc = transcode(&conn, "serverStream");
    let cache = stream_cache_path(p.source, &p.rid, &p.suffix, tc.as_ref())?;
    let client = client(&conn, p.source)?;
    drop(conn);
    if !cache.is_file() {
        stream::trim(&c.data_dir.join("stream-cache"), STREAM_CACHE_MAX);
    }
    let ext = match &tc {
        Some((fmt, _)) => fmt.clone(),
        None => p.suffix.to_ascii_lowercase(),
    };
    let opened = match stream::open(&cache, || client.stream(&p.rid, tc.as_ref().map(|(f, k)| (f.as_str(), *k)))) {
        Ok(o) => o,
        Err(e) => {
            // The server can't be reached: a sync folder may have a copy.
            let copy = db::open(&c.db_path).ok().and_then(|conn| crate::sync::local_copy(&conn, p.track_id));
            let Some(f) = copy.and_then(|f| Some((fs::File::open(&f).ok()?, f))) else { return Err(e.into()) };
            let ext = f.1.extension().and_then(|e| e.to_str()).unwrap_or(&p.suffix).to_ascii_lowercase();
            return Ok((Box::new(f.0), ext));
        }
    };
    Ok(match opened {
        Opened::File(f) => (Box::new(f), ext),
        Opened::Stream(r) => (Box::new(r), ext),
    })
}

pub fn prefetch<'a>(paths: impl IntoIterator<Item = &'a str>) {
    let paths: Vec<String> = paths.into_iter().filter(|p| is_remote(p)).take(2).map(String::from).collect();
    if paths.is_empty() {
        return;
    }
    std::thread::spawn(move || {
        let Ok(c) = ctx() else { return };
        let Ok(conn) = db::open(&c.db_path) else { return };
        for path in paths {
            let Ok(p) = playable(&conn, &path) else { continue };
            if p.file.as_deref().is_some_and(|f| Path::new(f).is_file()) {
                continue;
            }
            let tc = transcode(&conn, "serverStream");
            let Ok(client) = client(&conn, p.source) else { continue };
            let Ok(cache) = stream_cache_path(p.source, &p.rid, &p.suffix, tc.as_ref()) else { continue };
            stream::prefetch(&cache, || client.stream(&p.rid, tc.as_ref().map(|(f, k)| (f.as_str(), *k))));
        }
    });
}

pub fn cover(conn: &Connection, track_id: i64) -> Option<(Vec<u8>, String)> {
    let (source, cover_id, file): (i64, Option<String>, Option<String>) = conn
        .query_row("SELECT source_id, cover_id, file FROM remote_tracks WHERE track_id = ?1", [track_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .ok()?;
    let from_file = || file.as_deref().and_then(|f| crate::meta::artwork(Path::new(f))).map(|(d, m)| (d, m.to_string()));
    let Some(cover_id) = cover_id else { return from_file() };
    let cached = cover_path(source, &cover_id).ok()?;
    if let Some(data) = fs::read(&cached).ok().or_else(|| album_cover(conn, track_id)) {
        let mime = sniff(&data);
        return Some((data, mime));
    }
    match client(conn, source).ok().and_then(|c| fetch_cover(&c, &cover_id, &cached)) {
        Some(data) => {
            let mime = sniff(&data);
            Some((data, mime))
        }
        None => from_file(),
    }
}

/// A saved cover of another song on the same album: songs often have covers
/// of their own on the server, but only one per album is kept.
fn album_cover(conn: &Connection, track_id: i64) -> Option<Vec<u8>> {
    let mut stmt = conn
        .prepare(
            "SELECT o.source_id, o.cover_id FROM remote_tracks t JOIN remote_tracks o
             ON o.source_id = t.source_id AND o.album_id = t.album_id
             WHERE t.track_id = ?1 AND o.cover_id IS NOT NULL",
        )
        .ok()?;
    let rows = stmt.query_map([track_id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))).ok()?;
    rows.flatten().find_map(|(s, id)| fs::read(cover_path(s, &id).ok()?).ok())
}

fn cover_path(source: i64, cover_id: &str) -> Result<PathBuf> {
    Ok(ctx()?.data_dir.join("covers").join(format!("{source}-{}", safe(cover_id))))
}

fn fetch_cover(c: &Client, cover_id: &str, dest: &Path) -> Option<Vec<u8>> {
    let resp = c.cover(cover_id, 600).timeout(Duration::from_secs(20)).call().ok()?;
    if !resp.content_type().starts_with("image/") {
        return None;
    }
    let mut data = Vec::new();
    resp.into_reader().take(16 * 1024 * 1024).read_to_end(&mut data).ok()?;
    let _ = fs::create_dir_all(dest.parent()?);
    let _ = fs::write(dest, &data);
    Some(data)
}

/// Download the covers of a server's songs that aren't on this computer yet,
/// so they show offline too. Gives up when the server stops answering.
pub fn cache_covers(conn: &Connection, source: i64) -> Result<usize> {
    // One per album; songs without an album bring their own.
    let ids: Vec<String> = conn
        .prepare(
            "SELECT MIN(cover_id) FROM remote_tracks WHERE source_id = ?1 AND cover_id IS NOT NULL
             GROUP BY COALESCE(album_id, 'track:' || track_id)",
        )?
        .query_map([source], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let missing: Vec<(String, PathBuf)> = ids
        .into_iter().filter_map(|id| cover_path(source, &id).ok().map(|p| (id, p))).filter(|(_, p)| !p.exists()).collect();
    if missing.is_empty() {
        return Ok(0);
    }
    let c = client(conn, source)?;
    let (mut got, mut failed) = (0, 0);
    for (id, path) in missing {
        if fetch_cover(&c, &id, &path).is_some() {
            got += 1;
            failed = 0;
        } else {
            failed += 1;
            if failed == 5 {
                break;
            }
        }
    }
    Ok(got)
}

/// A file holding the track's cover, for the system's Now Playing display.
pub fn cover_file(track_id: i64) -> Option<PathBuf> {
    let conn = db::open(&ctx().ok()?.db_path).ok()?;
    let (data, _) = cover(&conn, track_id)?;
    let cover_id: Option<(i64, String)> = conn
        .query_row("SELECT source_id, cover_id FROM remote_tracks WHERE track_id = ?1 AND cover_id IS NOT NULL", [track_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .ok();
    if let Some(path) = cover_id.and_then(|(s, id)| cover_path(s, &id).ok()).filter(|p| p.exists()) {
        return Some(path);
    }
    // Art from an offline copy's tags: one file, overwritten each time.
    let path = ctx().ok()?.data_dir.join("covers").join("now-playing");
    fs::write(&path, data).ok()?;
    Some(path)
}

fn sniff(data: &[u8]) -> String {
    match data {
        [0x89, b'P', b'N', b'G', ..] => "image/png",
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => "image/webp",
        [b'G', b'I', b'F', ..] => "image/gif",
        _ => "image/jpeg",
    }
    .into()
}

pub fn local_file(conn: &Connection, track: &Track) -> Option<PathBuf> {
    if !is_remote(&track.path) {
        return Some(PathBuf::from(&track.path));
    }
    let file: Option<String> = conn.query_row("SELECT file FROM remote_tracks WHERE track_id = ?1", [track.id], |r| r.get(0)).ok()?;
    file.map(PathBuf::from).filter(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subsonic::tests::{fake, fake_requests, ok, test_p12, Handler};
    use std::sync::Arc;

    /// Tests that talk to a fake server share the cached client for source 1.
    static SERVER_TESTS: Mutex<()> = Mutex::new(());

    fn library() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        db::migrate(&conn).unwrap();
        migrate(&conn).unwrap();
        conn.execute("INSERT INTO sources (id, name, url, username) VALUES (1, 'Test', 'http://x', 'u')", []).unwrap();
        conn
    }

    fn song(id: &str, title: &str, album: &str) -> Song {
        Song {
            id: id.into(),
            title: title.into(),
            album: album.into(),
            artist: "Artist".into(),
            album_id: Some(format!("al-{album}")),
            suffix: Some("flac".into()),
            duration: Some(100.0),
            cover_art: Some(format!("mf-{id}")),
            ..Default::default()
        }
    }

    /// Only lets in people with this password.
    fn door(password: &'static str) -> Handler {
        Arc::new(move |_, q| match q.get("s").is_some_and(|s| q["t"][0] == crate::subsonic::token(password, &s[0])) {
            true => (200, ok("")),
            false => (200, r#"{"subsonic-response":{"status":"failed","error":{"code":40,"message":"Wrong username or password"}}}"#.into()),
        })
    }

    fn pulled(songs: Vec<Song>) -> Pulled {
        Pulled { songs, playlists: vec![] }
    }

    fn track(conn: &Connection, rid: &str) -> Option<Track> {
        let id = db::track_id_by_path(conn, &path_for(1, rid)).unwrap()?;
        db::track_by_id(conn, id).unwrap()
    }

    #[test]
    fn songs_become_tracks_with_the_servers_state() {
        let mut conn = library();
        let mut a = song("a", "One", "Al");
        a.user_rating = Some(4);
        a.starred = Some("2026-01-01T00:00:00Z".into());
        a.play_count = Some(7);
        a.track = Some(3);
        a.display_album_artist = Some("Various Artists".into());
        a.bit_depth = Some(0);
        a.created = Some("2026-11-09T09:18:38+02:00".into());
        let r = apply(&mut conn, 1, &pulled(vec![a, song("b", "Two", "Al")]), 0).unwrap();
        assert_eq!(r, SyncReport { added: 2, tracks: 2, ..Default::default() });
        let t = track(&conn, "a").unwrap();
        assert_eq!((t.title.as_str(), t.rating, t.loved, t.play_count, t.track_no), ("One", 8, true, 7, Some(3)));
        assert_eq!((t.album_artist.as_str(), t.format.as_str(), t.bit_depth, t.date_added), ("Various Artists", "FLAC", None, 1794208718));
        assert!(t.has_art && !t.inbox);
        assert_eq!(states(&conn).unwrap().1, ["remote", "remote"]);
    }

    #[test]
    fn a_new_sync_keeps_ids_and_drops_what_the_server_lost() {
        let mut conn = library();
        apply(&mut conn, 1, &pulled(vec![song("a", "One", "Al"), song("b", "Two", "Al"), song("c", "Three", "Al")]), 0).unwrap();
        let a = track(&conn, "a").unwrap().id;
        let c = track(&conn, "c").unwrap().id;
        conn.execute("UPDATE remote_tracks SET state = 'pinned', file = '/x/c.flac' WHERE track_id = ?1", [c]).unwrap();
        let r = apply(&mut conn, 1, &pulled(vec![song("a", "One (Remastered)", "Al")]), 0).unwrap();
        assert_eq!((r.added, r.removed), (0, 1));
        let t = track(&conn, "a").unwrap();
        assert_eq!((t.id, t.title.as_str()), (a, "One (Remastered)"));
        assert!(track(&conn, "b").is_none());
        let st: String = conn.query_row("SELECT state FROM remote_tracks WHERE track_id = ?1", [c], |r| r.get(0)).unwrap();
        assert_eq!(st, "local-only", "an offline copy outlives the server's");
        apply(&mut conn, 1, &pulled(vec![song("a", "One", "Al"), song("c", "Three", "Al")]), 0).unwrap();
        let st: String = conn.query_row("SELECT state FROM remote_tracks WHERE track_id = ?1", [c], |r| r.get(0)).unwrap();
        assert_eq!(st, "pinned");
    }

    #[test]
    fn changes_still_waiting_win_over_the_pull() {
        let mut conn = library();
        apply(&mut conn, 1, &pulled(vec![song("a", "One", "Al")]), 0).unwrap();
        let id = track(&conn, "a").unwrap().id;
        queue_rating(&conn, &[id], 7).unwrap();
        conn.execute("UPDATE tracks SET loved = 1 WHERE id = ?1", [id]).unwrap();
        queue_love(&conn, &[id], true).unwrap();
        note_play(&conn, id, 100).unwrap();
        note_play(&conn, id, 200).unwrap();
        let mut a = song("a", "One", "Al");
        a.play_count = Some(5);
        apply(&mut conn, 1, &pulled(vec![a]), 0).unwrap();
        let t = track(&conn, "a").unwrap();
        assert_eq!((t.rating, t.loved, t.play_count), (8, true, 7), "3.5 stars rounds up to 4");
    }

    #[test]
    fn the_scanner_leaves_server_songs_alone() {
        let dir = std::env::temp_dir().join(format!("honeycomb-mirror-scan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("library.db");
        let mut conn = db::open(&db_path).unwrap();
        db::migrate(&conn).unwrap();
        migrate(&conn).unwrap();
        conn.execute("INSERT INTO sources (id, name, url, username) VALUES (1, 'Test', 'http://x', 'u')", []).unwrap();
        apply(&mut conn, 1, &pulled(vec![song("a", "One", "Al")]), 0).unwrap();
        crate::scanner::scan(&db_path, &|_| {}).unwrap();
        assert!(track(&conn, "a").is_some());
    }

    #[test]
    fn an_empty_answer_keeps_the_songs() {
        let mut conn = library();
        apply(&mut conn, 1, &pulled(vec![song("a", "One", "Al"), song("b", "Two", "Al")]), 0).unwrap();
        assert!(apply(&mut conn, 1, &pulled(vec![]), 0).is_err());
        assert!(track(&conn, "a").is_some() && track(&conn, "b").is_some());
    }

    fn listened(conn: &Connection, track_id: i64) {
        conn.execute(
            "INSERT INTO listens (id, track_id, started_at, ended_at, position, duration, heard, reason)
             VALUES (?1, ?1, 1, 2, 100, 100, 100, 'finished')",
            [track_id],
        )
        .unwrap();
    }

    fn count(conn: &Connection, table: &str) -> i64 {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn many_missing_songs_stay_until_someone_agrees() {
        let mut conn = library();
        let songs = |n: usize| -> Vec<Song> { (0..n).map(|i| song(&format!("s{i}"), &format!("Song {i}"), "Al")).collect() };
        let answer = |songs: Vec<Song>| {
            let entry = songs.iter().filter(|s| s.id == "s1" || s.id == "s30").cloned().collect();
            Pulled { songs, playlists: vec![Playlist { id: "p".into(), name: "Mix".into(), entry, ..Default::default() }] }
        };
        apply(&mut conn, 1, &answer(songs(40)), 0).unwrap();
        listened(&conn, track(&conn, "s30").unwrap().id);

        let mut short = songs(10);
        short[0].title = "Renamed".into();
        short.push(song("new", "New", "B"));
        let r = apply(&mut conn, 1, &answer(short.clone()), 0).unwrap();
        assert_eq!((r.added, r.removed, r.missing), (1, 0, 30));
        assert_eq!(track(&conn, "s0").unwrap().title, "Renamed", "the rest still syncs");
        assert_eq!((count(&conn, "listens"), count(&conn, "playlist_tracks")), (1, 2));
        assert_eq!(sources(&conn).unwrap()[0].missing, 30);

        assert_eq!(apply(&mut conn, 1, &answer(short.clone()), 29).unwrap().missing, 30, "more than agreed to");
        apply(&mut conn, 1, &answer(songs(40)), 0).unwrap();
        assert_eq!(sources(&conn).unwrap()[0].missing, 0, "they came back");

        let r = apply(&mut conn, 1, &answer(songs(10)), 30).unwrap();
        assert_eq!((r.removed, r.missing), (30, 0));
        assert_eq!((count(&conn, "tracks"), count(&conn, "listens"), count(&conn, "playlist_tracks")), (10, 0, 1));
    }

    #[test]
    fn an_album_taken_off_the_server_goes_without_asking() {
        assert!(!too_many_gone(10, 12) && !too_many_gone(20, 40) && !too_many_gone(50, 400) && !too_many_gone(700, 7133));
        assert!(too_many_gone(21, 40) && too_many_gone(51, 400) && too_many_gone(714, 7133));
    }

    #[test]
    fn songs_with_new_ids_keep_their_place() {
        let mut conn = library();
        let twin = |id: &str| song(id, "Twin", "Al");
        apply(&mut conn, 1, &pulled(vec![song("a", "One", "Al"), song("b", "Two", "Al"), twin("c"), twin("d"), song("e", "Five", "Al")]), 0).unwrap();
        let id = |conn: &Connection, rid: &str| track(conn, rid).map(|t| t.id);
        let before: Vec<_> = ["a", "b", "c", "d"].iter().map(|r| id(&conn, r)).collect();
        let (a, b) = (before[0].unwrap(), before[1].unwrap());
        listened(&conn, a);
        conn.execute("INSERT INTO analysis (track_id, version, mtime, bpm) VALUES (?1, 1, 0, 120)", [a]).unwrap();
        conn.execute("INSERT INTO playlists (id, name, kind, created) VALUES (5, 'Mine', 'manual', 0)", []).unwrap();
        db::set_playlist_track_ids(&mut conn, 5, &[b, a]).unwrap();
        pin(&conn, &[a], true).unwrap();
        conn.execute("UPDATE remote_tracks SET state = 'pinned', file = '/x/a.flac' WHERE track_id = ?1", [a]).unwrap();
        queue_love(&conn, &[b], true).unwrap();
        conn.execute("UPDATE tracks SET loved = 1 WHERE id = ?1", [b]).unwrap();

        let mut other = song("E", "Five", "Al");
        other.duration = Some(180.0);
        let mut songs = vec![song("A", "One", "Al"), song("B", "Two", "Al"), twin("C"), twin("D"), other];
        songs.iter_mut().for_each(|s| s.album_id = Some("al-new".into()));
        let r = apply(&mut conn, 1, &pulled(songs), 0).unwrap();
        assert_eq!((r.added, r.removed), (1, 1), "a different song isn't taken for the old one");
        assert_eq!((r.renamed.len(), r.renamed[&a].as_str()), (4, "subsonic://1/A"));
        assert_eq!(["A", "B", "C", "D"].iter().map(|r| id(&conn, r)).collect::<Vec<_>>(), before);
        assert!(["a", "b", "c", "d", "e"].iter().all(|r| id(&conn, r).is_none()));
        assert_eq!((count(&conn, "listens"), count(&conn, "analysis")), (1, 1));
        assert_eq!(db::manual_playlist_track_ids(&conn, 5).unwrap(), [b, a]);
        let (state, file): (String, String) =
            conn.query_row("SELECT state, file FROM remote_tracks WHERE track_id = ?1", [a], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((state.as_str(), file.as_str()), ("pinned", "/x/a.flac"));
        let state: String = conn.query_row("SELECT state FROM remote_tracks WHERE remote_id = 'E'", [], |r| r.get(0)).unwrap();
        assert_eq!(state, "downloading", "the album is still kept offline");
        assert!(track(&conn, "B").unwrap().loved, "a heart that hasn't been sent yet stays");
        let target: String = conn.query_row("SELECT target FROM remote_outbox", [], |r| r.get(0)).unwrap();
        assert_eq!(target, "B");
    }

    #[test]
    fn a_change_waits_for_a_song_the_next_sync_may_find() {
        let _one_at_a_time = SERVER_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let mut conn = library();
        // Like Navidrome, which says ok to a heart or play for a song it doesn't know.
        let (url, log) = fake(Arc::new(|ep, q| match ep {
            "getSong" if q["id"][0] != "A" => (200, r#"{"subsonic-response":{"status":"failed","error":{"code":70,"message":"Not found"}}}"#.into()),
            _ => (200, ok("")),
        }));
        conn.execute("UPDATE sources SET url = ?1 WHERE id = 1", [&url]).unwrap();
        secrets::set(&conn, &secret_key(1), "pw").unwrap();
        forget_client(1);
        apply(&mut conn, 1, &pulled(vec![song("a", "One", "Al"), song("b", "Two", "Al")]), 0).unwrap();
        conn.execute("UPDATE sources SET last_sync = last_sync - 60", []).unwrap();
        let a = track(&conn, "a").unwrap().id;
        queue_love(&conn, &[a, track(&conn, "b").unwrap().id], true).unwrap();
        note_play(&conn, a, 1000).unwrap();
        let f = flush(&conn).unwrap();
        assert_eq!((f.sent, f.refused.len(), count(&conn, "remote_outbox")), (0, 0, 3));
        flush(&conn).unwrap();
        assert_eq!(log.lock().unwrap().iter().filter(|(ep, _)| ep == "getSong").count(), 3, "not asked again before the next sync");

        apply(&mut conn, 1, &pulled(vec![song("A", "One", "Al")]), 0).unwrap();
        conn.execute("UPDATE sources SET missing = 20", []).unwrap();
        assert_eq!(flush(&conn).unwrap().sent, 2);
        let sent: Vec<_> = log.lock().unwrap().iter().filter(|(ep, _)| ep != "getSong").map(|(ep, q)| format!("{ep} {}", q["id"][0])).collect();
        assert_eq!(sent, ["star A", "scrobble A"]);
        assert_eq!(count(&conn, "remote_outbox"), 1, "its song may come back with the missing ones");
        conn.execute("UPDATE sources SET missing = 0, last_sync = last_sync + 60", []).unwrap();
        assert_eq!(flush(&conn).unwrap().refused, ["The server refused a change to a song: Not found."]);
        assert_eq!(count(&conn, "remote_outbox"), 0);

        conn.execute("UPDATE remote_tracks SET remote_id = 'gone', state = 'local-only'", []).unwrap();
        note_play(&conn, a, 2000).unwrap();
        let f = flush(&conn).unwrap();
        assert_eq!((f.refused.len(), count(&conn, "remote_outbox")), (0, 0), "no message for every play of an offline copy that's left");
    }

    #[test]
    fn a_play_the_server_already_has_isnt_counted_twice() {
        let _one_at_a_time = SERVER_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let mut conn = library();
        let counted = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let c2 = counted.clone();
        let (url, log) = fake(Arc::new(move |ep, q| match ep {
            "getSong" if c2.load(std::sync::atomic::Ordering::SeqCst) => (200, ok(r#""song":{"id":"a","played":"1970-01-01T00:16:40.5Z"}"#)),
            // Counts it, but the answer gets lost.
            "scrobble" if q["time"][0] == "1000000" => {
                c2.store(true, std::sync::atomic::Ordering::SeqCst);
                (503, String::new())
            }
            _ => (200, ok("")),
        }));
        conn.execute("UPDATE sources SET url = ?1 WHERE id = 1", [&url]).unwrap();
        secrets::set(&conn, &secret_key(1), "pw").unwrap();
        forget_client(1);
        apply(&mut conn, 1, &pulled(vec![song("a", "One", "Al")]), 0).unwrap();
        let a = track(&conn, "a").unwrap().id;
        note_play(&conn, a, 1000).unwrap();
        assert_eq!(flush(&conn).unwrap().sent, 0);
        note_play(&conn, a, 2000).unwrap();
        assert_eq!(flush(&conn).unwrap().sent, 2);
        let times: Vec<_> = log.lock().unwrap().iter().filter(|(ep, _)| ep == "scrobble").map(|(_, q)| q["time"][0].clone()).collect();
        assert_eq!(times, ["1000000", "2000000"]);
        assert_eq!(count(&conn, "remote_outbox"), 0);
    }

    #[test]
    fn a_server_that_cant_be_asked_for_a_song_still_gets_its_hearts_and_plays() {
        let _one_at_a_time = SERVER_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let mut conn = library();
        let (url, _) = fake(Arc::new(|ep, _| if ep == "getSong" { (404, String::new()) } else { (200, ok("")) }));
        conn.execute("UPDATE sources SET url = ?1 WHERE id = 1", [&url]).unwrap();
        secrets::set(&conn, &secret_key(1), "pw").unwrap();
        forget_client(1);
        apply(&mut conn, 1, &pulled(vec![song("a", "One", "Al")]), 0).unwrap();
        let a = track(&conn, "a").unwrap().id;
        note_play(&conn, a, 1000).unwrap();
        queue_love(&conn, &[a], true).unwrap();
        assert_eq!(flush(&conn).unwrap().sent, 2);
    }

    #[test]
    fn a_playlist_goes_again_once_its_songs_new_ids_are_known() {
        let _one_at_a_time = SERVER_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let mut conn = library();
        // Like Navidrome, which leaves out songs it doesn't know without a word.
        let (url, log) = fake(Arc::new(|ep, q| match ep {
            "createPlaylist" => {
                let known = q["songId"].iter().filter(|s| ["A", "B"].contains(&s.as_str())).count();
                (200, ok(&format!(r#""playlist":{{"id":"p1","name":"Mix","songCount":{known}}}"#)))
            }
            _ => (200, ok("")),
        }));
        conn.execute("UPDATE sources SET url = ?1 WHERE id = 1", [&url]).unwrap();
        secrets::set(&conn, &secret_key(1), "pw").unwrap();
        forget_client(1);
        let answer = |a: &str, b: &str, entry: Vec<Song>| Pulled {
            songs: vec![song(a, "One", "Al"), song(b, "Two", "Al")],
            playlists: vec![Playlist { id: "p1".into(), name: "Mix".into(), entry, ..Default::default() }],
        };
        apply(&mut conn, 1, &answer("a", "b", vec![song("a", "One", "Al")]), 0).unwrap();
        conn.execute("UPDATE sources SET last_sync = last_sync - 60", []).unwrap();
        let mix: i64 = conn.query_row("SELECT playlist_id FROM remote_playlists", [], |r| r.get(0)).unwrap();
        let songs = [track(&conn, "b").unwrap().id, track(&conn, "a").unwrap().id];
        db::set_playlist_track_ids(&mut conn, mix, &songs).unwrap();
        queue_playlist(&conn, mix).unwrap();
        let lists = || -> Vec<_> { log.lock().unwrap().iter().filter(|(ep, _)| ep == "createPlaylist").map(|(_, q)| q["songId"].clone()).collect() };
        for _ in 0..2 {
            let f = flush(&conn).unwrap();
            assert_eq!((f.sent, f.refused.len(), count(&conn, "remote_outbox")), (0, 0, 1));
        }
        assert_eq!(lists(), [["b", "a"]], "not again before the next sync");

        apply(&mut conn, 1, &answer("A", "B", vec![]), 0).unwrap();
        assert_eq!(db::manual_playlist_track_ids(&conn, mix).unwrap(), songs, "the server's short list doesn't replace it");
        assert_eq!(flush(&conn).unwrap().sent, 1);
        assert_eq!(lists()[1], ["B", "A"]);

        conn.execute("UPDATE remote_tracks SET remote_id = 'gone', state = 'local-only' WHERE remote_id = 'B'", []).unwrap();
        queue_playlist(&conn, mix).unwrap();
        conn.execute("UPDATE sources SET last_sync = last_sync + 60", []).unwrap();
        let f = flush(&conn).unwrap();
        assert_eq!((f.sent, f.refused.len(), count(&conn, "remote_outbox")), (1, 0, 0), "after a sync, a song that's left out is gone for good");
    }

    #[test]
    fn a_song_the_server_wont_send_doesnt_hold_up_the_rest() {
        let _one_at_a_time = SERVER_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let mut conn = library();
        let dir = std::env::temp_dir().join(format!("hc-refused-{}", std::process::id()));
        init(&dir.join("library.db"), &dir);
        let (url, _) = fake(Arc::new(|_, q| match q.get("id").map(|v| v[0].as_str()) {
            Some("a") => (404, String::new()),
            _ => (200, r#"{"subsonic-response":{"status":"failed","error":{"code":70}}}"#.into()),
        }));
        conn.execute("UPDATE sources SET url = ?1 WHERE id = 1", [&url]).unwrap();
        secrets::set(&conn, &secret_key(1), "pw").unwrap();
        forget_client(1);
        apply(&mut conn, 1, &pulled(vec![song("a", "One", "Al"), song("b", "Two", "Al")]), 0).unwrap();
        conn.execute("UPDATE remote_tracks SET state = 'downloading'", []).unwrap();
        assert!(download_next(&conn).unwrap().is_some());
        assert!(download_next(&conn).unwrap().is_some());
        assert_eq!(download_next(&conn).unwrap(), None);
        let left: i64 = conn.query_row("SELECT COUNT(*) FROM remote_tracks WHERE state = 'remote'", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 2);
    }

    #[test]
    fn offline_copies_can_be_converted_by_the_server() {
        let _one_at_a_time = SERVER_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let mut conn = library();
        let dir = std::env::temp_dir().join(format!("hc-offline-opus-{}", std::process::id()));
        init(&dir.join("library.db"), &dir);
        let (url, log) = fake(Arc::new(|_, _| (200, ok(""))));
        conn.execute("UPDATE sources SET url = ?1 WHERE id = 1", [&url]).unwrap();
        conn.execute("INSERT INTO settings (key, value) VALUES ('serverOffline', 'opus-128')", []).unwrap();
        secrets::set(&conn, &secret_key(1), "pw").unwrap();
        forget_client(1);
        apply(&mut conn, 1, &pulled(vec![song("a", "One", "Al")]), 0).unwrap();
        conn.execute("UPDATE remote_tracks SET state = 'downloading'", []).unwrap();
        download_next(&conn).unwrap();
        let log = log.lock().unwrap();
        let (ep, q) = log.last().unwrap();
        assert_eq!((ep.as_str(), q["format"][0].as_str(), q["maxBitRate"][0].as_str()), ("stream", "opus", "128"));
    }

    #[test]
    fn signing_in_again_keeps_everything() {
        let _one_at_a_time = SERVER_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let mut conn = library();
        let (url, _) = fake(door("new"));
        conn.execute("UPDATE sources SET url = ?1, error = 'lost' WHERE id = 1", [&url]).unwrap();
        forget_client(1);
        apply(&mut conn, 1, &pulled(vec![song("a", "One", "Al")]), 0).unwrap();
        let a = track(&conn, "a").unwrap().id;
        queue_love(&conn, &[a], true).unwrap();
        assert!(client(&conn, 1).unwrap_err().to_string().contains("Sign in again"));

        assert!(add_source(&conn, &url, "u", "old").is_err());
        assert!(client(&conn, 1).is_err(), "a wrong password isn't saved");

        assert_eq!(add_source(&conn, &format!("{url}/"), "u", "new").unwrap(), 1);
        client(&conn, 1).unwrap().ping().unwrap();
        assert_eq!(track(&conn, "a").unwrap().id, a);
        let s = sources(&conn).unwrap();
        assert_eq!((s.len(), s[0].name.as_str(), &s[0].error, s[0].waiting), (1, "Test", &None, 1));

        assert_ne!(add_source(&conn, &url, "ann", "new").unwrap(), 1, "someone else on that server is a server of their own");
    }

    #[test]
    fn signing_in_again_minds_the_certificate() {
        let _one_at_a_time = SERVER_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(p12) = test_p12("again") else { return };
        let conn = library();
        let dir = std::env::temp_dir().join(format!("hc-certs-{}", std::process::id()));
        init(&dir.join("library.db"), &dir);
        let (url, _) = fake(door("pw"));
        conn.execute("UPDATE sources SET url = ?1 WHERE id = 1", [&url]).unwrap();
        forget_client(1);
        let file = cert_file(1).unwrap();

        assert_eq!(add_source_with(&conn, &url, "u", "pw", Some((&p12, "pw"))).unwrap(), 1);
        add_source(&conn, &url, "u", "pw").unwrap();
        assert!(file.exists(), "it's kept without being picked again");
        client(&conn, 1).unwrap();

        // The keychain lost its password as well.
        secrets::delete(&conn, &cert_key(1)).unwrap();
        let e = add_source(&conn, &url, "u", "wrong").unwrap_err().to_string();
        assert!(e.contains("choose it again"), "{e}");
        assert!(file.exists());
        add_source(&conn, &url, "u", "pw").unwrap();
        assert!(!file.exists(), "the server let us in without it");
        client(&conn, 1).unwrap();
    }

    #[test]
    fn the_outbox_sends_coalesces_and_retries() {
        let _one_at_a_time = SERVER_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let mut conn = library();
        let fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let f2 = fail.clone();
        let (url, log) = fake(Arc::new(move |ep, _| {
            if f2.load(std::sync::atomic::Ordering::SeqCst) {
                return (503, String::new());
            }
            match ep {
                "createPlaylist" => (200, ok(r#""playlist":{"id":"pl-9","name":"Mix"}"#)),
                _ => (200, ok("")),
            }
        }));
        conn.execute("UPDATE sources SET url = ?1 WHERE id = 1", [&url]).unwrap();
        secrets::set(&conn, &secret_key(1), "pw").unwrap();
        forget_client(1);
        apply(&mut conn, 1, &pulled(vec![song("a", "One", "Al"), song("b", "Two", "Al")]), 0).unwrap();
        let (a, b) = (track(&conn, "a").unwrap().id, track(&conn, "b").unwrap().id);
        note_play(&conn, a, 1000).unwrap();
        queue_love(&conn, &[a], true).unwrap();
        queue_love(&conn, &[a], false).unwrap();
        queue_rating(&conn, &[b], 3).unwrap();
        conn.execute("INSERT INTO playlists (id, name, kind, created) VALUES (5, 'Mix', 'manual', 0)", []).unwrap();
        db::set_playlist_track_ids(&mut conn, 5, &[b, a]).unwrap();
        queue_playlist(&conn, 5).unwrap();
        let f = flush(&conn).unwrap();
        assert_eq!(f.sent, 0);
        assert!(f.refused.is_empty());
        assert_eq!(log.lock().unwrap().len(), 1, "a failure stops that server's queue");
        let err: Option<String> = conn.query_row("SELECT error FROM sources WHERE id = 1", [], |r| r.get(0)).unwrap();
        assert!(err.unwrap().contains("503"));
        fail.store(false, std::sync::atomic::Ordering::SeqCst);
        log.lock().unwrap().clear();
        let f = flush(&conn).unwrap();
        assert_eq!(f.sent, 4);
        assert!(f.refused.is_empty());
        let log = log.lock().unwrap();
        let eps: Vec<&str> = log.iter().map(|(e, _)| e.as_str()).collect();
        assert_eq!(eps, ["getSong", "scrobble", "getSong", "unstar", "setRating", "createPlaylist"]);
        assert_eq!(log[1].1["time"][0], "1000000");
        assert_eq!(log[4].1["rating"][0], "2");
        assert_eq!(log[5].1["songId"], ["b", "a"]);
        let rid: String = conn.query_row("SELECT remote_id FROM remote_playlists WHERE playlist_id = 5", [], |r| r.get(0)).unwrap();
        assert_eq!(rid, "pl-9");
        let left: i64 = conn.query_row("SELECT COUNT(*) FROM remote_outbox", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn server_playlists_are_mirrored() {
        let mut conn = library();
        let p = Playlist { id: "p1".into(), name: "Road".into(), entry: vec![song("b", "Two", "Al"), song("a", "One", "Al")], ..Default::default() };
        let mut pl = pulled(vec![song("a", "One", "Al"), song("b", "Two", "Al")]);
        pl.playlists = vec![p];
        apply(&mut conn, 1, &pl, 0).unwrap();
        let local: i64 = conn.query_row("SELECT playlist_id FROM remote_playlists WHERE remote_id = 'p1'", [], |r| r.get(0)).unwrap();
        let ids = db::manual_playlist_track_ids(&conn, local).unwrap();
        assert_eq!(ids, [track(&conn, "b").unwrap().id, track(&conn, "a").unwrap().id]);
        pl.playlists.clear();
        apply(&mut conn, 1, &pl, 0).unwrap();
        assert!(db::playlist(&conn, local).unwrap().is_none());
    }

    #[test]
    fn pull_tracks_readonly_for_new_and_linked_playlists() {
        let _one_at_a_time = SERVER_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let mut conn = library();
        let (url, _) = fake(Arc::new(|ep, q| match ep {
            "search3" => (200, ok(r#""searchResult3":{"song":[{"id":"a","title":"One","album":"Al","artist":"Artist"}]}"#)),
            "getPlaylists" => (
                200,
                ok(r#""playlists":{"playlist":[
                    {"id":"p1","name":"FromList","readonly":true},
                    {"id":"p2","name":"FromDetail"},
                    {"id":"p3","name":"Editable","readonly":false}
                ]}"#),
            ),
            "getPlaylist" => match q.get("id").and_then(|v| v.first()).map(String::as_str) {
                Some("p1") => (200, ok(r#""playlist":{"id":"p1","name":"FromList","entry":[{"id":"a","title":"One"}]}"#)),
                Some("p2") => (200, ok(r#""playlist":{"id":"p2","name":"FromDetail","readonly":true,"entry":[{"id":"a","title":"One"}]}"#)),
                _ => (200, ok(r#""playlist":{"id":"p3","name":"Editable","readonly":false,"entry":[{"id":"a","title":"One"}]}"#)),
            },
            _ => (200, ok("")),
        }));
        let c = Client::new(&url, "u", Auth::Password("pw".into()));
        let mut pl = pull(&c, &|_| {}).unwrap();
        apply(&mut conn, 1, &pl, 0).unwrap();
        let ro = |conn: &Connection, name: &str| db::playlists(conn).unwrap().into_iter().find(|p| p.name == name).unwrap().readonly;
        assert!(ro(&conn, "FromList"));
        assert!(ro(&conn, "FromDetail"));
        assert!(!ro(&conn, "Editable"));

        // Linked playlists update readonly both ways, including clearing when false or missing.
        pl.playlists[0].readonly = Some(false);
        pl.playlists[1].readonly = None;
        pl.playlists[2].readonly = Some(true);
        apply(&mut conn, 1, &pl, 0).unwrap();
        assert!(!ro(&conn, "FromList"));
        assert!(!ro(&conn, "FromDetail"));
        assert!(ro(&conn, "Editable"));
    }

    #[test]
    fn old_remote_playlists_table_gets_readonly_column() {
        let conn = Connection::open_in_memory().unwrap();
        db::migrate(&conn).unwrap();
        conn.execute_batch(
            "CREATE TABLE sources (
                id INTEGER PRIMARY KEY,
                kind TEXT NOT NULL DEFAULT 'subsonic',
                name TEXT NOT NULL,
                url TEXT NOT NULL,
                username TEXT NOT NULL,
                auth TEXT NOT NULL DEFAULT 'password',
                server TEXT NOT NULL DEFAULT '',
                version TEXT NOT NULL DEFAULT '',
                extensions TEXT NOT NULL DEFAULT '',
                last_sync INTEGER,
                error TEXT
            );
            CREATE TABLE remote_playlists (
                playlist_id INTEGER PRIMARY KEY REFERENCES playlists(id) ON DELETE CASCADE,
                source_id INTEGER NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
                remote_id TEXT NOT NULL
            );
            INSERT INTO sources (id, name, url, username) VALUES (1, 'Test', 'http://x', 'u');
            INSERT INTO playlists (id, name, kind, created) VALUES (1, 'Old', 'manual', 0);
            INSERT INTO remote_playlists (playlist_id, source_id, remote_id) VALUES (1, 1, 'p1');",
        )
        .unwrap();
        assert!(!db::playlist(&conn, 1).unwrap().unwrap().readonly);
        migrate(&conn).unwrap();
        migrate(&conn).unwrap();
        let ro: bool = conn.query_row("SELECT readonly FROM remote_playlists WHERE playlist_id = 1", [], |r| r.get(0)).unwrap();
        assert!(!ro);
        assert!(!db::playlist(&conn, 1).unwrap().unwrap().readonly);
    }

    #[test]
    fn fingerprint_covers_playlists_and_ignores_rowids() {
        let mut conn = library();
        let mut pl = pulled(vec![song("a", "One", "Al"), song("b", "Two", "Al")]);
        pl.playlists = vec![Playlist {
            id: "p1".into(),
            name: "Road".into(),
            readonly: Some(false),
            entry: vec![song("a", "One", "Al"), song("b", "Two", "Al")],
            ..Default::default()
        }];
        apply(&mut conn, 1, &pl, 0).unwrap();
        let f1 = fingerprint(&conn, 1).unwrap();

        apply(&mut conn, 1, &pl, 0).unwrap();
        assert_eq!(fingerprint(&conn, 1).unwrap(), f1);

        pl.playlists[0].entry = vec![song("b", "Two", "Al"), song("a", "One", "Al")];
        apply(&mut conn, 1, &pl, 0).unwrap();
        let f_order = fingerprint(&conn, 1).unwrap();
        assert_ne!(f_order, f1);

        pl.playlists[0].entry = vec![song("a", "One", "Al")];
        apply(&mut conn, 1, &pl, 0).unwrap();
        let f_songs = fingerprint(&conn, 1).unwrap();
        assert_ne!(f_songs, f_order);

        pl.playlists[0].name = "Trip".into();
        apply(&mut conn, 1, &pl, 0).unwrap();
        let f_name = fingerprint(&conn, 1).unwrap();
        assert_ne!(f_name, f_songs);

        pl.playlists[0].readonly = Some(true);
        apply(&mut conn, 1, &pl, 0).unwrap();
        let f_ro = fingerprint(&conn, 1).unwrap();
        assert_ne!(f_ro, f_name);

        pl.playlists[0].readonly = Some(false);
        apply(&mut conn, 1, &pl, 0).unwrap();
        assert_eq!(fingerprint(&conn, 1).unwrap(), f_name);
    }

    #[test]
    fn merge_playlist_keeps_local_songs_in_place() {
        // Ids below 100 are from this server; 100+ are local or from another server.
        let mark = |ids: &[i64]| ids.iter().map(|&id| (id, id < 100)).collect::<Vec<_>>();
        let check = |prev: &[i64], srv: &[i64], want: &[i64]| {
            let first = merge_playlist(&mark(prev), srv);
            assert_eq!(first, want, "prev={prev:?} srv={srv:?}");
            let second = merge_playlist(&mark(&first), srv);
            assert_eq!(second, first, "not idempotent: prev={prev:?} srv={srv:?}");
        };
        // Middle, start, end, and several kept entries in a row.
        check(&[1, 100, 2], &[1, 2], &[1, 100, 2]);
        check(&[100, 101, 1, 2], &[1, 2], &[100, 101, 1, 2]);
        check(&[100, 101, 1], &[3, 1], &[100, 101, 3, 1]);
        check(&[1, 2, 100, 101], &[1, 2], &[1, 2, 100, 101]);
        // Neighbour removed by the server.
        check(&[1, 2, 100, 3], &[1, 3], &[1, 100, 3]);
        check(&[1, 100, 2], &[2], &[100, 2]);
        check(&[1, 100, 2, 101], &[1], &[1, 100, 101]);
        check(&[1, 100], &[], &[100]);
        // Duplicates (both server songs and kept songs) matched by occurrence.
        check(&[1, 100, 1, 101], &[1, 1], &[1, 100, 1, 101]);
        check(&[1, 100, 1, 101], &[1], &[1, 100, 101]);
        check(&[1, 100, 100, 2], &[1, 2], &[1, 100, 100, 2]);
        check(&[1, 100, 2, 1, 101], &[1, 1, 2], &[1, 100, 1, 101, 2]);
    }

    #[test]
    fn linked_playlists_keep_local_songs_on_pull() {
        let mut conn = library();
        let p = Playlist {
            id: "p1".into(),
            name: "Road".into(),
            entry: vec![song("a", "One", "Al"), song("b", "Two", "Al"), song("c", "Three", "Al")],
            ..Default::default()
        };
        let mut pl = pulled(vec![song("a", "One", "Al"), song("b", "Two", "Al"), song("c", "Three", "Al")]);
        pl.playlists = vec![p];
        apply(&mut conn, 1, &pl, 0).unwrap();
        let local_pl: i64 = conn.query_row("SELECT playlist_id FROM remote_playlists WHERE remote_id = 'p1'", [], |r| r.get(0)).unwrap();
        let (a, b, c) = (track(&conn, "a").unwrap().id, track(&conn, "b").unwrap().id, track(&conn, "c").unwrap().id);
        let local_song = db::upsert_track(&conn, &Track { path: "/music/mine.flac".into(), title: "Mine".into(), ..Default::default() }).unwrap();
        db::set_playlist_track_ids(&mut conn, local_pl, &[a, local_song, b, c]).unwrap();

        // The server removes song "b"; the local song stays right after "a".
        pl.playlists[0].entry = vec![song("a", "One", "Al"), song("c", "Three", "Al")];
        apply(&mut conn, 1, &pl, 0).unwrap();
        assert_eq!(db::manual_playlist_track_ids(&conn, local_pl).unwrap(), [a, local_song, c]);
        let positions: Vec<i64> = conn
            .prepare("SELECT position FROM playlist_tracks WHERE playlist_id = ?1 ORDER BY position")
            .unwrap()
            .query_map([local_pl], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(positions, [0, 1, 2]);

        // Applying the same pull again keeps the exact same list.
        apply(&mut conn, 1, &pl, 0).unwrap();
        assert_eq!(db::manual_playlist_track_ids(&conn, local_pl).unwrap(), [a, local_song, c]);
    }

    #[test]
    fn refused_changes_are_reported_and_dont_block_the_rest() {
        let _one_at_a_time = SERVER_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let mut conn = library();
        let (url, log) = fake(Arc::new(|ep, _| match ep {
            "createPlaylist" => (200, r#"{"subsonic-response":{"status":"failed","error":{"code":50,"message":"Not allowed."}}}"#.into()),
            "deletePlaylist" => (200, r#"{"subsonic-response":{"status":"failed","error":{"code":50,"message":"Read only."}}}"#.into()),
            "setRating" => (200, r#"{"subsonic-response":{"status":"failed","error":{"code":70,"message":"Missing"}}}"#.into()),
            _ => (200, ok("")),
        }));
        conn.execute("UPDATE sources SET url = ?1 WHERE id = 1", [&url]).unwrap();
        secrets::set(&conn, &secret_key(1), "pw").unwrap();
        forget_client(1);
        apply(&mut conn, 1, &pulled(vec![song("a", "One", "Al")]), 0).unwrap();
        let a = track(&conn, "a").unwrap().id;
        conn.execute("INSERT INTO playlists (id, name, kind, created) VALUES (5, 'Shared', 'manual', 0)", []).unwrap();
        db::set_playlist_track_ids(&mut conn, 5, &[a]).unwrap();
        queue_playlist(&conn, 5).unwrap();
        queue(&conn, 1, "playlist-delete", "pl-old", 0, false).unwrap();
        queue(&conn, 1, "rating", "a", 5, false).unwrap();
        queue(&conn, 1, "rating", "gone", 5, false).unwrap();
        queue_love(&conn, &[a], true).unwrap();

        let f = flush(&conn).unwrap();
        assert_eq!(f.sent, 1);
        assert_eq!(
            f.refused,
            [
                r#"The server refused the change to the playlist "Shared": Not allowed. It goes back to the server's version at the next sync."#,
                "The server refused to delete a playlist: Read only. It comes back at the next sync.",
                r#"The server refused a change to "One": Missing."#,
                "The server refused a change to a song: Missing.",
            ]
        );
        let left: i64 = conn.query_row("SELECT COUNT(*) FROM remote_outbox", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
        let log = log.lock().unwrap();
        let eps: Vec<&str> = log.iter().map(|(e, _)| e.as_str()).collect();
        assert_eq!(eps, ["createPlaylist", "deletePlaylist", "setRating", "setRating", "getSong", "star"]);
    }

    #[test]
    fn form_post_extension_is_matched_exactly_and_used_by_flush() {
        let _one_at_a_time = SERVER_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let mut conn = library();
        let (url, log) = fake_requests(Arc::new(|_, _| (200, ok(r#""playlist":{"id":"pl-9","name":"Big"}"#))));
        conn.execute("UPDATE sources SET url = ?1, extensions = 'formPost2,myformPost' WHERE id = 1", [&url]).unwrap();
        secrets::set(&conn, &secret_key(1), "pw").unwrap();
        forget_client(1);
        assert!(!client(&conn, 1).unwrap().form_post);

        conn.execute("UPDATE sources SET extensions = 'songLyrics,formPost,apiKeyAuthentication' WHERE id = 1", []).unwrap();
        forget_client(1);
        assert!(client(&conn, 1).unwrap().form_post);

        let rids: Vec<String> = (0..250).map(|i| format!("s{i}")).collect();
        apply(&mut conn, 1, &pulled(rids.iter().map(|id| song(id, id, "Al")).collect()), 0).unwrap();
        let tids: Vec<i64> = rids.iter().map(|id| track(&conn, id).unwrap().id).collect();
        conn.execute("INSERT INTO playlists (id, name, kind, created) VALUES (5, 'Big', 'manual', 0)", []).unwrap();
        db::set_playlist_track_ids(&mut conn, 5, &tids).unwrap();
        queue_playlist(&conn, 5).unwrap();

        let f = flush(&conn).unwrap();
        assert_eq!(f.sent, 1);
        assert!(f.refused.is_empty());
        let log = log.lock().unwrap();
        let sent = log.last().unwrap();
        assert_eq!((sent.method.as_str(), sent.endpoint.as_str(), &sent.query), ("POST", "createPlaylist", &None));
        assert_eq!(sent.params["songId"], rids);
    }

    #[test]
    fn song_lyrics_extension_is_matched_exactly() {
        let _one_at_a_time = SERVER_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let conn = library();
        conn.execute("UPDATE sources SET extensions = 'songLyrics2,mysongLyrics' WHERE id = 1", []).unwrap();
        secrets::set(&conn, &secret_key(1), "pw").unwrap();
        forget_client(1);
        assert!(!client(&conn, 1).unwrap().song_lyrics);

        conn.execute("UPDATE sources SET extensions = 'formPost, songLyrics ,apiKeyAuthentication' WHERE id = 1", []).unwrap();
        forget_client(1);
        assert!(client(&conn, 1).unwrap().song_lyrics);
    }

    #[test]
    fn index_based_queue_extension_is_matched_exactly() {
        let _one_at_a_time = SERVER_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let conn = library();
        conn.execute("UPDATE sources SET extensions = 'indexBasedQueue2,myindexBasedQueue' WHERE id = 1", []).unwrap();
        secrets::set(&conn, &secret_key(1), "pw").unwrap();
        forget_client(1);
        assert!(!client(&conn, 1).unwrap().index_based_queue);

        conn.execute("UPDATE sources SET extensions = 'formPost, indexBasedQueue ,songLyrics' WHERE id = 1", []).unwrap();
        forget_client(1);
        assert!(client(&conn, 1).unwrap().index_based_queue);
    }

    #[test]
    fn chunked_playlist_retry_reuses_created_id() {
        let _one_at_a_time = SERVER_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let mut conn = library();
        let fail_update = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let f2 = fail_update.clone();
        let (url, log) = fake_requests(Arc::new(move |ep, _| match ep {
            "createPlaylist" => (200, ok(r#""playlist":{"id":"pl-42","name":"Huge"}"#)),
            "updatePlaylist" if f2.load(std::sync::atomic::Ordering::SeqCst) => (503, String::new()),
            _ => (200, ok("")),
        }));
        conn.execute("UPDATE sources SET url = ?1, extensions = '' WHERE id = 1", [&url]).unwrap();
        secrets::set(&conn, &secret_key(1), "pw").unwrap();
        forget_client(1);

        let rids: Vec<String> = (0..450).map(|i| format!("s{i}")).collect();
        apply(&mut conn, 1, &pulled(rids.iter().map(|id| song(id, id, "Al")).collect()), 0).unwrap();
        let tids: Vec<i64> = rids.iter().map(|id| track(&conn, id).unwrap().id).collect();
        conn.execute("INSERT INTO playlists (id, name, kind, created) VALUES (5, 'Huge', 'manual', 0)", []).unwrap();
        db::set_playlist_track_ids(&mut conn, 5, &tids).unwrap();
        queue_playlist(&conn, 5).unwrap();

        let f = flush(&conn).unwrap();
        assert_eq!(f.sent, 0);
        assert!(f.refused.is_empty());
        let rid: String = conn.query_row("SELECT remote_id FROM remote_playlists WHERE playlist_id = 5", [], |r| r.get(0)).unwrap();
        assert_eq!(rid, "pl-42", "the new playlist id is saved before the rest is sent");
        {
            let log = log.lock().unwrap();
            assert_eq!(log.len(), 2);
            assert_eq!((log[0].endpoint.as_str(), log[0].params["name"][0].as_str()), ("createPlaylist", "Huge"));
            assert_eq!(log[0].params["songId"].as_slice(), &rids[..200]);
            assert_eq!((log[1].endpoint.as_str(), log[1].params["playlistId"][0].as_str()), ("updatePlaylist", "pl-42"));
            assert_eq!(log[1].params["songIdToAdd"].as_slice(), &rids[200..400]);
        }

        fail_update.store(false, std::sync::atomic::Ordering::SeqCst);
        log.lock().unwrap().clear();
        let f = flush(&conn).unwrap();
        assert_eq!(f.sent, 1);
        assert!(f.refused.is_empty());
        let log = log.lock().unwrap();
        assert_eq!(log.len(), 4);
        assert_eq!(log[0].endpoint, "createPlaylist");
        assert_eq!(log[0].params["playlistId"], ["pl-42"]);
        assert!(!log[0].params.contains_key("name"), "retry updates the existing playlist instead of making a second one");
        assert_eq!(log[0].params["songId"].as_slice(), &rids[..200]);
        assert_eq!((log[1].endpoint.as_str(), log[1].params["playlistId"][0].as_str()), ("updatePlaylist", "pl-42"));
        assert_eq!(log[1].params["songIdToAdd"].as_slice(), &rids[200..400]);
        assert_eq!((log[2].endpoint.as_str(), log[2].params["playlistId"][0].as_str()), ("updatePlaylist", "pl-42"));
        assert_eq!(log[2].params["songIdToAdd"].as_slice(), &rids[400..]);
        assert_eq!((log[3].endpoint.as_str(), log[3].params["playlistId"][0].as_str(), log[3].params["name"][0].as_str()), ("updatePlaylist", "pl-42", "Huge"));
        let left: i64 = conn.query_row("SELECT COUNT(*) FROM remote_outbox", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn pinned_albums_take_in_new_songs() {
        let mut conn = library();
        apply(&mut conn, 1, &pulled(vec![song("a", "One", "Al"), song("x", "Other", "B")]), 0).unwrap();
        let a = track(&conn, "a").unwrap().id;
        pin(&conn, &[a], true).unwrap();
        conn.execute("UPDATE remote_tracks SET state = 'pinned' WHERE track_id = ?1", [a]).unwrap();
        apply(&mut conn, 1, &pulled(vec![song("a", "One", "Al"), song("n", "New", "Al"), song("x", "Other", "B")]), 0).unwrap();
        let st = |rid: &str| -> String {
            conn.query_row("SELECT state FROM remote_tracks WHERE remote_id = ?1", [rid], |r| r.get(0)).unwrap()
        };
        assert_eq!((st("a").as_str(), st("n").as_str(), st("x").as_str()), ("pinned", "downloading", "remote"));
    }

    #[test]
    fn removing_a_server_can_keep_its_offline_copies() {
        let base = std::env::temp_dir().join(format!("honeycomb-mirror-keep-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let mut conn = library();
        let mut a = song("a", "One/Two", "Al");
        a.track = Some(1);
        apply(&mut conn, 1, &pulled(vec![a, song("b", "Two", "Al")]), 0).unwrap();
        let id = track(&conn, "a").unwrap().id;
        let file = base.join("a.flac");
        fs::write(&file, b"audio").unwrap();
        conn.execute("UPDATE remote_tracks SET state = 'pinned', file = ?2 WHERE track_id = ?1", params![id, file.to_string_lossy()]).unwrap();
        conn.execute("UPDATE tracks SET play_count = 9 WHERE id = ?1", [id]).unwrap();
        let keep = base.join("Kept");
        let r = remove_source(&mut conn, 1, Some(&keep)).unwrap();
        assert_eq!((r.kept, r.removed), (1, 1));
        let t = db::track_by_id(&conn, id).unwrap().unwrap();
        assert_eq!(Path::new(&t.path), keep.join("Artist/Al/01 One_Two.flac"));
        assert_eq!(t.play_count, 9);
        assert_eq!(fs::read(&t.path).unwrap(), b"audio");
        assert!(db::folders(&conn).unwrap().contains(&keep.to_string_lossy().to_string()));
        assert_eq!(db::all_tracks(&conn).unwrap().len(), 1);
    }

    #[test]
    fn a_servers_file_extension_cant_leave_its_folder() {
        assert_eq!(ext_or("flac"), "flac");
        assert_eq!(ext_or(""), "bin");
        for bad in ["../../Library/LaunchAgents/x.plist", "mp3/..", "a\\b", "toolong1"] {
            assert_eq!(ext_or(bad), "bin", "{bad}");
        }
    }

    #[test]
    fn paths_round_trip() {
        assert_eq!(parse_path(&path_for(12, "abc-1")), Some((12, "abc-1")));
        assert_eq!(parse_path("/music/a.mp3"), None);
    }

    /// Against a real server, by default the throwaway test Navidrome:
    /// `HONEYCOMB_NAVIDROME=http://127.0.0.1:4533 cargo test --lib live_navidrome -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_navidrome() {
        let Ok(url) = std::env::var("HONEYCOMB_NAVIDROME") else { return };
        let user = std::env::var("HONEYCOMB_NAVIDROME_USER").unwrap_or("honeycomb".into());
        let pass = std::env::var("HONEYCOMB_NAVIDROME_PASSWORD").unwrap_or("honeycomb-test".into());
        let dir = std::env::temp_dir().join(format!("honeycomb-live-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("library.db");
        init(&db_path, &dir);
        let mut conn = db::open(&db_path).unwrap();
        db::migrate(&conn).unwrap();
        migrate(&conn).unwrap();

        let id = add_source(&conn, &url, &user, &pass).unwrap();
        let client = client(&conn, id).unwrap();
        let t = std::time::Instant::now();
        let pulled = pull(&client, &|_| {}).unwrap();
        let r = apply(&mut conn, id, &pulled, 0).unwrap();
        println!("synced {} songs, {} playlists in {:?}", r.tracks, r.playlists, t.elapsed());
        assert!(r.tracks >= 15);
        let tracks = db::all_tracks(&conn).unwrap();
        let by_title = |title: &str| tracks.iter().find(|t| t.title == title).unwrap().clone();
        let m1 = by_title("Movement 1");
        assert_eq!((m1.album.as_str(), m1.album_artist.as_str(), m1.format.as_str(), m1.track_no), ("Continuous Suite", "The Long Hall", "FLAC", Some(1)));
        assert_eq!(by_title("Últimas Luces").artist, "Café Ñandú");

        for t in &tracks {
            let (mut media, ext) = resolve(&t.path).unwrap().unwrap();
            let mut bytes = Vec::new();
            media.read_to_end(&mut bytes).unwrap();
            assert!(bytes.len() > 10_000, "{}: {} bytes", t.title, bytes.len());
            assert_eq!(ext, t.format.to_ascii_lowercase());
        }
        let (art, mime) = cover(&conn, m1.id).unwrap();
        assert!(art.len() > 100 && mime.starts_with("image/"), "{mime}");
        assert!(cache_covers(&conn, id).unwrap() > 0);
        assert_eq!(cache_covers(&conn, id).unwrap(), 0, "already on disk");

        let northern: Vec<i64> = tracks.iter().filter(|t| t.album == "Northern Lights").map(|t| t.id).collect();
        pin(&conn, &northern[..1], true).unwrap();
        while download_next(&conn).unwrap().is_some() {}
        for t in &northern {
            let f = local_file(&conn, &db::track_by_id(&conn, *t).unwrap().unwrap()).expect("offline copy");
            assert!(f.starts_with(dir.join("offline")));
        }

        fn song_of(conn: &Connection, client: &Client, tid: i64) -> Song {
            let rid: String = conn.query_row("SELECT remote_id FROM remote_tracks WHERE track_id = ?1", [tid], |r| r.get(0)).unwrap();
            let album: String = conn.query_row("SELECT album_id FROM remote_tracks WHERE track_id = ?1", [tid], |r| r.get(0)).unwrap();
            client.album(&album).unwrap().song.into_iter().find(|s| s.id == rid).unwrap()
        }
        let before = song_of(&conn, &client, m1.id).play_count.unwrap_or(0);
        note_play(&conn, m1.id, now_secs()).unwrap();
        conn.execute("UPDATE tracks SET loved = 1 WHERE id = ?1", [m1.id]).unwrap();
        queue_love(&conn, &[m1.id], true).unwrap();
        queue_rating(&conn, &[m1.id], 7).unwrap();
        conn.execute("INSERT INTO playlists (name, kind, created) VALUES ('Honeycomb live test', 'manual', 0)", []).unwrap();
        let pl = conn.last_insert_rowid();
        db::set_playlist_track_ids(&mut conn, pl, &[northern[1], m1.id]).unwrap();
        queue_playlist(&conn, pl).unwrap();
        assert_eq!(flush(&conn).unwrap().sent, 4);
        let s = song_of(&conn, &client, m1.id);
        assert_eq!(s.play_count.unwrap_or(0), before + 1, "the play reached the server");
        assert!(s.starred.is_some(), "the star reached the server");
        assert_eq!(s.user_rating, Some(4));
        let remote = client.playlists().unwrap().into_iter().find(|p| p.name == "Honeycomb live test").expect("playlist on the server");
        assert_eq!(client.playlist(&remote.id).unwrap().entry.len(), 2);

        queue_playlist_delete(&conn, pl).unwrap();
        conn.execute("UPDATE tracks SET loved = 0 WHERE id = ?1", [m1.id]).unwrap();
        queue_love(&conn, &[m1.id], false).unwrap();
        queue_rating(&conn, &[m1.id], 0).unwrap();
        flush(&conn).unwrap();
        assert!(client.playlists().unwrap().iter().all(|p| p.name != "Honeycomb live test"));
        let r = remove_source(&mut conn, id, None).unwrap();
        assert_eq!(r.deleted, northern.len());
        assert!(db::all_tracks(&conn).unwrap().is_empty());
    }

    #[test]
    #[ignore]
    fn live_sync_timing() {
        let Ok(url) = std::env::var("HONEYCOMB_NAVIDROME") else { return };
        let dir = std::env::temp_dir().join(format!("honeycomb-timing-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut conn = db::open(&dir.join("library.db")).unwrap();
        db::migrate(&conn).unwrap();
        migrate(&conn).unwrap();
        let id = add_source(&conn, &url, "honeycomb", "honeycomb-test").unwrap();
        let c = client(&conn, id).unwrap();
        let t = std::time::Instant::now();
        let pulled = pull(&c, &|_| {}).unwrap();
        let fetched = t.elapsed();
        let r = apply(&mut conn, id, &pulled, 0).unwrap();
        let first = t.elapsed() - fetched;
        let t = std::time::Instant::now();
        apply(&mut conn, id, &pulled, 0).unwrap();
        let again = t.elapsed();
        let t = std::time::Instant::now();
        let (ids, _) = states(&conn).unwrap();
        let st = t.elapsed();
        println!("{} songs: fetched in {fetched:?}, first apply {first:?}, re-sync apply {again:?}, states for the UI {st:?}", r.tracks);
        assert_eq!(ids.len(), r.tracks);
        remove_source(&mut conn, id, None).unwrap();
    }
}
