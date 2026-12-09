//! Listening stats and shared play/skip SQL predicates over `listens`.

use anyhow::{Result, bail};
use rusqlite::{Connection, OptionalExtension};
use serde::Serialize;

use crate::models::now_secs;

/// A `listens` row that counts as a play (matches `player::listen_threshold`
/// for tracks over 30 s, and heard-to-end with a 50 % floor for shorter ones).
/// Columns are qualified with `listens.` so callers joining `tracks` never hit
/// an ambiguous `duration` column.
macro_rules! is_play_sql {
    () => {
        "(listens.reason = 'finished' \
          OR (listens.duration > 30.0 AND listens.heard >= MIN(listens.duration * 0.5, 240.0)) \
          OR (listens.duration > 0.0 AND listens.duration <= 30.0 \
              AND listens.heard >= MAX(listens.duration - 1.0, listens.duration * 0.5)))"
    };
}

macro_rules! is_skip_sql {
    () => {
        concat!(
            "(listens.reason IN ('next', 'previous', 'jump', 'replaced', 'removed') AND NOT ",
            is_play_sql!(),
            ")"
        )
    };
}

macro_rules! is_early_skip_sql {
    () => {
        concat!("(", is_skip_sql!(), " AND listens.heard < 30.0)")
    };
}

pub(crate) const IS_PLAY: &str = is_play_sql!();
pub(crate) const IS_SKIP: &str = is_skip_sql!();
pub(crate) const IS_EARLY_SKIP: &str = is_early_skip_sql!();
pub(crate) const SKIP_COUNT_SQL: &str = concat!("(SELECT COUNT(*) FROM listens WHERE listens.track_id = tracks.id AND ", is_skip_sql!(), ")");
pub(crate) const EARLY_SKIP_COUNT_SQL: &str =
    concat!("(SELECT COUNT(*) FROM listens WHERE listens.track_id = tracks.id AND ", is_early_skip_sql!(), ")");

const TOP_N: i64 = 10;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RankedArtist {
    pub artist: String,
    pub plays: u64,
    pub seconds: f64,
    pub art_track_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RankedAlbum {
    pub album: String,
    pub artist: String,
    pub plays: u64,
    pub seconds: f64,
    pub art_track_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RankedTrack {
    pub track_id: i64,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub plays: u64,
    pub skips: u64,
    pub seconds: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListeningStats {
    pub logging_enabled: bool,
    pub total_recorded: u64,
    pub range: String,
    pub total_seconds: f64,
    pub plays: u64,
    pub skips: u64,
    pub early_skips: u64,
    pub skip_rate: f64,
    pub unique_tracks: u64,
    pub top_artists: Vec<RankedArtist>,
    pub top_albums: Vec<RankedAlbum>,
    pub top_tracks: Vec<RankedTrack>,
    pub most_skipped: Vec<RankedTrack>,
}

fn since_for(range: &str, now: i64) -> Result<i64> {
    Ok(match range {
        "week" => now - 7 * 86400,
        "month" => now - 30 * 86400,
        "year" => now - 365 * 86400,
        "all" => 0,
        _ => bail!("unknown range {range}"),
    })
}

pub fn compute(conn: &Connection, range: &str) -> Result<ListeningStats> {
    compute_at(conn, range, now_secs())
}

fn compute_at(conn: &Connection, range: &str, now: i64) -> Result<ListeningStats> {
    let since = since_for(range, now)?;
    let logging_enabled = conn
        .query_row("SELECT value FROM settings WHERE key = 'listenLog'", [], |r| r.get::<_, String>(0))
        .optional()?
        .as_deref()
        == Some("on");
    let total_recorded: i64 = conn.query_row("SELECT COUNT(*) FROM listens", [], |r| r.get(0))?;

    let summary_sql = format!(
        "SELECT COALESCE(SUM(listens.heard), 0.0),
                COALESCE(SUM(CASE WHEN {IS_PLAY} THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN {IS_SKIP} THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN {IS_EARLY_SKIP} THEN 1 ELSE 0 END), 0),
                COUNT(DISTINCT CASE WHEN {IS_PLAY} THEN listens.track_id END)
         FROM listens
         JOIN tracks t ON t.id = listens.track_id
         WHERE listens.started_at >= ?1"
    );
    let (total_seconds, plays, skips, early_skips, unique_tracks): (f64, i64, i64, i64, i64) =
        conn.query_row(&summary_sql, [since], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))?;

    let (plays, skips, early_skips, unique_tracks) = (
        plays.max(0) as u64,
        skips.max(0) as u64,
        early_skips.max(0) as u64,
        unique_tracks.max(0) as u64,
    );
    let skip_rate = if plays + skips > 0 { skips as f64 / (plays + skips) as f64 } else { 0.0 };

    let artists_sql = format!(
        "SELECT CASE WHEN t.album_artist <> '' THEN t.album_artist ELSE t.artist END AS artist_name,
                SUM(CASE WHEN {IS_PLAY} THEN 1 ELSE 0 END) AS plays,
                COALESCE(SUM(listens.heard), 0.0) AS seconds,
                MAX(CASE WHEN t.has_art = 1 THEN t.id END) AS art_id
         FROM listens
         JOIN tracks t ON t.id = listens.track_id
         WHERE listens.started_at >= ?1
         GROUP BY artist_name
         HAVING artist_name <> '' AND plays > 0
         ORDER BY plays DESC, seconds DESC
         LIMIT {TOP_N}"
    );
    let mut stmt = conn.prepare(&artists_sql)?;
    let top_artists: Vec<RankedArtist> = stmt
        .query_map([since], |r| {
            Ok(RankedArtist {
                artist: r.get(0)?,
                plays: r.get::<_, i64>(1)?.max(0) as u64,
                seconds: r.get(2)?,
                art_track_id: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;

    let albums_sql = format!(
        "SELECT t.album,
                CASE WHEN t.album_artist <> '' THEN t.album_artist ELSE t.artist END AS artist_name,
                SUM(CASE WHEN {IS_PLAY} THEN 1 ELSE 0 END) AS plays,
                COALESCE(SUM(listens.heard), 0.0) AS seconds,
                MAX(CASE WHEN t.has_art = 1 THEN t.id END) AS art_id
         FROM listens
         JOIN tracks t ON t.id = listens.track_id
         WHERE listens.started_at >= ?1 AND t.album <> ''
         GROUP BY t.album, artist_name
         HAVING plays > 0
         ORDER BY plays DESC, seconds DESC
         LIMIT {TOP_N}"
    );
    let mut stmt = conn.prepare(&albums_sql)?;
    let top_albums: Vec<RankedAlbum> = stmt
        .query_map([since], |r| {
            Ok(RankedAlbum {
                album: r.get(0)?,
                artist: r.get(1)?,
                plays: r.get::<_, i64>(2)?.max(0) as u64,
                seconds: r.get(3)?,
                art_track_id: r.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;

    let tracks_query = |having: &str, order: &str| -> Result<Vec<RankedTrack>> {
        let sql = format!(
            "SELECT t.id, t.title, t.artist, t.album,
                    SUM(CASE WHEN {IS_PLAY} THEN 1 ELSE 0 END) AS plays,
                    SUM(CASE WHEN {IS_SKIP} THEN 1 ELSE 0 END) AS skips,
                    COALESCE(SUM(listens.heard), 0.0) AS seconds
             FROM listens
             JOIN tracks t ON t.id = listens.track_id
             WHERE listens.started_at >= ?1
             GROUP BY t.id
             HAVING {having}
             ORDER BY {order}
             LIMIT {TOP_N}"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([since], |r| {
            Ok(RankedTrack {
                track_id: r.get(0)?,
                title: r.get(1)?,
                artist: r.get(2)?,
                album: r.get(3)?,
                plays: r.get::<_, i64>(4)?.max(0) as u64,
                skips: r.get::<_, i64>(5)?.max(0) as u64,
                seconds: r.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    };

    let top_tracks = tracks_query("plays > 0", "plays DESC, seconds DESC")?;
    let most_skipped = tracks_query("skips > 0", "skips DESC, plays ASC")?;

    Ok(ListeningStats {
        logging_enabled,
        total_recorded: total_recorded.max(0) as u64,
        range: range.to_string(),
        total_seconds,
        plays,
        skips,
        early_skips,
        skip_rate,
        unique_tracks,
        top_artists,
        top_albums,
        top_tracks,
        most_skipped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use crate::models::Track;

    fn setup() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        db::migrate(&conn).unwrap();
        conn
    }

    fn add_track(conn: &Connection, path: &str, title: &str, artist: &str, album_artist: &str, album: &str, has_art: bool) -> i64 {
        let t = Track {
            path: path.into(),
            title: title.into(),
            artist: artist.into(),
            album_artist: album_artist.into(),
            album: album.into(),
            duration: 200.0,
            has_art,
            date_added: 1000,
            ..Default::default()
        };
        db::upsert_track(conn, &t).unwrap()
    }

    fn log(conn: &Connection, id: &str, track_id: i64, started_at: i64, duration: f64, heard: f64, reason: &str) {
        conn.execute(
            "INSERT INTO listens (id, track_id, started_at, ended_at, position, duration, heard, reason)
             VALUES (?1, ?2, ?3, ?3, ?5, ?4, ?5, ?6)",
            rusqlite::params![id, track_id, started_at, duration, heard, reason],
        )
        .unwrap();
    }

    #[test]
    fn empty_window_and_invalid_range() {
        let conn = setup();
        assert!(compute_at(&conn, "decade", 10_000_000).is_err());
        let s = compute_at(&conn, "month", 10_000_000).unwrap();
        assert!(!s.logging_enabled);
        assert_eq!((s.total_recorded, s.plays, s.skips, s.early_skips, s.unique_tracks), (0, 0, 0, 0, 0));
        assert_eq!((s.total_seconds, s.skip_rate), (0.0, 0.0));
        assert!(s.top_artists.is_empty() && s.top_albums.is_empty() && s.top_tracks.is_empty() && s.most_skipped.is_empty());
    }

    #[test]
    fn classifies_plays_skips_early_skips_and_windows() {
        let conn = setup();
        db::set_setting(&conn, "listenLog", "on").unwrap();
        let now = 2_000_000_000i64;
        let t1 = add_track(&conn, "/a.flac", "Hit", "Feat Artist", "Main Band", "Debut", false);
        let t2 = add_track(&conn, "/b.flac", "Hit 2", "Main Band", "", "Debut", true);
        let t3 = add_track(&conn, "/c.flac", "Skipper", "Other", "", "Skip Album", false);
        let t4 = add_track(&conn, "/d.flac", "Short", "Shorty", "", "EP", false);

        // Finished play (within week).
        log(&conn, "l1", t1, now - 100, 200.0, 200.0, "finished");
        // 40s track skipped at 25s (>= 50% threshold): counts as play, NOT skip or early skip!
        log(&conn, "l2", t2, now - 200, 40.0, 25.0, "next");
        // 200s track skipped at 10s: skip + early skip.
        log(&conn, "l3", t3, now - 300, 200.0, 10.0, "next");
        // 200s track skipped at 50s (< 100s threshold, >= 30s): skip, NOT early skip.
        log(&conn, "l4", t3, now - 400, 200.0, 50.0, "jump");
        // Stopped at 5s: neither play nor skip.
        log(&conn, "l5", t3, now - 500, 200.0, 5.0, "stopped");
        // 0.5s track skipped at 0s: skip + early skip (not falsely counted as play).
        log(&conn, "l6", t4, now - 600, 0.5, 0.0, "next");
        // Old play from 60 days ago (only in year/all, not week/month).
        log(&conn, "l7", t1, now - 60 * 86400, 200.0, 200.0, "finished");

        let week = compute_at(&conn, "week", now).unwrap();
        assert!(week.logging_enabled);
        assert_eq!(week.total_recorded, 7);
        assert_eq!((week.plays, week.skips, week.early_skips, week.unique_tracks), (2, 3, 2, 2));
        assert!(week.early_skips <= week.skips);
        assert!((week.skip_rate - 0.6).abs() < 1e-6);
        assert_eq!(week.top_artists.len(), 1, "skipped-only artists excluded via HAVING plays > 0");
        assert_eq!(week.top_artists[0].artist, "Main Band");
        assert_eq!(week.top_artists[0].plays, 2);
        assert_eq!(week.top_artists[0].art_track_id, Some(t2), "picks track with has_art = 1");
        assert_eq!(week.top_albums[0].album, "Debut");
        assert_eq!(week.top_albums[0].art_track_id, Some(t2));
        assert_eq!(week.most_skipped[0].track_id, t3);
        assert_eq!(week.most_skipped[0].skips, 2);

        let all = compute_at(&conn, "all", now).unwrap();
        assert_eq!(all.plays, 3);
        assert_eq!(all.top_artists[0].plays, 3);
    }
}
