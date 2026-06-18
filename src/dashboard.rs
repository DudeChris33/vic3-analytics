//! A tiny self-contained analytics dashboard for `analysis.db`.
//!
//! `victoria3-etl dashboard [port]` starts a local HTTP server that serves a
//! single HTML page (interactive SVG charts, no external/CDN dependencies) plus
//! a small JSON API backed by read-only SQLite queries.

use anyhow::{anyhow, Result};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use tiny_http::{Header, Response, Server};

const INDEX_HTML: &str = include_str!("../dashboard/index.html");

/// Country-level metrics that map directly to a `fact_country` column.
fn country_metric_col(metric: &str) -> Option<&'static str> {
    match metric {
        "gdp" => Some("gdp"),
        "population" => Some("population"),
        "prestige" => Some("prestige"),
        "literacy" => Some("literacy"),
        "avg_sol" => Some("avg_sol"),
        "gold_reserves" => Some("gold_reserves"),
        _ => None,
    }
}

/// Military metrics that map to a `fact_military` column.
fn military_metric_col(metric: &str) -> Option<&'static str> {
    match metric {
        "army_units" => Some("army_units"),
        "navy_units" => Some("navy_units"),
        "army_power" => Some("army_power"),
        "navy_power" => Some("navy_power"),
        _ => None,
    }
}

pub fn serve(db_path: &str, port: u16) -> Result<()> {
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| anyhow!("opening {db_path} read-only: {e}"))?;

    let server = Server::http(("127.0.0.1", port)).map_err(|e| anyhow!("binding port {port}: {e}"))?;
    println!("dashboard running at http://127.0.0.1:{port}  (Ctrl-C to stop)");

    for req in server.incoming_requests() {
        let url = req.url().to_string();
        let (body, content_type) = match handle(&conn, &url) {
            Ok(pair) => pair,
            Err(e) => (json!({ "error": e.to_string() }).to_string(), "application/json"),
        };
        let header = Header::from_bytes(&b"Content-Type"[..], content_type.as_bytes()).unwrap();
        let _ = req.respond(Response::from_string(body).with_header(header));
    }
    Ok(())
}

/// Route a request to HTML or a JSON API handler.
fn handle(conn: &Connection, url: &str) -> Result<(String, &'static str)> {
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let params = parse_query(query);
    let get = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());

    let json_body = match path {
        "/" | "/index.html" => return Ok((INDEX_HTML.to_string(), "text/html; charset=utf-8")),
        "/api/summary" => api_summary(conn)?,
        "/api/tags" => api_tags(conn)?,
        "/api/timeline" => api_timeline(conn, get("metric").unwrap_or("gdp"), get("tags").unwrap_or(""))?,
        "/api/rankings" => api_rankings(conn, get("metric").unwrap_or("gdp"))?,
        "/api/industrialization" => api_industrialization(conn)?,
        "/api/demographics" => api_demographics(conn)?,
        "/api/military" => api_military(conn)?,
        _ => return Ok((json!({ "error": "not found" }).to_string(), "application/json")),
    };
    Ok((json_body.to_string(), "application/json"))
}

fn parse_query(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|s| !s.is_empty())
        .map(|kv| {
            let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
            (k.to_string(), urldecode(v))
        })
        .collect()
}

fn urldecode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                if let Ok(b) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                    out.push(b as char);
                    i += 3;
                    continue;
                }
                out.push('%');
                i += 1;
            }
            b'+' => {
                out.push(' ');
                i += 1;
            }
            c => {
                out.push(c as char);
                i += 1;
            }
        }
    }
    out
}

fn api_summary(conn: &Connection) -> Result<Value> {
    let row = conn.query_row(
        "SELECT
            (SELECT COUNT(*) FROM snapshots),
            (SELECT MIN(game_year) FROM snapshots),
            (SELECT MAX(game_year) FROM snapshots),
            (SELECT COUNT(*) FROM dim_country),
            (SELECT COUNT(*) FROM fact_country),
            (SELECT COUNT(*) FROM fact_building),
            (SELECT COUNT(*) FROM fact_pop),
            (SELECT COUNT(*) FROM fact_law)",
        [],
        |r| {
            Ok(json!({
                "snapshots": r.get::<_, i64>(0)?,
                "year_min": r.get::<_, Option<i64>>(1)?,
                "year_max": r.get::<_, Option<i64>>(2)?,
                "countries": r.get::<_, i64>(3)?,
                "fact_country": r.get::<_, i64>(4)?,
                "fact_building": r.get::<_, i64>(5)?,
                "fact_pop": r.get::<_, i64>(6)?,
                "fact_law": r.get::<_, i64>(7)?,
            }))
        },
    )?;
    Ok(row)
}

/// The top 12 countries by latest GDP — the default selection for charts.
fn api_tags(conn: &Connection) -> Result<Value> {
    let mut stmt = conn.prepare(
        "SELECT c.tag FROM fact_country f JOIN dim_country c ON c.country_id=f.country_id
         WHERE f.snapshot_id=(SELECT MAX(snapshot_id) FROM snapshots)
         ORDER BY f.gdp DESC NULLS LAST LIMIT 12",
    )?;
    let tags: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(json!({ "tags": tags }))
}

fn api_timeline(conn: &Connection, metric: &str, tags_csv: &str) -> Result<Value> {
    let tags: Vec<&str> = tags_csv.split(',').filter(|s| !s.is_empty()).collect();
    let (table, col) = if let Some(c) = country_metric_col(metric) {
        ("fact_country", c)
    } else if let Some(c) = military_metric_col(metric) {
        ("fact_military", c)
    } else {
        return Err(anyhow!("unknown metric '{metric}'"));
    };

    let sql = format!(
        "SELECT s.game_date, f.{col} FROM {table} f
         JOIN snapshots s ON s.snapshot_id=f.snapshot_id
         JOIN dim_country c ON c.country_id=f.country_id
         WHERE c.tag = ?1 ORDER BY s.game_date"
    );
    let mut stmt = conn.prepare(&sql)?;

    let mut series = Vec::new();
    for tag in tags {
        let points: Vec<Value> = stmt
            .query_map([tag], |r| {
                Ok(json!([r.get::<_, String>(0)?, r.get::<_, Option<f64>>(1)?]))
            })?
            .collect::<rusqlite::Result<_>>()?;
        series.push(json!({ "tag": tag, "points": points }));
    }
    Ok(json!({ "metric": metric, "series": series }))
}

fn api_rankings(conn: &Connection, metric: &str) -> Result<Value> {
    let (table, col) = if let Some(c) = country_metric_col(metric) {
        ("fact_country", c)
    } else if let Some(c) = military_metric_col(metric) {
        ("fact_military", c)
    } else {
        return Err(anyhow!("unknown metric '{metric}'"));
    };
    let sql = format!(
        "SELECT c.tag, f.{col} FROM {table} f JOIN dim_country c ON c.country_id=f.country_id
         WHERE f.snapshot_id=(SELECT MAX(snapshot_id) FROM snapshots) AND f.{col} IS NOT NULL
         ORDER BY f.{col} DESC LIMIT 15"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows: Vec<Value> = stmt
        .query_map([], |r| Ok(json!([r.get::<_, String>(0)?, r.get::<_, f64>(1)?])))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(json!({ "metric": metric, "rows": rows }))
}

fn api_industrialization(conn: &Connection) -> Result<Value> {
    let mut stmt = conn.prepare(
        "SELECT bt.code, SUM(f.levels) lv FROM fact_building f
         JOIN dim_building_type bt ON bt.building_type_id=f.building_type_id
         WHERE f.snapshot_id=(SELECT MAX(snapshot_id) FROM snapshots)
         GROUP BY bt.code ORDER BY lv DESC LIMIT 12",
    )?;
    let rows: Vec<Value> = stmt
        .query_map([], |r| Ok(json!([r.get::<_, String>(0)?, r.get::<_, i64>(1)?])))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(json!({ "rows": rows }))
}

fn api_demographics(conn: &Connection) -> Result<Value> {
    let mut stmt = conn.prepare(
        "SELECT religion, SUM(pop_size) sz FROM fact_pop
         WHERE snapshot_id=(SELECT MAX(snapshot_id) FROM snapshots) AND religion <> ''
         GROUP BY religion ORDER BY sz DESC LIMIT 12",
    )?;
    let rows: Vec<Value> = stmt
        .query_map([], |r| Ok(json!([r.get::<_, String>(0)?, r.get::<_, f64>(1)?])))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(json!({ "rows": rows }))
}

fn api_military(conn: &Connection) -> Result<Value> {
    let mut stmt = conn.prepare(
        "SELECT c.tag, m.army_units, m.navy_units FROM fact_military m
         JOIN dim_country c ON c.country_id=m.country_id
         WHERE m.snapshot_id=(SELECT MAX(snapshot_id) FROM snapshots)
         ORDER BY (m.army_units + m.navy_units) DESC LIMIT 12",
    )?;
    let rows: Vec<Value> = stmt
        .query_map([], |r| {
            Ok(json!([r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?]))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(json!({ "rows": rows }))
}
