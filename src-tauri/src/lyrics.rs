//! Lyrics for the now-playing panel. For local files: lyrics embedded in
//! the file's tags, a `.lrc` file next to it, then LRCLIB (lrclib.net, a free
//! and open lyrics database) when online lookup is on. For server songs: an
//! offline copy's tags, the server, then LRCLIB. Only LRCLIB answers are
//! cached in the library database, including "not found".

use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::models::{Track, now_secs};

const LRCLIB: &str = "https://lrclib.net/api";
/// Ask LRCLIB again about a track it didn't have after this long.
const RETRY_MISSING_SECS: i64 = 14 * 86400;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Line {
    /// Seconds from the start; None for unsynced lyrics.
    pub time: Option<f64>,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Lyrics {
    /// "embedded", "file", "server", "lrclib" or "none".
    pub source: &'static str,
    pub synced: bool,
    pub instrumental: bool,
    pub lines: Vec<Line>,
}

impl Lyrics {
    fn none() -> Self {
        Lyrics { source: "none", synced: false, instrumental: false, lines: Vec::new() }
    }

    fn from_text(source: &'static str, text: &str) -> Option<Self> {
        let lines = parse(text);
        if lines.is_empty() {
            return None;
        }
        let synced = lines.iter().any(|l| l.time.is_some());
        Some(Lyrics { source, synced, instrumental: false, lines })
    }
}

/// Parse LRC (`[01:23.45]text`, several stamps per line allowed, `[offset:+250]`)
/// or plain text. Plain text keeps its blank lines as stanza breaks.
pub fn parse(text: &str) -> Vec<Line> {
    let text = text.trim_start_matches('\u{feff}');
    let mut offset = 0.0;
    let mut timed = Vec::new();
    let mut plain = Vec::new();
    for raw in text.lines() {
        let mut rest = raw.trim();
        let mut stamps = Vec::new();
        while let Some(body) = rest.strip_prefix('[') {
            let Some(end) = body.find(']') else { break };
            let tag = &body[..end];
            if let Some(t) = parse_stamp(tag) {
                stamps.push(t);
            } else if let Some(v) = tag.strip_prefix("offset:") {
                // Positive offsets make lyrics appear sooner.
                offset = v.trim().parse::<f64>().unwrap_or(0.0) / 1000.0;
            } else if tag.contains(':') && stamps.is_empty() {
                // Metadata like [ar:Artist]; not a lyric line.
                rest = "";
                break;
            } else {
                break;
            }
            rest = body[end + 1..].trim_start();
        }
        if stamps.is_empty() {
            if !raw.trim_start().starts_with('[') {
                plain.push(raw.trim().to_string());
            }
        } else {
            for t in stamps {
                timed.push((t, rest.trim().to_string()));
            }
        }
    }
    if !timed.is_empty() {
        timed.sort_by(|a, b| a.0.total_cmp(&b.0));
        return timed
            .into_iter()
            .map(|(t, text)| Line { time: Some((t - offset).max(0.0)), text })
            .collect();
    }
    plain_lines(plain)
}

/// Trim blank lines at the ends and collapse runs of blanks into single stanza breaks.
fn plain_lines(lines: impl IntoIterator<Item = String>) -> Vec<Line> {
    let mut out: Vec<Line> = Vec::new();
    for l in lines {
        if l.is_empty() && out.last().is_none_or(|p: &Line| p.text.is_empty()) {
            continue;
        }
        out.push(Line { time: None, text: l });
    }
    while out.last().is_some_and(|l| l.text.is_empty()) {
        out.pop();
    }
    out
}

/// `mm:ss`, `mm:ss.xx` or `mm:ss:xx` into seconds.
fn parse_stamp(tag: &str) -> Option<f64> {
    let (min, rest) = tag.split_once(':')?;
    let min: f64 = min.trim().parse().ok()?;
    let rest = rest.replacen(':', ".", 1);
    let sec: f64 = rest.trim().parse().ok()?;
    (min >= 0.0 && (0.0..60.0).contains(&sec)).then_some(min * 60.0 + sec)
}

/// A whole-line LRC label like `[ar:Artist]`, which some servers pass on as a lyric line.
fn is_label(line: &str) -> bool {
    const KEYS: [&str; 13] = ["ti", "ar", "al", "au", "lr", "by", "offset", "re", "tool", "ve", "length", "la", "id"];
    line.trim()
        .trim_start_matches('\u{feff}')
        .strip_prefix('[')
        .and_then(|l| l.strip_suffix(']'))
        .and_then(|l| l.split_once(':'))
        .is_some_and(|(key, _)| KEYS.iter().any(|k| key.trim().eq_ignore_ascii_case(k)))
}

fn sidecar(path: &Path) -> Option<String> {
    let lrc = path.with_extension("lrc");
    let raw = std::fs::read(lrc).ok()?;
    Some(String::from_utf8_lossy(&raw).into_owned())
}

/// Lyrics from the file and the folder only; no network.
pub fn local(track: &Track) -> Option<Lyrics> {
    let path = Path::new(&track.path);
    if let Some(l) = crate::meta::embedded_lyrics(path).and_then(|t| Lyrics::from_text("embedded", &t)) {
        return Some(l);
    }
    sidecar(path).and_then(|t| Lyrics::from_text("file", &t))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LrclibRecord {
    #[serde(default)]
    instrumental: bool,
    plain_lyrics: Option<String>,
    synced_lyrics: Option<String>,
    duration: Option<f64>,
}

fn from_record(r: &LrclibRecord) -> Lyrics {
    if r.instrumental {
        return Lyrics { source: "lrclib", synced: false, instrumental: true, lines: Vec::new() };
    }
    r.synced_lyrics
        .as_deref()
        .and_then(|t| Lyrics::from_text("lrclib", t))
        .or_else(|| r.plain_lyrics.as_deref().and_then(|t| Lyrics::from_text("lrclib", t)))
        .unwrap_or_else(Lyrics::none)
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(8))
        .user_agent(concat!("Honeycomb/", env!("CARGO_PKG_VERSION"), " (desktop music player)"))
        .build()
}

/// Look a track up on LRCLIB: an exact match first, then a search filtered by length.
fn fetch_lrclib(track: &Track) -> Result<Option<LrclibRecord>> {
    if track.title.is_empty() || track.artist.is_empty() {
        return Ok(None);
    }
    let agent = agent();
    let exact = agent
        .get(&format!("{LRCLIB}/get"))
        .query("track_name", &track.title)
        .query("artist_name", &track.artist)
        .query("album_name", &track.album)
        .query("duration", &format!("{}", track.duration.round() as i64))
        .call();
    match exact {
        Ok(r) => return Ok(Some(crate::net::read_json(r, crate::net::LRCLIB_MAX)?)),
        Err(ureq::Error::Status(404, _)) => {}
        Err(e) => return Err(e.into()),
    }
    let found: Vec<LrclibRecord> = crate::net::read_json(
        agent
            .get(&format!("{LRCLIB}/search"))
            .query("track_name", &track.title)
            .query("artist_name", &track.artist)
            .call()?,
        crate::net::LRCLIB_MAX,
    )?;
    Ok(found
        .into_iter()
        .filter(|r| r.duration.is_none_or(|d| (d - track.duration).abs() <= 5.0))
        .find(|r| r.instrumental || r.synced_lyrics.is_some() || r.plain_lyrics.is_some()))
}

/// Cached LRCLIB answer: Some(None) means "asked recently, not found".
fn cached(conn: &Connection, track_id: i64) -> Result<Option<Option<Lyrics>>> {
    let row: Option<(Option<String>, bool, i64)> = conn
        .query_row(
            "SELECT body, instrumental, fetched FROM lyrics WHERE track_id = ?1",
            [track_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    Ok(match row {
        None => None,
        Some((_, true, _)) => Some(Some(Lyrics { source: "lrclib", synced: false, instrumental: true, lines: Vec::new() })),
        Some((Some(body), false, _)) => Some(Lyrics::from_text("lrclib", &body)),
        Some((None, false, fetched)) if now_secs() - fetched < RETRY_MISSING_SECS => Some(None),
        Some((None, false, _)) => None,
    })
}

fn store(conn: &Connection, track_id: i64, record: Option<&LrclibRecord>) -> Result<()> {
    let body = record.and_then(|r| r.synced_lyrics.clone().or_else(|| r.plain_lyrics.clone()));
    let instrumental = record.is_some_and(|r| r.instrumental);
    conn.execute(
        "INSERT INTO lyrics (track_id, body, instrumental, fetched) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(track_id) DO UPDATE SET body = excluded.body,
            instrumental = excluded.instrumental, fetched = excluded.fetched",
        params![track_id, body, instrumental, now_secs()],
    )?;
    Ok(())
}

fn from_server(raw: crate::subsonic::SongLyrics) -> Option<Lyrics> {
    match raw {
        crate::subsonic::SongLyrics::Text(text) => Lyrics::from_text("server", &text),
        crate::subsonic::SongLyrics::Structured { synced, offset, mut lines } => {
            lines.retain(|l| !is_label(&l.value));
            if synced {
                if lines.iter().all(|l| l.start.is_some()) {
                    lines.sort_by(|a, b| a.start.unwrap().total_cmp(&b.start.unwrap()));
                }
                let lines: Vec<Line> = lines
                    .into_iter()
                    .map(|l| Line {
                        time: l.start.map(|ms| ((ms - offset) / 1000.0).max(0.0)),
                        text: l.value.trim().to_string(),
                    })
                    .collect();
                if lines.is_empty() {
                    return None;
                }
                let synced = lines.iter().any(|l| l.time.is_some());
                Some(Lyrics { source: "server", synced, instrumental: false, lines })
            } else {
                let lines = plain_lines(lines.into_iter().map(|l| l.value.trim().to_string()));
                if lines.is_empty() {
                    return None;
                }
                Some(Lyrics { source: "server", synced: false, instrumental: false, lines })
            }
        }
    }
}

fn fetch_server(conn: &Connection, track: &Track) -> Result<Option<Lyrics>> {
    let Some((client, rid)) = crate::mirror::track_client(conn, track.id)? else {
        return Ok(None);
    };
    Ok(client.lyrics(&rid, &track.artist, &track.title)?.and_then(from_server))
}

/// Find lyrics for a track. `online` allows asking LRCLIB.
pub fn get(conn: &Connection, track: &Track, online: bool) -> Lyrics {
    if crate::mirror::is_remote(&track.path) {
        if let Some(l) = crate::mirror::local_file(conn, track)
            .and_then(|p| crate::meta::embedded_lyrics(&p))
            .and_then(|t| Lyrics::from_text("embedded", &t))
        {
            return l;
        }
        match fetch_server(conn, track) {
            Ok(Some(l)) => return l,
            Ok(None) => {}
            Err(e) => eprintln!("server lyrics lookup failed: {e:#}"),
        }
    } else if let Some(l) = local(track) {
        return l;
    }
    if !online {
        return Lyrics::none();
    }
    match cached(conn, track.id) {
        Ok(Some(hit)) => return hit.unwrap_or_else(Lyrics::none),
        Ok(None) => {}
        Err(e) => eprintln!("lyrics cache: {e:#}"),
    }
    match fetch_lrclib(track) {
        Ok(record) => {
            if let Err(e) = store(conn, track.id, record.as_ref()) {
                eprintln!("lyrics cache: {e:#}");
            }
            record.as_ref().map(from_record).unwrap_or_else(Lyrics::none)
        }
        // Offline or LRCLIB down: don't cache, try again next time.
        Err(e) => {
            eprintln!("lyrics lookup failed: {e:#}");
            Lyrics::none()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    #[test]
    fn parses_synced_lrc() {
        let l = parse("[ar:Someone]\n[offset:500]\n[00:12.50]First\n[00:05.00][01:00.00]Chorus\n[00:20:25] Third \n");
        let got: Vec<(f64, &str)> = l.iter().map(|x| (x.time.unwrap(), x.text.as_str())).collect();
        assert_eq!(got, [(4.5, "Chorus"), (12.0, "First"), (19.75, "Third"), (59.5, "Chorus")]);
    }

    #[test]
    fn parses_plain_text() {
        let l = parse("\n\nLine one\nLine two\n\n\n\nVerse two\n\n");
        let got: Vec<&str> = l.iter().map(|x| x.text.as_str()).collect();
        assert_eq!(got, ["Line one", "Line two", "", "Verse two"]);
        assert!(l.iter().all(|x| x.time.is_none()));
    }

    #[test]
    fn sidecar_lrc_is_used() {
        let dir = std::env::temp_dir().join(format!("hc-lyrics-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let audio = dir.join("song.flac");
        std::fs::write(&audio, b"not really audio").unwrap();
        std::fs::write(dir.join("song.lrc"), "[00:01.00]Hello").unwrap();
        let t = Track { path: audio.to_string_lossy().into_owned(), ..Default::default() };
        let l = local(&t).unwrap();
        assert_eq!((l.source, l.synced, l.lines.len()), ("file", true, 1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn caches_lrclib_answers() {
        let conn = Connection::open_in_memory().unwrap();
        db::migrate(&conn).unwrap();
        let t = Track { path: "/x.mp3".into(), title: "A".into(), artist: "B".into(), date_added: 0, ..Default::default() };
        let id = db::upsert_track(&conn, &t).unwrap();
        assert_eq!(cached(&conn, id).unwrap(), None);
        // Not found is remembered for a while.
        store(&conn, id, None).unwrap();
        assert_eq!(cached(&conn, id).unwrap(), Some(None));
        // A found record is served from the cache.
        let rec: LrclibRecord = serde_json::from_str(
            r#"{"instrumental":false,"plainLyrics":"la la","syncedLyrics":"[00:02.00]la la","duration":180}"#,
        )
        .unwrap();
        assert!(from_record(&rec).synced);
        store(&conn, id, Some(&rec)).unwrap();
        let hit = cached(&conn, id).unwrap().unwrap().unwrap();
        assert_eq!((hit.source, hit.synced, hit.lines[0].time), ("lrclib", true, Some(2.0)));
    }

    fn remote_track(url: &str, extensions: &str) -> (Connection, Track) {
        use std::sync::atomic::{AtomicI64, Ordering};
        // Avoid source 1, which mirror's tests cache in the process-wide client map.
        static NEXT_SOURCE: AtomicI64 = AtomicI64::new(10_000);
        let source = NEXT_SOURCE.fetch_add(1, Ordering::Relaxed);
        let conn = Connection::open_in_memory().unwrap();
        db::migrate(&conn).unwrap();
        crate::mirror::migrate(&conn).unwrap();
        conn.execute(
            "INSERT INTO sources (id, name, url, username, extensions) VALUES (?1, 'Test', ?2, 'u', ?3)",
            params![source, url, extensions],
        )
        .unwrap();
        crate::secrets::set(&conn, &format!("secret.server.{source}.password"), "pw").unwrap();
        let t = Track {
            path: crate::mirror::path_for(source, "s1"),
            title: "Song".into(),
            artist: "Ann".into(),
            duration: 180.0,
            ..Default::default()
        };
        let id = db::upsert_track(&conn, &t).unwrap();
        conn.execute(
            "INSERT INTO remote_tracks (track_id, source_id, remote_id) VALUES (?1, ?2, 's1')",
            params![id, source],
        )
        .unwrap();
        let track = db::track_by_id(&conn, id).unwrap().unwrap();
        (conn, track)
    }

    #[test]
    fn server_synced_lyrics_apply_offset_even_when_online_is_off() {
        use crate::subsonic::tests::{fake, ok};
        use std::sync::Arc;
        let (url, _) = fake(Arc::new(|_, _| {
            (
                200,
                ok(r#""lyricsList":{"structuredLyrics":[{"lang":"eng","synced":true,"offset":500,"line":[{"start":12500,"value":"First"},{"start":200,"value":"Early"},{"start":5000,"value":" Middle "}]}]}"#),
            )
        }));
        let (conn, track) = remote_track(&url, "songLyrics");
        let l = get(&conn, &track, false);
        assert_eq!((l.source, l.synced, l.instrumental), ("server", true, false));
        let got: Vec<(f64, &str)> = l.lines.iter().map(|x| (x.time.unwrap(), x.text.as_str())).collect();
        assert_eq!(got, [(0.0, "Early"), (4.5, "Middle"), (12.0, "First")]);
        assert_eq!(cached(&conn, track.id).unwrap(), None);
    }

    #[test]
    fn server_lyrics_leave_out_lrc_labels() {
        use crate::subsonic::{LyricLine, SongLyrics};
        let song = |synced, lines: &[(Option<f64>, &str)]| {
            let lines = lines.iter().map(|&(start, v)| LyricLine { start, value: v.into() }).collect();
            from_server(SongLyrics::Structured { synced, offset: 0.0, lines })
        };
        let texts = |l: Lyrics| l.lines.into_iter().map(|x| x.text).collect::<Vec<_>>();

        let plain = [
            (None, "[ti:Song]"),
            (None, "[ar:Ann; Bo]"),
            (None, " [By: Someone] "),
            (None, ""),
            (None, "[Chorus]"),
            (None, "[Verse 1: Ann]"),
            (None, "La la"),
            (None, "[by:me] sung line"),
        ];
        assert_eq!(texts(song(false, &plain).unwrap()), ["[Chorus]", "[Verse 1: Ann]", "La la", "[by:me] sung line"]);

        let timed = song(true, &[(None, "[ti:Song]"), (Some(0.0), "[ar:Ann]"), (Some(2000.0), "La la")]).unwrap();
        assert!(timed.synced);
        assert_eq!((timed.lines[0].time, timed.lines.len()), (Some(2.0), 1));

        assert_eq!(song(false, &[(None, "[ti:Song]"), (None, "[ar:Ann]")]), None);
    }

    #[test]
    fn server_unsynced_lyrics_keep_stanza_breaks() {
        use crate::subsonic::tests::{fake, ok};
        use std::sync::Arc;
        let (url, _) = fake(Arc::new(|_, _| {
            (
                200,
                ok(r#""lyricsList":{"structuredLyrics":[{"lang":"eng","synced":false,"line":[{"value":""},{"value":"  "},{"value":"Line one"},{"value":"Line two"},{"value":""},{"value":"   "},{"value":"Verse two"},{"value":""}]}]}"#),
            )
        }));
        let (conn, track) = remote_track(&url, "songLyrics");
        let l = get(&conn, &track, false);
        assert_eq!((l.source, l.synced), ("server", false));
        let got: Vec<&str> = l.lines.iter().map(|x| x.text.as_str()).collect();
        assert_eq!(got, ["Line one", "Line two", "", "Verse two"]);
        assert!(l.lines.iter().all(|x| x.time.is_none()));
    }

    #[test]
    fn server_prefers_synced_entry_when_second() {
        use crate::subsonic::tests::{fake, ok};
        use std::sync::Arc;
        let (url, _) = fake(Arc::new(|_, _| {
            (
                200,
                ok(r#""lyricsList":{"structuredLyrics":[{"lang":"eng","synced":false,"line":[{"value":"Plain"}]},{"lang":"eng","synced":true},{"lang":"eng","synced":true,"offset":-250,"line":[{"start":1000,"value":"Timed"}]}]}"#),
            )
        }));
        let (conn, track) = remote_track(&url, "songLyrics");
        let l = get(&conn, &track, false);
        assert_eq!((l.source, l.synced), ("server", true));
        assert_eq!(l.lines, [Line { time: Some(1.25), text: "Timed".into() }]);
    }

    #[test]
    fn server_empty_and_legacy_lyrics() {
        use crate::subsonic::tests::{fake, ok};
        use std::sync::Arc;
        let (empty_url, _) = fake(Arc::new(|_, _| (200, ok(r#""lyricsList":{}"#))));
        let (conn, track) = remote_track(&empty_url, "songLyrics");
        assert_eq!(get(&conn, &track, false), Lyrics::none());

        let (legacy_url, log) = fake(Arc::new(|_, _| {
            (200, ok(r#""lyrics":{"artist":"Ann","title":"Song","value":"[offset:500]\n[00:10.00]Old way"}"#))
        }));
        let (conn, track) = remote_track(&legacy_url, "");
        let l = get(&conn, &track, false);
        assert_eq!((l.source, l.synced), ("server", true));
        assert_eq!(l.lines, [Line { time: Some(9.5), text: "Old way".into() }]);
        let log = log.lock().unwrap();
        assert_eq!(log[0].0, "getLyrics");
        assert_eq!((log[0].1["artist"][0].as_str(), log[0].1["title"][0].as_str()), ("Ann", "Song"));

        let (plain_url, _) = fake(Arc::new(|_, _| (200, ok(r#""lyrics":{"value":"\nA\n\n\nB\n"}"#))));
        let (conn, track) = remote_track(&plain_url, "");
        let l = get(&conn, &track, false);
        assert_eq!((l.source, l.synced), ("server", false));
        let got: Vec<&str> = l.lines.iter().map(|x| x.text.as_str()).collect();
        assert_eq!(got, ["A", "", "B"]);
    }

    #[test]
    fn server_wins_over_cached_lrclib_and_failure_falls_through() {
        use crate::subsonic::tests::{fake, ok};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        let fail = Arc::new(AtomicBool::new(false));
        let fail2 = fail.clone();
        let (url, _) = fake(Arc::new(move |_, _| {
            if fail2.load(Ordering::SeqCst) {
                return (500, String::new());
            }
            (200, ok(r#""lyricsList":{"structuredLyrics":[{"lang":"eng","synced":true,"line":[{"start":1000,"value":"From server"}]}]}"#))
        }));
        let (conn, track) = remote_track(&url, "songLyrics");
        let rec: LrclibRecord =
            serde_json::from_str(r#"{"instrumental":false,"plainLyrics":"From LRCLIB","duration":180}"#).unwrap();
        store(&conn, track.id, Some(&rec)).unwrap();

        let l = get(&conn, &track, true);
        assert_eq!((l.source, l.synced, l.lines[0].text.as_str()), ("server", true, "From server"));
        assert_eq!(cached(&conn, track.id).unwrap().unwrap().unwrap().lines[0].text, "From LRCLIB");

        fail.store(true, Ordering::SeqCst);
        let l = get(&conn, &track, true);
        assert_eq!((l.source, l.synced, l.lines[0].text.as_str()), ("lrclib", false, "From LRCLIB"));
        assert_eq!(get(&conn, &track, false), Lyrics::none());
    }

    /// Needs network: cargo test --lib lrclib_live -- --ignored --nocapture
    #[test]
    #[ignore]
    fn lrclib_live() {
        let t = Track {
            title: "Smells Like Teen Spirit".into(),
            artist: "Nirvana".into(),
            album: "Nevermind".into(),
            duration: 301.0,
            ..Default::default()
        };
        let r = fetch_lrclib(&t).unwrap().expect("LRCLIB should know this one");
        let l = from_record(&r);
        println!("{} lines, synced: {}", l.lines.len(), l.synced);
        assert!(!l.lines.is_empty());
    }
}
