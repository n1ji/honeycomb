//! Smart (rule-based) playlist evaluation. Rules are compiled to a
//! parameterised SQL query; field names are whitelisted.

use anyhow::{Result, bail};
use rusqlite::{Connection, types::Value};

use crate::models::{SmartRule, SmartRules, now_secs};
use crate::stats::{EARLY_SKIP_COUNT_SQL, IS_EARLY_SKIP, IS_SKIP, SKIP_COUNT_SQL};

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Text,
    Num,
    Date,
}

fn column(field: &str) -> Option<(&'static str, Kind)> {
    Some(match field {
        "title" => ("title", Kind::Text),
        "artist" => ("artist", Kind::Text),
        "albumArtist" => ("album_artist", Kind::Text),
        "album" => ("album", Kind::Text),
        "genre" => ("genre", Kind::Text),
        "composer" => ("composer", Kind::Text),
        "comment" => ("comment", Kind::Text),
        "format" => ("format", Kind::Text),
        "path" => ("path", Kind::Text),
        "year" => ("year", Kind::Num),
        "trackNo" => ("track_no", Kind::Num),
        "discNo" => ("disc_no", Kind::Num),
        "duration" => ("duration", Kind::Num),
        "rating" => ("rating", Kind::Num),
        "loved" => ("loved", Kind::Num),
        "playCount" => ("play_count", Kind::Num),
        "skipCount" => (SKIP_COUNT_SQL, Kind::Num),
        "earlySkipCount" => (EARLY_SKIP_COUNT_SQL, Kind::Num),
        "bitrate" => ("bitrate", Kind::Num),
        "bitDepth" => ("bit_depth", Kind::Num),
        "bpm" => ("(SELECT bpm FROM analysis WHERE track_id = tracks.id)", Kind::Num),
        "grit" => ("(SELECT grit FROM analysis WHERE track_id = tracks.id)", Kind::Num),
        "punch" => ("(SELECT punch FROM analysis WHERE track_id = tracks.id)", Kind::Num),
        "density" => ("(SELECT density FROM analysis WHERE track_id = tracks.id)", Kind::Num),
        "dateAdded" => ("date_added", Kind::Date),
        "lastPlayed" => ("last_played", Kind::Date),
        _ => return None,
    })
}

fn compile_rule(rule: &SmartRule, params: &mut Vec<Value>) -> Result<String> {
    let Some((col, kind)) = column(&rule.field) else {
        bail!("unknown field {}", rule.field);
    };
    let v = rule.value.trim();
    let sql = match (kind, rule.op.as_str()) {
        (Kind::Text, "contains") => {
            params.push(Value::Text(v.to_lowercase()));
            format!("instr(lower({col}), ?) > 0")
        }
        (Kind::Text, "notContains") => {
            params.push(Value::Text(v.to_lowercase()));
            format!("instr(lower({col}), ?) = 0")
        }
        (Kind::Text, "is") => {
            params.push(Value::Text(v.into()));
            format!("{col} = ? COLLATE NOCASE")
        }
        (Kind::Text, "isNot") => {
            params.push(Value::Text(v.into()));
            format!("{col} <> ? COLLATE NOCASE")
        }
        (Kind::Text, "startsWith") => {
            params.push(Value::Text(v.to_lowercase()));
            format!("instr(lower({col}), ?) = 1")
        }
        (Kind::Num, op) => {
            let mut n: f64 = v.parse().unwrap_or(0.0);
            // Rules are written in stars (3.5); the column holds half-stars (7).
            if col == "rating" {
                n *= 2.0;
            }
            // Fast path for 100k tracks: aggregate `listens` once instead of
            // running a correlated subquery per track.
            if op == "gt" && n >= 0.0 && matches!(rule.field.as_str(), "skipCount" | "earlySkipCount") {
                let pred = if rule.field == "earlySkipCount" { IS_EARLY_SKIP } else { IS_SKIP };
                params.push(Value::Real(n));
                format!("tracks.id IN (SELECT listens.track_id FROM listens WHERE {pred} GROUP BY listens.track_id HAVING COUNT(*) > ?)")
            } else {
                params.push(Value::Real(n));
                let cmp = match op {
                    "is" => "=",
                    "isNot" => "<>",
                    "gt" => ">",
                    "lt" => "<",
                    _ => bail!("bad operator {op} for {}", rule.field),
                };
                format!("IFNULL({col}, 0) {cmp} ?")
            }
        }
        (Kind::Date, op) => {
            let amount: f64 = v.parse().unwrap_or(0.0);
            let secs = match op {
                "inLast" | "notInLast" => amount * 86400.0,
                "inLastMonths" | "notInLastMonths" => amount * 30.0 * 86400.0,
                _ => bail!("bad operator {op} for {}", rule.field),
            };
            let since = now_secs().saturating_sub(secs as i64);
            params.push(Value::Integer(since));
            match op {
                "inLast" | "inLastMonths" => format!("({col} IS NOT NULL AND {col} >= ?)"),
                "notInLast" | "notInLastMonths" => format!("({col} IS NULL OR {col} < ?)"),
                _ => unreachable!(),
            }
        }
        (_, op) => bail!("bad operator {op} for {}", rule.field),
    };
    Ok(sql)
}

pub fn evaluate(conn: &Connection, rules: &SmartRules) -> Result<Vec<i64>> {
    let mut params = Vec::new();
    let mut clauses = Vec::new();
    for r in &rules.rules {
        clauses.push(compile_rule(r, &mut params)?);
    }
    let joiner = if rules.r#match == "any" { " OR " } else { " AND " };
    let where_sql = if clauses.is_empty() { "1".to_string() } else { clauses.join(joiner) };

    let order = match rules.sort_by.as_deref() {
        Some("random") => "RANDOM()".to_string(),
        Some(f) => match column(f) {
            Some((col, _)) => format!("{col} {}", if rules.sort_desc { "DESC" } else { "ASC" }),
            None => "artist, album, disc_no, track_no".into(),
        },
        None => "artist, album, disc_no, track_no".into(),
    };
    let limit = rules.limit.map(|l| format!(" LIMIT {l}")).unwrap_or_default();

    // Inbox tracks haven't been added to the library yet.
    let sql = format!("SELECT id FROM tracks WHERE inbox = 0 AND ({where_sql}) ORDER BY {order}{limit}");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(params), |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;
    use crate::models::Track;

    fn lib() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        db::migrate(&conn).unwrap();
        let add = |path: &str, artist: &str, genre: &str, year: u32, rating: u8| {
            let t = Track {
                path: path.into(),
                title: path.into(),
                artist: artist.into(),
                genre: genre.into(),
                year: Some(year),
                date_added: now_secs(),
                ..Default::default()
            };
            let id = db::upsert_track(&conn, &t).unwrap();
            conn.execute("UPDATE tracks SET rating = ?2 WHERE id = ?1", rusqlite::params![id, rating * 2])
                .unwrap();
        };
        add("a", "Alpha Bees", "Electronic", 2021, 5);
        add("b", "Alpha Bees", "Electronic", 2015, 2);
        add("c", "Comb Theory", "Jazz", 2019, 4);
        add("d", "Drone Unit", "Rock", 2023, 0);
        conn
    }

    fn rules(m: &str, rules: &[(&str, &str, &str)]) -> SmartRules {
        SmartRules {
            r#match: m.into(),
            rules: rules
                .iter()
                .map(|(f, o, v)| SmartRule { field: (*f).into(), op: (*o).into(), value: (*v).into() })
                .collect(),
            limit: None,
            sort_by: Some("title".into()),
            sort_desc: false,
        }
    }

    fn titles(conn: &Connection, r: &SmartRules) -> Vec<String> {
        evaluate(conn, r)
            .unwrap()
            .into_iter()
            .map(|id| db::track_by_id(conn, id).unwrap().unwrap().title)
            .collect()
    }

    #[test]
    fn match_all_and_any() {
        let conn = lib();
        let all = rules("all", &[("artist", "contains", "alpha"), ("rating", "gt", "3")]);
        assert_eq!(titles(&conn, &all), ["a"]);
        let any = rules("any", &[("genre", "is", "jazz"), ("year", "gt", "2022")]);
        assert_eq!(titles(&conn, &any), ["c", "d"]);
    }

    #[test]
    fn inbox_tracks_are_left_out() {
        let conn = lib();
        conn.execute("UPDATE tracks SET inbox = 1 WHERE path = 'c'", []).unwrap();
        assert_eq!(titles(&conn, &rules("all", &[])), ["a", "b", "d"]);
    }

    #[test]
    fn negation_limit_and_sort() {
        let conn = lib();
        let mut r = rules("all", &[("genre", "notContains", "rock")]);
        r.sort_by = Some("year".into());
        r.sort_desc = true;
        r.limit = Some(2);
        assert_eq!(titles(&conn, &r), ["a", "c"]);
    }

    #[test]
    fn date_rules_and_bad_input() {
        let conn = lib();
        assert_eq!(titles(&conn, &rules("all", &[("dateAdded", "inLast", "7")])).len(), 4);
        assert!(titles(&conn, &rules("all", &[("lastPlayed", "inLast", "7")])).is_empty());
        // Unknown fields are rejected rather than interpolated into SQL.
        assert!(evaluate(&conn, &rules("all", &[("title; DROP TABLE tracks", "is", "x")])).is_err());
        assert!(evaluate(&conn, &rules("all", &[("year", "contains", "1")])).is_err());
    }

    #[test]
    fn skip_rules_and_months() {
        let conn = lib();
        let id_of = |p: &str| db::track_id_by_path(&conn, p).unwrap().unwrap();
        let (a, b, c, d) = (id_of("a"), id_of("b"), id_of("c"), id_of("d"));
        let log = |id: &str, tid: i64, dur: f64, heard: f64, reason: &str| {
            conn.execute(
                "INSERT INTO listens (id, track_id, started_at, ended_at, position, duration, heard, reason)
                 VALUES (?1, ?2, 1000, 1000, ?4, ?3, ?4, ?5)",
                rusqlite::params![id, tid, dur, heard, reason],
            )
            .unwrap();
        };
        // a: 2 skips (1 early at 10s, 1 late at 50s)
        log("s1", a, 200.0, 10.0, "next");
        log("s2", a, 200.0, 50.0, "jump");
        // b: 40s track heard 25s (>= 50% threshold) -> play, NOT a skip or early skip
        log("s3", b, 40.0, 25.0, "next");
        // c: 0.5s track skipped at 0s -> early skip
        log("s4", c, 0.5, 0.0, "next");
        // d: stopped at 5s -> not a skip
        log("s5", d, 200.0, 5.0, "stopped");

        assert_eq!(titles(&conn, &rules("all", &[("skipCount", "gt", "0")])), ["a", "c"]);
        assert_eq!(titles(&conn, &rules("all", &[("skipCount", "gt", "1")])), ["a"]);
        assert_eq!(titles(&conn, &rules("all", &[("skipCount", "is", "0")])), ["b", "d"]);
        assert_eq!(titles(&conn, &rules("all", &[("earlySkipCount", "gt", "0")])), ["a", "c"]);
        assert_eq!(titles(&conn, &rules("all", &[("earlySkipCount", "is", "1")])), ["a", "c"]);
        let mut sorted = rules("all", &[("skipCount", "gt", "0")]);
        sorted.sort_by = Some("skipCount".into());
        sorted.sort_desc = true;
        assert_eq!(titles(&conn, &sorted), ["a", "c"]);

        // Months + NULL last_played handling (including huge month counts).
        let now = now_secs();
        conn.execute("UPDATE tracks SET last_played = ?2 WHERE id = ?1", rusqlite::params![a, now - 10 * 86400]).unwrap();
        conn.execute("UPDATE tracks SET last_played = ?2 WHERE id = ?1", rusqlite::params![b, now - 90 * 86400]).unwrap();
        assert_eq!(titles(&conn, &rules("all", &[("lastPlayed", "inLastMonths", "1")])), ["a"]);
        assert_eq!(titles(&conn, &rules("all", &[("lastPlayed", "notInLastMonths", "2")])), ["b", "c", "d"]);
        assert_eq!(titles(&conn, &rules("all", &[("lastPlayed", "inLastMonths", "999999")])), ["a", "b"]);
    }
}
