//! A client for Subsonic and OpenSubsonic servers (Navidrome and others).

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

const API_VERSION: &str = "1.16.1";
const CLIENT: &str = "Honeycomb";
/// A page of 500 songs with every OpenSubsonic field is around 1 MB.
const MAX_ANSWER: u64 = 32 * 1024 * 1024;
const PLAYLIST_CHUNK: usize = 200;
const LYRICS_TIMEOUT: Duration = Duration::from_secs(8);
const QUEUE_TIMEOUT: Duration = Duration::from_secs(10);
pub const QUEUE_GET_MAX: usize = 200;
pub const QUEUE_MAX: usize = 1000;
const QUEUE_BEFORE: usize = 50;

#[derive(Debug, Clone, PartialEq)]
pub enum Auth {
    Password(String),
    ApiKey(String),
}

#[derive(Debug, Clone)]
pub struct Client {
    pub base: String,
    pub user: String,
    pub auth: Auth,
    pub form_post: bool,
    pub song_lyrics: bool,
    pub index_based_queue: bool,
    agent: ureq::Agent,
    /// Keeps no connection open: on one that was, ureq sends a request again by
    /// itself when its answer gets lost, and a play would count twice.
    once: ureq::Agent,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Song {
    pub id: String,
    pub title: String,
    pub album: String,
    pub artist: String,
    pub display_artist: Option<String>,
    pub display_album_artist: Option<String>,
    pub display_composer: Option<String>,
    pub album_id: Option<String>,
    pub track: Option<u32>,
    pub disc_number: Option<u32>,
    pub year: Option<u32>,
    pub genre: Option<String>,
    pub cover_art: Option<String>,
    pub size: Option<u64>,
    pub suffix: Option<String>,
    pub duration: Option<f64>,
    pub bit_rate: Option<u32>,
    pub sampling_rate: Option<u32>,
    pub bit_depth: Option<u8>,
    pub comment: Option<String>,
    pub created: Option<String>,
    pub starred: Option<String>,
    pub user_rating: Option<u8>,
    pub play_count: Option<u32>,
    pub played: Option<String>,
    pub is_video: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Album {
    pub id: String,
    pub name: String,
    pub song: Vec<Song>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Playlist {
    pub id: String,
    pub name: String,
    pub owner: Option<String>,
    pub song_count: Option<u32>,
    pub changed: Option<String>,
    pub readonly: Option<bool>,
    pub entry: Vec<Song>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ServerInfo {
    pub kind: String,
    pub version: String,
    pub open_subsonic: bool,
    pub extensions: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LyricLine {
    /// Milliseconds from the start; None for unsynced lyrics.
    pub start: Option<f64>,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SongLyrics {
    Structured {
        synced: bool,
        /// Milliseconds; positive makes lines appear sooner.
        offset: f64,
        lines: Vec<LyricLine>,
    },
    Text(String),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlayQueue {
    /// 0-based index into `entry`, when known.
    pub current_index: Option<usize>,
    /// Song id from legacy `getPlayQueue`'s `current`, when present.
    pub current_id: Option<String>,
    pub position_ms: u64,
    pub changed: Option<String>,
    pub changed_by: Option<String>,
    pub entry: Vec<Song>,
}

/// Keep the current song, up to 50 before it, and the ones after it, up to `limit` songs.
pub fn trim_queue<T>(songs: &[T], current: usize, limit: usize) -> (&[T], usize) {
    if songs.is_empty() || limit == 0 {
        return (&[], 0);
    }
    let current = current.min(songs.len() - 1);
    if songs.len() <= limit {
        return (songs, current);
    }
    let before = QUEUE_BEFORE.min(limit - 1);
    let start = current.saturating_sub(before);
    let end = (start + limit).min(songs.len());
    (&songs[start..end], current - start)
}

fn agent() -> ureq::AgentBuilder {
    ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(10)).timeout_read(Duration::from_secs(60))
}

impl Client {
    pub fn new(base: &str, user: &str, auth: Auth) -> Client {
        Client {
            base: normalize_url(base),
            user: user.to_string(),
            auth,
            form_post: false,
            song_lyrics: false,
            index_based_queue: false,
            agent: agent().build(),
            once: agent().max_idle_connections(0).build(),
        }
    }

    /// Present a client certificate from a .p12 file on every request, for
    /// servers behind a proxy that checks one (Cloudflare Access with mTLS and the like).
    pub fn with_identity(mut self, p12: &[u8], password: &str) -> Result<Client> {
        let config = tls_config(p12, password)?;
        self.agent = agent().tls_config(config.clone()).build();
        self.once = agent().tls_config(config).max_idle_connections(0).build();
        Ok(self)
    }

    pub fn request(&self, endpoint: &str) -> ureq::Request {
        self.request_on(&self.agent, endpoint)
    }

    fn request_on(&self, agent: &ureq::Agent, endpoint: &str) -> ureq::Request {
        let r = agent
            .get(&format!("{}/rest/{endpoint}", self.base))
            .query("v", API_VERSION)
            .query("c", CLIENT)
            .query("f", "json");
        match &self.auth {
            Auth::ApiKey(key) => r.query("apiKey", key),
            Auth::Password(pw) => {
                let salt = salt();
                r.query("u", &self.user).query("t", &token(pw, &salt)).query("s", &salt)
            }
        }
    }

    fn call(&self, endpoint: &str, params: &[(&str, &str)]) -> Result<Value> {
        self.call_with(endpoint, params, None)
    }

    fn call_with(&self, endpoint: &str, params: &[(&str, &str)], timeout: Option<Duration>) -> Result<Value> {
        let mut r = self.request(endpoint);
        for (k, v) in params {
            r = r.query(k, v);
        }
        if let Some(t) = timeout {
            r = r.timeout(t);
        }
        finish(endpoint, r.call())
    }

    /// For what mustn't happen twice.
    fn call_once(&self, endpoint: &str, params: &[(&str, &str)]) -> Result<Value> {
        let r = params.iter().fold(self.request_on(&self.once, endpoint), |r, (k, v)| r.query(k, v));
        finish(endpoint, r.call())
    }

    fn call_post(&self, endpoint: &str, params: &[(&str, &str)]) -> Result<Value> {
        self.call_post_with(endpoint, params, None)
    }

    fn call_post_with(&self, endpoint: &str, params: &[(&str, &str)], timeout: Option<Duration>) -> Result<Value> {
        let started = std::time::Instant::now();
        let creds = match &self.auth {
            Auth::Password(pw) => {
                let s = salt();
                let t = token(pw, &s);
                Some((t, s))
            }
            Auth::ApiKey(_) => None,
        };
        let mut form: Vec<(&str, &str)> = Vec::with_capacity(6 + params.len());
        form.extend([("v", API_VERSION), ("c", CLIENT), ("f", "json")]);
        match (&self.auth, &creds) {
            (Auth::ApiKey(key), _) => form.push(("apiKey", key)),
            (_, Some((t, s))) => form.extend([("u", self.user.as_str()), ("t", t.as_str()), ("s", s.as_str())]),
            _ => unreachable!(),
        }
        form.extend_from_slice(params);
        let base = self.final_base(timeout)?;
        let mut req = self.agent.post(&format!("{base}/rest/{endpoint}"));
        if let Some(t) = timeout {
            let left = t.saturating_sub(started.elapsed());
            if left.is_zero() {
                bail!("Can't reach the server: timed out");
            }
            req = req.timeout(left);
        }
        finish(endpoint, req.send_form(&form))
    }

    /// Where the server really answers: a redirect (http to https, say) would drop a form's body.
    fn final_base(&self, timeout: Option<Duration>) -> Result<String> {
        let mut req = self.request("ping");
        if let Some(t) = timeout {
            req = req.timeout(t);
        }
        let resp = match req.call() {
            Ok(resp) => resp,
            Err(e) => bail!(describe(&e)),
        };
        let url = resp.get_url();
        Ok(url.split_once("/rest/ping").map_or(self.base.as_str(), |(base, _)| base).to_string())
    }

    fn get<T: DeserializeOwned + Default>(&self, endpoint: &str, params: &[(&str, &str)], key: &str) -> Result<T> {
        extract(endpoint, self.call(endpoint, params)?, key)
    }

    fn post<T: DeserializeOwned + Default>(&self, endpoint: &str, params: &[(&str, &str)], key: &str) -> Result<T> {
        extract(endpoint, self.call_post(endpoint, params)?, key)
    }

    pub fn ping(&self) -> Result<ServerInfo> {
        let r = self.call("ping", &[])?;
        let s = |k: &str| r.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
        let open = r.get("openSubsonic").and_then(Value::as_bool).unwrap_or(false);
        let mut info = ServerInfo { kind: s("type"), version: s("serverVersion"), open_subsonic: open, extensions: Vec::new() };
        if open {
            #[derive(Deserialize, Default)]
            struct Ext {
                name: String,
            }
            let exts: Vec<Ext> = self.get("getOpenSubsonicExtensions", &[], "openSubsonicExtensions").unwrap_or_default();
            info.extensions = exts.into_iter().map(|e| e.name).collect();
        }
        Ok(info)
    }

    pub fn songs_page(&self, offset: usize, count: usize) -> Result<Vec<Song>> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct R {
            song: Vec<Song>,
        }
        let (o, c) = (offset.to_string(), count.to_string());
        let params = [("query", ""), ("artistCount", "0"), ("albumCount", "0"), ("songCount", &c), ("songOffset", &o)];
        let r: R = self.get("search3", &params, "searchResult3")?;
        Ok(r.song)
    }

    pub fn album_ids_page(&self, offset: usize, count: usize) -> Result<Vec<String>> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct R {
            album: Vec<Album>,
        }
        let (o, c) = (offset.to_string(), count.to_string());
        let params = [("type", "alphabeticalByName"), ("size", c.as_str()), ("offset", o.as_str())];
        let r: R = self.get("getAlbumList2", &params, "albumList2")?;
        Ok(r.album.into_iter().map(|a| a.id).collect())
    }

    pub fn album(&self, id: &str) -> Result<Album> {
        self.get("getAlbum", &[("id", id)], "album")
    }

    pub fn song(&self, id: &str) -> Result<Song> {
        self.get("getSong", &[("id", id)], "song")
    }

    pub fn playlists(&self) -> Result<Vec<Playlist>> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct R {
            playlist: Vec<Playlist>,
        }
        Ok(self.get::<R>("getPlaylists", &[], "playlists")?.playlist)
    }

    pub fn playlist(&self, id: &str) -> Result<Playlist> {
        self.get("getPlaylist", &[("id", id)], "playlist")
    }

    /// The playlist's id, and whether the server left songs out because it doesn't know them.
    pub fn save_playlist(
        &self,
        id: Option<&str>,
        name: &str,
        songs: &[String],
        on_id: impl FnOnce(&str) -> Result<()>,
    ) -> Result<(String, bool)> {
        let as_form = self.form_post && songs.len() > PLAYLIST_CHUNK;
        let (head, rest) = if as_form || songs.len() <= PLAYLIST_CHUNK {
            (songs, &[][..])
        } else {
            songs.split_at(PLAYLIST_CHUNK)
        };
        let mut params: Vec<(&str, &str)> = match id {
            Some(id) => vec![("playlistId", id)],
            None => vec![("name", name)],
        };
        params.extend(head.iter().map(|s| ("songId", s.as_str())));
        let p: Playlist = if as_form {
            self.post("createPlaylist", &params, "playlist")?
        } else {
            extract("createPlaylist", self.call_once("createPlaylist", &params)?, "playlist")?
        };
        let short = p.song_count.is_some_and(|n| (n as usize) < head.len());
        let rid = match id {
            Some(id) => id.to_string(),
            None if !p.id.is_empty() => p.id,
            // Subsonic 1.14 and older answer with nothing: find it by name.
            None => self
                .playlists()?
                .into_iter()
                .filter(|p| p.name == name)
                .max_by(|a, b| a.changed.cmp(&b.changed))
                .map(|p| p.id)
                .ok_or_else(|| anyhow!("The server didn't say which playlist it made"))?,
        };
        on_id(&rid)?;
        for chunk in rest.chunks(PLAYLIST_CHUNK) {
            let mut params = Vec::with_capacity(1 + chunk.len());
            params.push(("playlistId", rid.as_str()));
            params.extend(chunk.iter().map(|s| ("songIdToAdd", s.as_str())));
            self.call_once("updatePlaylist", &params)?;
        }
        if id.is_some() {
            // createPlaylist with an id keeps the old name.
            self.call("updatePlaylist", &[("playlistId", rid.as_str()), ("name", name)])?;
        }
        Ok((rid, short))
    }

    pub fn delete_playlist(&self, id: &str) -> Result<()> {
        self.call_once("deletePlaylist", &[("id", id)]).map(drop)
    }

    pub fn star(&self, id: &str, on: bool) -> Result<()> {
        self.call(if on { "star" } else { "unstar" }, &[("id", id)]).map(drop)
    }

    pub fn set_rating(&self, id: &str, stars: u8) -> Result<()> {
        self.call("setRating", &[("id", id), ("rating", &stars.min(5).to_string())]).map(drop)
    }

    /// Shows the song in the server's "now playing" list; doesn't count a play.
    pub fn now_playing(&self, id: &str) -> Result<()> {
        self.call("scrobble", &[("id", id), ("submission", "false")]).map(drop)
    }

    pub fn scrobble(&self, id: &str, played_at: i64) -> Result<()> {
        let ms = (played_at * 1000).to_string();
        self.call_once("scrobble", &[("id", id), ("time", &ms), ("submission", "true")]).map(drop)
    }

    pub fn stream(&self, id: &str, transcode: Option<(&str, u32)>) -> ureq::Request {
        let r = self.request("stream").query("id", id);
        match transcode {
            Some((fmt, kbps)) => r.query("format", fmt).query("maxBitRate", &kbps.to_string()),
            None => r.query("format", "raw"),
        }
    }

    pub fn download(&self, id: &str) -> ureq::Request {
        self.request("download").query("id", id)
    }

    pub fn cover(&self, id: &str, size: u32) -> ureq::Request {
        self.request("getCoverArt").query("id", id).query("size", &size.to_string())
    }

    pub fn lyrics(&self, id: &str, artist: &str, title: &str) -> Result<Option<SongLyrics>> {
        if self.song_lyrics {
            if id.is_empty() {
                return Ok(None);
            }
            #[derive(Deserialize, Default)]
            #[serde(rename_all = "camelCase", default)]
            struct WireLine {
                start: Option<f64>,
                value: Option<String>,
            }
            #[derive(Deserialize, Default)]
            #[serde(rename_all = "camelCase", default)]
            struct Structured {
                synced: Option<bool>,
                offset: Option<f64>,
                line: Option<Vec<WireLine>>,
            }
            #[derive(Deserialize, Default)]
            #[serde(rename_all = "camelCase", default)]
            struct List {
                structured_lyrics: Option<Vec<Structured>>,
            }
            let inner = self.call_with("getLyricsBySongId", &[("id", id)], Some(LYRICS_TIMEOUT))?;
            let list: List = extract("getLyricsBySongId", inner, "lyricsList")?;
            let mut best: Option<(f64, Vec<LyricLine>)> = None;
            for entry in list.structured_lyrics.unwrap_or_default() {
                let lines: Vec<LyricLine> = entry
                    .line
                    .unwrap_or_default()
                    .into_iter()
                    .map(|l| LyricLine { start: l.start, value: l.value.unwrap_or_default() })
                    .collect();
                if !lines.iter().any(|l| !l.value.trim().is_empty()) {
                    continue;
                }
                let synced = entry.synced.unwrap_or(false) && lines.iter().any(|l| l.start.is_some());
                let offset = entry.offset.unwrap_or(0.0);
                if synced {
                    return Ok(Some(SongLyrics::Structured { synced: true, offset, lines }));
                }
                if best.is_none() {
                    best = Some((offset, lines));
                }
            }
            return Ok(best.map(|(offset, lines)| SongLyrics::Structured { synced: false, offset, lines }));
        }
        let mut params = Vec::new();
        if !artist.is_empty() {
            params.push(("artist", artist));
        }
        if !title.is_empty() {
            params.push(("title", title));
        }
        if params.is_empty() {
            return Ok(None);
        }
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Legacy {
            value: Option<String>,
        }
        let inner = self.call_with("getLyrics", &params, Some(LYRICS_TIMEOUT))?;
        let legacy: Legacy = extract("getLyrics", inner, "lyrics")?;
        Ok(legacy.value.filter(|s| !s.trim().is_empty()).map(SongLyrics::Text))
    }

    pub fn save_play_queue(
        &self,
        ids: &[String],
        current: usize,
        position_ms: u64,
        timeout: Option<Duration>,
    ) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let limit = if self.form_post { QUEUE_MAX } else { QUEUE_GET_MAX };
        let (songs, cur) = trim_queue(ids, current, limit);
        let pos = position_ms.to_string();
        let cur_idx = cur.to_string();
        let mut params: Vec<(&str, &str)> = Vec::with_capacity(songs.len() + 2);
        params.extend(songs.iter().map(|s| ("id", s.as_str())));
        let endpoint = if self.index_based_queue {
            params.push(("currentIndex", cur_idx.as_str()));
            "savePlayQueueByIndex"
        } else {
            params.push(("current", songs[cur].as_str()));
            "savePlayQueue"
        };
        params.push(("position", pos.as_str()));
        let timeout = timeout.or(Some(QUEUE_TIMEOUT));
        if self.form_post && songs.len() > QUEUE_GET_MAX {
            self.call_post_with(endpoint, &params, timeout).map(drop)
        } else {
            self.call_with(endpoint, &params, timeout).map(drop)
        }
    }

    pub fn get_play_queue(&self) -> Result<Option<PlayQueue>> {
        #[derive(Deserialize, Default)]
        #[serde(rename_all = "camelCase", default)]
        struct WireQueue {
            current: Option<Value>,
            current_index: Option<Value>,
            position: Option<Value>,
            changed: Option<String>,
            changed_by: Option<String>,
            entry: Option<Vec<Song>>,
        }
        let (endpoint, key) = if self.index_based_queue {
            ("getPlayQueueByIndex", "playQueueByIndex")
        } else {
            ("getPlayQueue", "playQueue")
        };
        let inner = self.call_with(endpoint, &[], Some(QUEUE_TIMEOUT))?;
        let Some(raw) = inner.get(key).filter(|v| !v.is_null()) else {
            return Ok(None);
        };
        let wire: WireQueue = serde_json::from_value(raw.clone()).with_context(|| format!("{endpoint}: unexpected {key}"))?;
        let entry = wire.entry.unwrap_or_default();
        if entry.is_empty() {
            return Ok(None);
        }
        let (current_index, current_id) = if self.index_based_queue {
            (value_as_usize(wire.current_index), None)
        } else {
            let cid = value_as_id(wire.current);
            let idx = cid.as_deref().and_then(|id| entry.iter().position(|s| s.id == id));
            (idx, cid)
        };
        Ok(Some(PlayQueue {
            current_index,
            current_id,
            position_ms: value_as_u64(wire.position),
            changed: wire.changed.filter(|s| !s.is_empty()),
            changed_by: wire.changed_by.filter(|s| !s.is_empty()),
            entry,
        }))
    }
}

fn value_as_id(v: Option<Value>) -> Option<String> {
    match v {
        Some(Value::String(s)) if !s.is_empty() => Some(s),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

fn value_as_usize(v: Option<Value>) -> Option<usize> {
    match v {
        Some(Value::Number(n)) => n.as_u64().and_then(|u| usize::try_from(u).ok()),
        Some(Value::String(s)) => s.parse().ok(),
        _ => None,
    }
}

fn value_as_u64(v: Option<Value>) -> u64 {
    match v {
        Some(Value::Number(n)) => n
            .as_u64()
            .or_else(|| n.as_f64().filter(|f| f.is_finite() && *f >= 0.0).map(|f| f.round() as u64))
            .unwrap_or(0),
        Some(Value::String(s)) => s.parse().unwrap_or(0),
        _ => 0,
    }
}

/// The server doesn't know the song or playlist it was asked about.
#[derive(Debug)]
pub struct NotFound(pub String);

impl std::fmt::Display for NotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NotFound {}

fn finish(endpoint: &str, resp: std::result::Result<ureq::Response, ureq::Error>) -> Result<Value> {
    let resp = match resp {
        Ok(resp) => resp,
        Err(e) => bail!(describe(&e)),
    };
    if resp.get_url().contains("cloudflareaccess.com") || resp.content_type().starts_with("text/html") {
        bail!("The server answered with a sign-in page instead of music. If it's behind Cloudflare Access or another login, add its client certificate (.p12).");
    }
    let body: Value = crate::net::read_json(resp, MAX_ANSWER).with_context(|| format!("{endpoint}: not a Subsonic answer"))?;
    let inner = body.get("subsonic-response").cloned().ok_or_else(|| anyhow!("{endpoint}: not a Subsonic answer"))?;
    if inner.get("status").and_then(Value::as_str) != Some("ok") {
        let e = inner.get("error");
        let code = e.and_then(|e| e.get("code")).and_then(Value::as_i64).unwrap_or(0);
        let msg = e.and_then(|e| e.get("message")).and_then(Value::as_str).unwrap_or("unknown error");
        let refused = format!("The server refused {endpoint}: {msg}");
        match code {
            40 | 41 | 44 => bail!("The server didn't accept the username or password"),
            70 => return Err(NotFound(refused).into()),
            _ => bail!(refused),
        }
    }
    Ok(inner)
}

fn extract<T: DeserializeOwned + Default>(endpoint: &str, inner: Value, key: &str) -> Result<T> {
    match inner.get(key) {
        Some(v) if !v.is_null() => serde_json::from_value(v.clone()).with_context(|| format!("{endpoint}: unexpected {key}")),
        _ => Ok(T::default()),
    }
}

fn tls_config(p12: &[u8], password: &str) -> Result<std::sync::Arc<rustls::ClientConfig>> {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    let store = p12_keystore::KeyStore::from_pkcs12(p12, password).map_err(|_| anyhow!("Couldn't open the certificate: wrong password, or not a .p12 file"))?;
    let (_, chain) = store.private_key_chain().ok_or_else(|| anyhow!("The .p12 file has no private key in it"))?;
    let certs: Vec<CertificateDer<'static>> = chain.chain().iter().map(|c| CertificateDer::from(c.as_der().to_vec())).collect();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(chain.key().to_vec()));
    let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let config = rustls::ClientConfig::builder_with_provider(std::sync::Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_client_auth_cert(certs, key)
        .context("The certificate in the .p12 file can't be used")?;
    Ok(std::sync::Arc::new(config))
}

/// A request error for people to read. ureq's own messages include the URL,
/// and with it the login token, so they're never shown or logged.
pub fn describe(e: &ureq::Error) -> String {
    match e {
        ureq::Error::Status(401 | 403, _) => "The server didn't accept the username or password".into(),
        ureq::Error::Status(code, _) => format!("The server answered with error {code}"),
        ureq::Error::Transport(t) => {
            let why = t.message().filter(|m| !m.contains("?")).map(|m| format!(" ({m})")).unwrap_or_default();
            format!("Can't reach the server: {}{why}", t.kind())
        }
    }
}

pub fn normalize_url(s: &str) -> String {
    let s = s.trim().trim_end_matches('/');
    let s = s.strip_suffix("/rest").unwrap_or(s);
    if s.starts_with("http://") || s.starts_with("https://") {
        return s.to_string();
    }
    let host = s.split([':', '/']).next().unwrap_or_default();
    let local = host == "localhost"
        || host.ends_with(".local")
        || host.parse::<std::net::Ipv4Addr>().is_ok_and(|ip| ip.is_private() || ip.is_loopback() || ip.is_link_local());
    format!("{}://{s}", if local { "http" } else { "https" })
}

fn salt() -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    (0..12).map(|_| format!("{:x}", rng.gen_range(0..16u8))).collect()
}

pub(crate) fn token(password: &str, salt: &str) -> String {
    use md5::{Digest, Md5};
    Md5::digest(format!("{password}{salt}").as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

pub fn parse_time(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[10] != b'T' {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, sec) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    let rest = &s[19..];
    let rest = rest.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = match rest.chars().next() {
        Some(sign @ ('+' | '-')) => {
            let hh: i64 = rest.get(1..3)?.parse().ok()?;
            let mins = rest.get(3..).map(|m| m.trim_start_matches(':')).unwrap_or("");
            let mm: i64 = if mins.is_empty() { 0 } else { mins.get(..2)?.parse().ok()? };
            (hh * 3600 + mm * 60) * if sign == '-' { -1 } else { 1 }
        }
        _ => 0,
    };
    // Days from civil (Howard Hinnant's algorithm).
    let (y2, m2) = if mo <= 2 { (y - 1, mo + 9) } else { (y, mo - 3) };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * m2 + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(days * 86400 + h * 3600 + mi * 60 + sec - offset)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    pub type Handler = Arc<dyn Fn(&str, &HashMap<String, Vec<String>>) -> (u16, String) + Send + Sync>;

    pub struct Req {
        pub method: String,
        pub endpoint: String,
        pub query: Option<String>,
        pub content_type: String,
        pub params: HashMap<String, Vec<String>>,
    }

    pub fn fake(handler: Handler) -> (String, Arc<Mutex<Vec<(String, HashMap<String, Vec<String>>)>>>) {
        let log = Arc::new(Mutex::new(Vec::new()));
        let log2 = log.clone();
        let url = serve(handler, move |req| {
            log2.lock().unwrap().push((req.endpoint, req.params));
        });
        (url, log)
    }

    pub fn fake_requests(handler: Handler) -> (String, Arc<Mutex<Vec<Req>>>) {
        let log = Arc::new(Mutex::new(Vec::new()));
        let log2 = log.clone();
        let url = serve(handler, move |req| {
            log2.lock().unwrap().push(req);
        });
        (url, log)
    }

    fn serve(handler: Handler, record: impl Fn(Req) + Send + 'static) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let mut line = String::new();
                let mut r = BufReader::new(s.try_clone().unwrap());
                if r.read_line(&mut line).is_err() || line.is_empty() {
                    continue;
                }
                let mut content_len: usize = 0;
                let mut content_type = String::new();
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).is_err() || h.trim().is_empty() {
                        break;
                    }
                    if let Some((k, v)) = h.split_once(':') {
                        if k.eq_ignore_ascii_case("content-length") {
                            content_len = v.trim().parse().unwrap_or(0);
                        } else if k.eq_ignore_ascii_case("content-type") {
                            content_type = v.trim().to_string();
                        }
                    }
                }
                let mut body_bytes = vec![0u8; content_len];
                if content_len > 0 && r.read_exact(&mut body_bytes).is_err() {
                    continue;
                }
                let mut parts = line.split_whitespace();
                let method = parts.next().unwrap_or("").to_string();
                let target = parts.next().unwrap_or("/").to_string();
                let (path, query) = match target.split_once('?') {
                    Some((p, qs)) => (p, Some(qs.to_string())),
                    None => (target.as_str(), None),
                };
                let endpoint = path.trim_start_matches("/rest/").to_string();
                let mut q: HashMap<String, Vec<String>> = HashMap::new();
                let mut parse = |src: &str| {
                    for pair in src.split('&').filter(|p| !p.is_empty()) {
                        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                        q.entry(decode(k)).or_default().push(decode(v));
                    }
                };
                if let Some(qs) = &query {
                    parse(qs);
                }
                if content_len > 0 {
                    let form = String::from_utf8_lossy(&body_bytes);
                    parse(&form);
                }
                let (code, body) = handler(&endpoint, &q);
                record(Req { method, endpoint, query, content_type, params: q });
                let _ = write!(
                    s,
                    "HTTP/1.1 {code} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        url
    }

    fn decode(s: &str) -> String {
        let mut out = Vec::new();
        let b = s.as_bytes();
        let mut i = 0;
        while i < b.len() {
            match b[i] {
                b'%' if i + 2 < b.len() => {
                    out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap_or(b'?'));
                    i += 3;
                }
                b'+' => {
                    out.push(b' ');
                    i += 1;
                }
                c => {
                    out.push(c);
                    i += 1;
                }
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    pub fn ok(extra: &str) -> String {
        let sep = if extra.is_empty() { "" } else { "," };
        format!(r#"{{"subsonic-response":{{"status":"ok","version":"1.16.1","type":"fake","openSubsonic":true{sep}{extra}}}}}"#)
    }

    #[test]
    fn now_playing_is_not_a_play() {
        let (url, log) = fake(Arc::new(|_, _| (200, ok(""))));
        Client::new(&url, "ann", Auth::Password("pw".into())).now_playing("s1").unwrap();
        let log = log.lock().unwrap();
        assert_eq!(log[0].0, "scrobble");
        assert_eq!((log[0].1["id"][0].as_str(), log[0].1["submission"][0].as_str()), ("s1", "false"));
    }

    #[test]
    fn requests_carry_a_salted_token() {
        let (url, log) = fake(Arc::new(|_, _| (200, ok(""))));
        let c = Client::new(&url, "ann", Auth::Password("sesame".into()));
        c.ping().unwrap();
        let log = log.lock().unwrap();
        let q = &log[0].1;
        assert_eq!(log[0].0, "ping");
        assert_eq!(q["u"][0], "ann");
        assert!(!q.contains_key("p"), "the password itself is never sent");
        let (t, s) = (&q["t"][0], &q["s"][0]);
        assert_eq!(*t, token("sesame", s));
        assert_eq!(token("sesame", "c19b2d"), "26719a1196d2a940705a59634eb18eab");
    }

    #[test]
    fn api_keys_replace_the_user_and_token() {
        let (url, log) = fake(Arc::new(|_, _| (200, ok(""))));
        Client::new(&url, "ann", Auth::ApiKey("k1".into())).ping().unwrap();
        let q = &log.lock().unwrap()[0].1;
        assert_eq!(q["apiKey"][0], "k1");
        assert!(!q.contains_key("u") && !q.contains_key("t"));
    }

    #[test]
    fn errors_become_readable_messages() {
        let (url, _) = fake(Arc::new(|ep, _| match ep {
            "ping" => (200, r#"{"subsonic-response":{"status":"failed","error":{"code":40,"message":"Wrong username or password"}}}"#.into()),
            _ => (500, String::new()),
        }));
        let c = Client::new(&url, "ann", Auth::Password("x".into()));
        assert!(c.ping().unwrap_err().to_string().contains("username or password"));
        assert!(c.playlists().unwrap_err().to_string().contains("500"));
    }

    #[test]
    fn extensions_are_read_when_the_server_has_them() {
        let (url, _) = fake(Arc::new(|ep, _| match ep {
            "getOpenSubsonicExtensions" => (200, ok(r#""openSubsonicExtensions":[{"name":"songLyrics","versions":[1]},{"name":"apiKeyAuthentication","versions":[1]}]"#)),
            _ => (200, ok(r#""serverVersion":"0.64.2""#)),
        }));
        let info = Client::new(&url, "a", Auth::Password("x".into())).ping().unwrap();
        assert_eq!(info.kind, "fake");
        assert_eq!(info.version, "0.64.2");
        assert_eq!(info.extensions, ["songLyrics", "apiKeyAuthentication"]);
    }

    /// A .p12 file with the password "pw". None without openssl.
    pub fn test_p12(name: &str) -> Option<Vec<u8>> {
        let dir = std::env::temp_dir().join(format!("hc-p12-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sh = format!(
            "cd '{}' && openssl req -x509 -newkey rsa:2048 -nodes -keyout k.pem -out c.pem -days 1 -subj /CN=test 2>/dev/null && openssl pkcs12 -export -inkey k.pem -in c.pem -out t.p12 -passout pass:pw 2>/dev/null",
            dir.display()
        );
        // Git for Windows' shell would turn "/CN=test" into a file path.
        let made = std::process::Command::new("sh").args(["-c", &sh]).env("MSYS_NO_PATHCONV", "1").status();
        if !made.map(|s| s.success()).unwrap_or(false) {
            eprintln!("no openssl here, skipping");
            return None;
        }
        let p12 = std::fs::read(dir.join("t.p12")).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        Some(p12)
    }

    #[test]
    fn client_certificates_load_from_p12() {
        let Some(p12) = test_p12("load") else { return };
        let c = Client::new("127.0.0.1:1", "u", Auth::Password("p".into()));
        assert!(c.clone().with_identity(&p12, "pw").is_ok());
        let e = c.with_identity(&p12, "wrong").unwrap_err().to_string();
        assert!(e.contains("wrong password"), "{e}");
    }

    #[test]
    fn errors_never_show_the_login() {
        let c = Client::new("http://127.0.0.1:9", "ann", Auth::Password("sesame".into()));
        let e = c.ping().unwrap_err().to_string();
        assert!(e.starts_with("Can't reach the server"), "{e}");
        assert!(!e.contains("ann") && !e.contains("t=") && !e.contains("rest/"), "{e}");
    }

    #[test]
    fn urls_get_a_scheme() {
        assert_eq!(normalize_url("music.example.com/"), "https://music.example.com");
        assert_eq!(normalize_url("192.168.1.5:4533"), "http://192.168.1.5:4533");
        assert_eq!(normalize_url("localhost:4533/rest"), "http://localhost:4533");
        assert_eq!(normalize_url("http://nas.example.com:4533"), "http://nas.example.com:4533");
    }

    #[test]
    fn iso_times_parse() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time("2026-11-09T09:18:38.791068+02:00"), Some(1794208718));
        assert_eq!(parse_time("2000-03-01T00:00:00-01:30"), Some(951874200));
        assert_eq!(parse_time("1970-01-01T02:00:00+02"), Some(0));
        assert_eq!(parse_time("1970-01-01T02:00:00+0200"), Some(0));
        assert_eq!(parse_time("1970-01-01T00:00:00+"), None);
        assert_eq!(parse_time("1970-01-01T00:00:00+02:3"), None);
        assert_eq!(parse_time("nope"), None);
    }

    #[test]
    fn a_play_isnt_sent_again_when_its_answer_gets_lost() {
        // Keeps connections open, and closes one instead of answering a play it counted.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let plays = Arc::new(Mutex::new(0));
        let counted = plays.clone();
        std::thread::spawn(move || {
            for mut s in listener.incoming().flatten() {
                let counted = counted.clone();
                std::thread::spawn(move || {
                    let mut r = BufReader::new(s.try_clone().unwrap());
                    loop {
                        let (mut line, mut header) = (String::new(), String::new());
                        if r.read_line(&mut line).unwrap_or(0) == 0 {
                            return;
                        }
                        while r.read_line(&mut header).is_ok_and(|n| n > 2) {}
                        if line.contains("/scrobble") {
                            *counted.lock().unwrap() += 1;
                            return;
                        }
                        let body = ok("");
                        let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                    }
                });
            }
        });
        let c = Client::new(&url, "ann", Auth::Password("pw".into()));
        c.song("a").unwrap();
        assert!(c.scrobble("a", 1000).is_err());
        assert_eq!(*plays.lock().unwrap(), 1);
    }

    #[test]
    fn form_post_sends_playlist_in_body_without_query() {
        let (url, log) = fake_requests(Arc::new(|ep, _| match ep {
            "createPlaylist" => (200, ok(r#""playlist":{"id":"pl-1","name":"Big"}"#)),
            _ => (200, ok("")),
        }));
        let mut c = Client::new(&url, "ann", Auth::Password("pw".into()));
        c.form_post = true;
        let songs: Vec<String> = (0..250).map(|i| format!("s{i}")).collect();
        let (id, _) = c.save_playlist(None, "Big", &songs, |_| Ok(())).unwrap();
        assert_eq!(id, "pl-1");
        {
            let log = log.lock().unwrap();
            assert_eq!(log.len(), 2);
            assert_eq!(log[0].endpoint, "ping");
            let req = &log[1];
            assert_eq!((req.method.as_str(), req.endpoint.as_str()), ("POST", "createPlaylist"));
            assert_eq!(req.query, None, "all parameters must be in the body");
            assert!(req.content_type.starts_with("application/x-www-form-urlencoded"), "{}", req.content_type);
            assert_eq!(req.params["v"], ["1.16.1"]);
            assert_eq!(req.params["c"], ["Honeycomb"]);
            assert_eq!(req.params["f"], ["json"]);
            assert_eq!(req.params["u"], ["ann"]);
            assert!(req.params.contains_key("t") && req.params.contains_key("s"));
            assert_eq!(req.params["name"], ["Big"]);
            assert_eq!(req.params["songId"], songs);
        }

        log.lock().unwrap().clear();
        c.save_playlist(Some("pl-1"), "Renamed", &songs, |_| Ok(())).unwrap();
        let log = log.lock().unwrap();
        assert_eq!(log.len(), 3);
        assert_eq!((log[1].method.as_str(), log[1].endpoint.as_str(), &log[1].query), ("POST", "createPlaylist", &None));
        assert_eq!(log[1].params["playlistId"], ["pl-1"]);
        assert_eq!(log[1].params["songId"], songs);
        assert_eq!((log[2].method.as_str(), log[2].endpoint.as_str()), ("GET", "updatePlaylist"));
        assert_eq!((log[2].params["playlistId"][0].as_str(), log[2].params["name"][0].as_str()), ("pl-1", "Renamed"));
    }

    #[test]
    fn long_playlists_survive_a_redirect() {
        let (url, log) = fake_requests(Arc::new(|ep, _| match ep {
            "createPlaylist" => (200, ok(r#""playlist":{"id":"pl-1","name":"Big"}"#)),
            _ => (200, ok("")),
        }));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let front = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let mut r = BufReader::new(s.try_clone().unwrap());
                let mut line = String::new();
                let _ = r.read_line(&mut line);
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).is_err() || h.trim().is_empty() {
                        break;
                    }
                }
                let target = line.split_whitespace().nth(1).unwrap_or("/");
                let _ = write!(s, "HTTP/1.1 301 X\r\nLocation: {url}{target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            }
        });
        let mut c = Client::new(&front, "ann", Auth::Password("pw".into()));
        c.form_post = true;
        let songs: Vec<String> = (0..250).map(|i| format!("s{i}")).collect();
        assert_eq!(c.save_playlist(None, "Big", &songs, |_| Ok(())).unwrap().0, "pl-1");
        let log = log.lock().unwrap();
        let sent = log.last().unwrap();
        assert_eq!((sent.method.as_str(), sent.endpoint.as_str()), ("POST", "createPlaylist"));
        assert_eq!(sent.params["songId"], songs);
    }

    #[test]
    fn long_playlist_without_form_post_is_chunked() {
        let (url, log) = fake_requests(Arc::new(|ep, _| match ep {
            "createPlaylist" => (200, ok(r#""playlist":{"id":"pl-2","name":"Long"}"#)),
            _ => (200, ok("")),
        }));
        let c = Client::new(&url, "ann", Auth::Password("pw".into()));
        assert!(!c.form_post);
        let songs: Vec<String> = (0..450).map(|i| format!("s{i}")).collect();
        let (id, _) = c.save_playlist(None, "Long", &songs, |_| Ok(())).unwrap();
        assert_eq!(id, "pl-2");
        {
            let log = log.lock().unwrap();
            assert_eq!(log.len(), 3);
            assert!(log.iter().all(|r| r.method == "GET" && r.query.is_some()));
            assert_eq!((log[0].endpoint.as_str(), log[0].params["name"][0].as_str()), ("createPlaylist", "Long"));
            assert_eq!(log[0].params["songId"].as_slice(), &songs[..200]);
            assert_eq!((log[1].endpoint.as_str(), log[1].params["playlistId"][0].as_str()), ("updatePlaylist", "pl-2"));
            assert_eq!(log[1].params["songIdToAdd"].as_slice(), &songs[200..400]);
            assert_eq!((log[2].endpoint.as_str(), log[2].params["playlistId"][0].as_str()), ("updatePlaylist", "pl-2"));
            assert_eq!(log[2].params["songIdToAdd"].as_slice(), &songs[400..]);
        }

        // At most 200 songs still go in one GET.
        log.lock().unwrap().clear();
        c.save_playlist(None, "Exact", &songs[..200], |_| Ok(())).unwrap();
        let log = log.lock().unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].endpoint, "createPlaylist");
        assert_eq!(log[0].params["songId"].as_slice(), &songs[..200]);
    }

    #[test]
    fn structured_lyrics_read_synced_unsynced_priority_and_empty() {
        let (url, log) = fake(Arc::new(|_, q| match q.get("id").and_then(|v| v.first()).map(String::as_str) {
            Some("synced") => (
                200,
                ok(r#""lyricsList":{"structuredLyrics":[{"lang":"eng","synced":true,"offset":500,"line":[{"start":12500,"value":"First"},{"start":5000,"value":"Intro"}]}]}"#),
            ),
            Some("unsynced") => (
                200,
                ok(r#""lyricsList":{"structuredLyrics":[{"lang":"eng","synced":false,"line":[{"value":"Line one"},{"value":""},{"value":"Line two"}]}]}"#),
            ),
            Some("second") => (
                200,
                ok(r#""lyricsList":{"structuredLyrics":[{"lang":"eng","synced":false,"line":[{"value":"Plain"}]},{"lang":"eng","synced":true},{"lang":"eng","synced":true,"offset":-250,"line":[{"start":1000,"value":"Timed"}]}]}"#),
            ),
            Some("two-unsynced") => (
                200,
                ok(r#""lyricsList":{"structuredLyrics":[{"lang":"eng","synced":false,"line":[{"value":"First plain"}]},{"lang":"fra","synced":false,"line":[{"value":"Second plain"}]}]}"#),
            ),
            Some("empty-list") => (200, ok(r#""lyricsList":{}"#)),
            Some("empty-lines") => (200, ok(r#""lyricsList":{"structuredLyrics":[{"lang":"eng","synced":true,"line":[]},{"lang":"eng","synced":false,"line":[{"value":"   "}]}]}"#)),
            _ => (200, ok("")),
        }));
        let mut c = Client::new(&url, "ann", Auth::Password("pw".into()));
        c.song_lyrics = true;

        assert_eq!(
            c.lyrics("synced", "Ann", "Song").unwrap(),
            Some(SongLyrics::Structured {
                synced: true,
                offset: 500.0,
                lines: vec![
                    LyricLine { start: Some(12500.0), value: "First".into() },
                    LyricLine { start: Some(5000.0), value: "Intro".into() },
                ],
            })
        );
        {
            let log = log.lock().unwrap();
            assert_eq!((log[0].0.as_str(), log[0].1["id"][0].as_str()), ("getLyricsBySongId", "synced"));
        }

        assert_eq!(
            c.lyrics("unsynced", "Ann", "Song").unwrap(),
            Some(SongLyrics::Structured {
                synced: false,
                offset: 0.0,
                lines: vec![
                    LyricLine { start: None, value: "Line one".into() },
                    LyricLine { start: None, value: "".into() },
                    LyricLine { start: None, value: "Line two".into() },
                ],
            })
        );

        assert_eq!(
            c.lyrics("second", "Ann", "Song").unwrap(),
            Some(SongLyrics::Structured {
                synced: true,
                offset: -250.0,
                lines: vec![LyricLine { start: Some(1000.0), value: "Timed".into() }],
            })
        );

        assert_eq!(
            c.lyrics("two-unsynced", "Ann", "Song").unwrap(),
            Some(SongLyrics::Structured {
                synced: false,
                offset: 0.0,
                lines: vec![LyricLine { start: None, value: "First plain".into() }],
            })
        );

        assert_eq!(c.lyrics("empty-list", "Ann", "Song").unwrap(), None);
        assert_eq!(c.lyrics("empty-lines", "Ann", "Song").unwrap(), None);
        assert_eq!(c.lyrics("missing", "Ann", "Song").unwrap(), None);
    }

    #[test]
    fn legacy_lyrics_use_get_lyrics() {
        let (url, log) = fake(Arc::new(|_, q| match q.get("title").and_then(|v| v.first()).map(String::as_str) {
            Some("Found") => (200, ok(r#""lyrics":{"artist":"Ann","title":"Found","value":"[00:02.00]Hello"}"#)),
            Some("Blank") => (200, ok(r#""lyrics":{"artist":"Ann","title":"Blank","value":"  \n "}"#)),
            _ => (200, ok(r#""lyrics":{}"#)),
        }));
        let c = Client::new(&url, "ann", Auth::Password("pw".into()));
        assert!(!c.song_lyrics);

        assert_eq!(c.lyrics("s1", "Ann", "Found").unwrap(), Some(SongLyrics::Text("[00:02.00]Hello".into())));
        let log = log.lock().unwrap();
        assert_eq!(log[0].0, "getLyrics");
        assert_eq!((log[0].1["artist"][0].as_str(), log[0].1["title"][0].as_str()), ("Ann", "Found"));
        drop(log);

        assert_eq!(c.lyrics("s1", "Ann", "Blank").unwrap(), None);
        assert_eq!(c.lyrics("s1", "Ann", "Missing").unwrap(), None);
    }

    #[test]
    fn play_queue_save_and_load_by_index() {
        let (url, log) = fake_requests(Arc::new(|ep, _| match ep {
            "getPlayQueueByIndex" => (
                200,
                ok(r#""playQueueByIndex":{"currentIndex":1,"position":151000,"changed":"2026-12-20T10:00:00Z","changedBy":"Navidrome","entry":[{"id":"s1","title":"One"},{"id":"s2","title":"Two"},{"id":"s1","title":"One"}]}"#),
            ),
            _ => (200, ok("")),
        }));
        let mut c = Client::new(&url, "ann", Auth::Password("pw".into()));
        c.index_based_queue = true;

        let ids: Vec<String> = ["s1", "s2", "s1"].into_iter().map(String::from).collect();
        c.save_play_queue(&ids, 2, 151_000, None).unwrap();
        {
            let log = log.lock().unwrap();
            assert_eq!(log.len(), 1);
            assert_eq!((log[0].method.as_str(), log[0].endpoint.as_str()), ("GET", "savePlayQueueByIndex"));
            assert_eq!(log[0].params["id"], ids);
            assert_eq!(log[0].params["currentIndex"], ["2"]);
            assert_eq!(log[0].params["position"], ["151000"]);
            assert!(!log[0].params.contains_key("current"));
        }

        let pq = c.get_play_queue().unwrap().unwrap();
        assert_eq!(pq.current_index, Some(1));
        assert_eq!(pq.current_id, None);
        assert_eq!(pq.position_ms, 151_000);
        assert_eq!(pq.changed.as_deref(), Some("2026-12-20T10:00:00Z"));
        assert_eq!(pq.changed_by.as_deref(), Some("Navidrome"));
        assert_eq!(pq.entry.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["s1", "s2", "s1"]);
        assert_eq!(log.lock().unwrap().last().unwrap().endpoint, "getPlayQueueByIndex");
    }

    #[test]
    fn play_queue_save_and_load_legacy_with_string_and_number_current() {
        let mode = Arc::new(std::sync::atomic::AtomicU8::new(0));
        let m2 = mode.clone();
        let (url, log) = fake_requests(Arc::new(move |ep, _| match ep {
            "getPlayQueue" => match m2.load(std::sync::atomic::Ordering::SeqCst) {
                0 => (
                    200,
                    ok(r#""playQueue":{"current":"s2","position":42000,"changed":"2026-12-20T10:00:00Z","changedBy":"Symfonium","entry":[{"id":"s1"},{"id":"s2"}]}"#),
                ),
                _ => (
                    200,
                    ok(r#""playQueue":{"current":42,"position":12500,"entry":[{"id":"41"},{"id":"42"}]}"#),
                ),
            },
            _ => (200, ok("")),
        }));
        let c = Client::new(&url, "ann", Auth::Password("pw".into()));
        assert!(!c.index_based_queue);

        let ids: Vec<String> = ["s1", "s2"].into_iter().map(String::from).collect();
        c.save_play_queue(&ids, 1, 42_000, None).unwrap();
        {
            let log = log.lock().unwrap();
            assert_eq!((log[0].method.as_str(), log[0].endpoint.as_str()), ("GET", "savePlayQueue"));
            assert_eq!(log[0].params["id"], ids);
            assert_eq!(log[0].params["current"], ["s2"]);
            assert_eq!(log[0].params["position"], ["42000"]);
            assert!(!log[0].params.contains_key("currentIndex"));
        }

        let pq = c.get_play_queue().unwrap().unwrap();
        assert_eq!(pq.current_id.as_deref(), Some("s2"));
        assert_eq!(pq.current_index, Some(1));
        assert_eq!(pq.position_ms, 42_000);
        assert_eq!(pq.changed_by.as_deref(), Some("Symfonium"));

        mode.store(1, std::sync::atomic::Ordering::SeqCst);
        let pq = c.get_play_queue().unwrap().unwrap();
        assert_eq!(pq.current_id.as_deref(), Some("42"));
        assert_eq!(pq.current_index, Some(1));
        assert_eq!(pq.position_ms, 12_500);
        assert_eq!(pq.changed, None);
        assert_eq!(pq.changed_by, None);
    }

    #[test]
    fn play_queue_handles_missing_fields_and_empty_responses() {
        let step = Arc::new(std::sync::atomic::AtomicU8::new(0));
        let s2 = step.clone();
        let (url, _) = fake(Arc::new(move |_, _| match s2.load(std::sync::atomic::Ordering::SeqCst) {
            0 => (200, ok("")),
            1 => (200, ok(r#""playQueue":{}"#)),
            2 => (200, ok(r#""playQueue":{"entry":[]}"#)),
            3 => (200, ok(r#""playQueue":{"entry":null}"#)),
            4 => (200, ok(r#""playQueue":{"entry":[{"id":"s1"}]}"#)),
            5 => (200, ok(r#""playQueueByIndex":{}"#)),
            _ => (200, ok(r#""playQueueByIndex":{"entry":[{"id":"s1"}]}"#)),
        }));
        let mut c = Client::new(&url, "ann", Auth::Password("pw".into()));

        for n in 0..=3 {
            step.store(n, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(c.get_play_queue().unwrap(), None, "case {n}");
        }
        step.store(4, std::sync::atomic::Ordering::SeqCst);
        let pq = c.get_play_queue().unwrap().unwrap();
        assert_eq!((pq.current_index, pq.current_id.as_deref(), pq.position_ms, pq.changed.as_deref(), pq.changed_by.as_deref()), (None, None, 0, None, None));
        assert_eq!(pq.entry.len(), 1);

        c.index_based_queue = true;
        step.store(5, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(c.get_play_queue().unwrap(), None);

        step.store(6, std::sync::atomic::Ordering::SeqCst);
        let pq = c.get_play_queue().unwrap().unwrap();
        assert_eq!((pq.current_index, pq.position_ms, pq.changed, pq.changed_by), (None, 0, None, None));
        assert_eq!(pq.entry[0].id, "s1");
    }

    #[test]
    fn long_play_queue_trims_around_current_and_uses_form_post() {
        let all: Vec<usize> = (0..1500).collect();
        let (slice, idx) = trim_queue(&all, 120, QUEUE_MAX);
        assert_eq!((slice.len(), slice[0], *slice.last().unwrap(), idx, slice[idx]), (1000, 70, 1069, 50, 120));
        let (slice, idx) = trim_queue(&all, 10, QUEUE_MAX);
        assert_eq!((slice.len(), slice[0], idx, slice[idx]), (1000, 0, 10, 10));
        let (slice, idx) = trim_queue(&all, 1480, QUEUE_MAX);
        assert_eq!((slice.len(), slice[0], *slice.last().unwrap(), idx, slice[idx]), (70, 1430, 1499, 50, 1480));
        let (slice, idx) = trim_queue(&all[..200], 150, QUEUE_GET_MAX);
        assert_eq!((slice.len(), slice[0], idx, slice[idx]), (200, 0, 150, 150));

        let (url, log) = fake_requests(Arc::new(|_, _| (200, ok(""))));
        let songs: Vec<String> = (0..1200).map(|i| format!("s{i}")).collect();

        // With formPost + indexBasedQueue: POST with 1,000 songs around index 100 -> currentIndex 50.
        let mut c = Client::new(&url, "ann", Auth::Password("pw".into()));
        c.form_post = true;
        c.index_based_queue = true;
        c.save_play_queue(&songs, 100, 9000, None).unwrap();
        {
            let log = log.lock().unwrap();
            let req = log.last().unwrap();
            assert_eq!((req.method.as_str(), req.endpoint.as_str(), &req.query), ("POST", "savePlayQueueByIndex", &None));
            assert_eq!(req.params["id"].len(), 1000);
            assert_eq!((req.params["id"][0].as_str(), req.params["id"][50].as_str(), req.params["id"][999].as_str()), ("s50", "s100", "s1049"));
            assert_eq!(req.params["currentIndex"], ["50"]);
            assert_eq!(req.params["position"], ["9000"]);
        }

        // Without formPost: GET capped at 200 songs around index 80 -> currentIndex 50 (s30..s230).
        log.lock().unwrap().clear();
        c.form_post = false;
        c.save_play_queue(&songs[..300], 80, 5000, None).unwrap();
        {
            let log = log.lock().unwrap();
            assert_eq!(log.len(), 1);
            assert_eq!((log[0].method.as_str(), log[0].endpoint.as_str()), ("GET", "savePlayQueueByIndex"));
            assert_eq!(log[0].params["id"].len(), 200);
            assert_eq!((log[0].params["id"][0].as_str(), log[0].params["id"][50].as_str(), log[0].params["id"][199].as_str()), ("s30", "s80", "s229"));
            assert_eq!(log[0].params["currentIndex"], ["50"]);
        }

        // Without formPost and without indexBasedQueue: GET capped at 200 songs with current = "s80".
        log.lock().unwrap().clear();
        c.index_based_queue = false;
        c.save_play_queue(&songs[..300], 80, 5000, None).unwrap();
        {
            let log = log.lock().unwrap();
            assert_eq!(log.len(), 1);
            assert_eq!((log[0].method.as_str(), log[0].endpoint.as_str()), ("GET", "savePlayQueue"));
            assert_eq!(log[0].params["id"].len(), 200);
            assert_eq!(log[0].params["current"], ["s80"]);
        }
    }
}
