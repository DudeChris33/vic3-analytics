//! A self-contained analytics dashboard for `analysis.db`.
//!
//! `victoria3-etl dashboard [port]` serves one HTML page (hand-rolled SVG line
//! charts, no CDN deps) plus a small read-only JSON API. The chart catalog is the
//! set of charts in `chris_testing/wanted_charts.md`.
//!
//! ## Model
//! A chart is one `Metric`, described by four orthogonal fields:
//!   * `scope`  — `Global` (one aggregate line across the whole world) or
//!                `National` (one series per selected country).
//!   * `brk`    — how the metric splits into multiple series: `None`, `PopType`,
//!                `Religion`, `Goods`, or `Cols` (a fixed set of fact columns, e.g.
//!                strata or employment). A `National` metric with a `brk` charts a
//!                single chosen country, split by the breakdown.
//!   * `expr`   — the SQL aggregate over fact alias `f` (the only source of column
//!                text; whitelisted via this catalog).
//!   * `xform`  — an optional post-aggregation transform (`GrowthPct`).
//!
//! ## Bucketing
//! Every query first reduces each time-bucket to its **representative snapshot**
//! (the latest snapshot in the bucket) before aggregating, so global sums are not
//! inflated by the ~12 snapshots a yearly bucket contains.
//!
//! All request input (member keys, campaign, country, freq) is bound; the metric
//! is whitelisted; breakdown SQL comes only from the `Brk`/`Metric` definitions.

use anyhow::{anyhow, Result};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::collections::HashMap;
use tiny_http::{Header, Method, Response, Server};

const INDEX_HTML: &str = include_str!("../dashboard/index.html");

/// A fixed breakdown column of a fact table: `(key, label, column)`.
type Col = (&'static str, &'static str, &'static str);

const STRATA: &[Col] = &[
    ("lower", "Lower", "population_lower"),
    ("middle", "Middle", "population_middle"),
    ("upper", "Upper", "population_upper"),
];
const EMPLOYMENT: &[Col] = &[
    ("salaried", "Salaried", "workforce_salaried"),
    ("subsist", "Subsisting", "workforce_subsist"),
    ("unemployed", "Unemployed", "workforce_unemployed"),
    ("gov", "Government", "workforce_gov"),
    ("military", "Military", "workforce_military"),
    ("laborer", "Laborer", "workforce_laborer"),
];

/// How a metric splits into series.
#[derive(Clone, Copy, PartialEq)]
enum Brk {
    None,
    PopType,
    Religion,
    Goods,
    /// Per-culture rows of `fact_culture` (Global only).
    CultureName,
    /// `fact_pop` split by culture, labelled via `dim_culture`.
    Culture,
    Cols(&'static [Col]),
}

#[derive(Clone, Copy, PartialEq)]
enum Scope {
    Global,
    National,
}

#[derive(Clone, Copy, PartialEq)]
enum Xform {
    Flat,
    GrowthPct,
}

struct Metric {
    id: &'static str,
    label: &'static str,
    group: &'static str,
    scope: Scope,
    brk: Brk,
    table: &'static str,
    expr: &'static str,
    xform: Xform,
}

impl Metric {
    /// The frontend token for what fills the series multi-select.
    fn series_src(&self) -> &'static str {
        match self.brk {
            Brk::Cols(_) => "cols",
            Brk::PopType => "pop_type",
            Brk::Religion => "religion",
            Brk::Goods => "goods",
            Brk::CultureName => "culture_name",
            Brk::Culture => "culture_name",
            Brk::None => match self.scope {
                Scope::Global => "single",
                Scope::National => "country",
            },
        }
    }
    /// A `National` metric broken down charts a single chosen country.
    fn needs_country(&self) -> bool {
        self.scope == Scope::National && self.brk != Brk::None
    }
    /// Whether stacked-area / bar charts are meaningful: additive quantities only.
    /// `Cols` breakdowns (strata/employment populations) are additive; otherwise the
    /// metric must be a plain SUM/COUNT with no ratio (`/`) and no growth transform.
    /// This excludes weighted-average ratios like GDP-per-capita and literacy rate,
    /// whose `expr` starts with `SUM` but contains a `/`.
    fn stackable(&self) -> bool {
        if let Brk::Cols(_) = self.brk {
            return true;
        }
        let e = self.expr.trim_start();
        self.xform == Xform::Flat
            && !e.contains('/')
            && (e.starts_with("SUM") || e.starts_with("COUNT"))
    }
    /// Inline `(key,label)` members for `Cols` metrics (sent to the frontend so it
    /// needn't call `/api/members`).
    fn cols(&self) -> Option<&'static [Col]> {
        match self.brk {
            Brk::Cols(c) => Some(c),
            _ => None,
        }
    }
}

/// The catalog = the wanted-charts set buildable from currently-extracted data.
/// Charts needing not-yet-extracted data (culture labels, IG/movement support,
/// legitimacy, active wars, market orders, per-company) are added as that
/// extraction lands.
fn catalog() -> &'static [Metric] {
    use Brk::*;
    use Scope::*;
    use Xform::*;
    const fn m(
        id: &'static str,
        label: &'static str,
        group: &'static str,
        scope: Scope,
        brk: Brk,
        table: &'static str,
        expr: &'static str,
        xform: Xform,
    ) -> Metric {
        Metric { id, label, group, scope, brk, table, expr, xform }
    }
    static CATALOG: &[Metric] = &[
        // ─────────────── GLOBAL ───────────────
        m("g_gdp", "GDP", "Global · GDP", Global, None, "fact_country", "SUM(f.gdp)", Flat),
        m("g_gdp_growth", "GDP growth %", "Global · GDP", Global, None, "fact_country", "SUM(f.gdp)", GrowthPct),
        m("g_gdp_pc", "GDP per capita", "Global · GDP per capita", Global, None, "fact_country",
          "SUM(f.gdp)*1.0/NULLIF(SUM(f.population),0)", Flat),
        m("g_gdp_pc_growth", "GDP per capita growth %", "Global · GDP per capita", Global, None, "fact_country",
          "SUM(f.gdp)*1.0/NULLIF(SUM(f.population),0)", GrowthPct),
        // Literacy
        m("g_lit", "Literacy rate", "Global · Literacy", Global, None, "fact_pop",
          "SUM(f.literate)*1.0/NULLIF(SUM(f.pop_size),0)", Flat),
        m("g_lit_change", "Literacy rate change %", "Global · Literacy", Global, None, "fact_pop",
          "SUM(f.literate)*1.0/NULLIF(SUM(f.pop_size),0)", GrowthPct),
        m("g_lit_poptype", "Literacy by pop type", "Global · Literacy", Global, PopType, "fact_pop",
          "SUM(f.literate)*1.0/NULLIF(SUM(f.pop_size),0)", Flat),
        m("g_lit_religion", "Literacy by religion", "Global · Literacy", Global, Religion, "fact_pop",
          "SUM(f.literate)*1.0/NULLIF(SUM(f.pop_size),0)", Flat),
        // Standard of living (pop wealth ladder as the SoL measure)
        m("g_sol", "Avg standard of living", "Global · Standard of living", Global, None, "fact_country",
          "SUM(f.avg_sol*f.population)/NULLIF(SUM(f.population),0)", Flat),
        m("g_sol_change", "Avg SoL change %", "Global · Standard of living", Global, None, "fact_country",
          "SUM(f.avg_sol*f.population)/NULLIF(SUM(f.population),0)", GrowthPct),
        m("g_sol_poptype", "SoL by pop type", "Global · Standard of living", Global, PopType, "fact_pop",
          "SUM(f.wealth*f.pop_size)/NULLIF(SUM(f.pop_size),0)", Flat),
        m("g_sol_religion", "SoL by religion", "Global · Standard of living", Global, Religion, "fact_pop",
          "SUM(f.wealth*f.pop_size)/NULLIF(SUM(f.pop_size),0)", Flat),
        // Population
        m("g_pop", "Population", "Global · Population", Global, None, "fact_country", "SUM(f.population)", Flat),
        m("g_pop_growth", "Population growth %", "Global · Population", Global, None, "fact_country", "SUM(f.population)", GrowthPct),
        m("g_pop_poptype", "Population by pop type", "Global · Population", Global, PopType, "fact_pop", "SUM(f.pop_size)", Flat),
        m("g_pop_religion", "Population by religion", "Global · Population", Global, Religion, "fact_pop", "SUM(f.pop_size)", Flat),
        m("g_pop_strata", "Population by strata", "Global · Population", Global, Cols(STRATA), "fact_country", "", Flat),
        // Technology
        m("g_tech_avg", "Avg tech count", "Global · Technology", Global, None, "fact_country", "AVG(f.tech_count)", Flat),
        m("g_tech_high", "Highest tech count", "Global · Technology", Global, None, "fact_country", "MAX(f.tech_count)", Flat),
        // Conflict
        m("g_active_wars", "Active wars", "Global · Conflict", Global, None, "snapshots", "MAX(f.active_wars)", Flat),
        m("g_battles", "Battles", "Global · Conflict", Global, None, "fact_battle", "COUNT(DISTINCT f.battle_id)", Flat),
        m("g_casualties", "Casualties", "Global · Conflict", Global, None, "fact_culture", "SUM(f.war_casualties)", Flat),
        m("g_casualties_culture", "Casualties by culture", "Global · Conflict", Global, CultureName, "fact_culture", "SUM(f.war_casualties)", Flat),
        // By culture (fact_pop split via dim_culture)
        m("g_pop_culture", "Population by culture", "Global · Population", Global, Culture, "fact_pop", "SUM(f.pop_size)", Flat),
        m("g_lit_culture", "Literacy by culture", "Global · Literacy", Global, Culture, "fact_pop",
          "SUM(f.literate)*1.0/NULLIF(SUM(f.pop_size),0)", Flat),
        m("g_sol_culture", "SoL by culture", "Global · Standard of living", Global, Culture, "fact_pop",
          "SUM(f.wealth*f.pop_size)/NULLIF(SUM(f.pop_size),0)", Flat),
        // World market
        m("g_price_goods", "Goods price", "Global · World market", Global, Goods, "fact_market_price", "AVG(f.price)", Flat),
        // ─────────────── NATIONAL (series = country) ───────────────
        m("n_infamy", "Infamy", "National · Standing", National, None, "fact_country", "MAX(f.infamy)", Flat),
        m("n_prestige", "Prestige", "National · Standing", National, None, "fact_country", "MAX(f.prestige)", Flat),
        m("n_legitimacy", "Legitimacy", "National · Standing", National, None, "fact_country", "MAX(f.legitimacy)", Flat),
        m("n_tech", "Tech count", "National · Standing", National, None, "fact_country", "MAX(f.tech_count)", Flat),
        // Budget
        m("n_income", "Income", "National · Budget", National, None, "fact_country", "MAX(f.weekly_income)", Flat),
        m("n_expense", "Expense", "National · Budget", National, None, "fact_country", "MAX(f.weekly_expenses)", Flat),
        m("n_basewage", "Base wage", "National · Budget", National, None, "fact_country", "AVG(f.base_wage)", Flat),
        m("n_productivity", "Avg productivity", "National · Budget", National, None, "fact_country", "AVG(f.avg_productivity)", Flat),
        m("n_treasury", "Treasury", "National · Budget", National, None, "fact_country", "MAX(f.gold_reserves)", Flat),
        // GDP
        m("n_gdp", "GDP", "National · GDP", National, None, "fact_country", "MAX(f.gdp)", Flat),
        m("n_gdp_growth", "GDP growth %", "National · GDP", National, None, "fact_country", "MAX(f.gdp)", GrowthPct),
        m("n_gdp_pc", "GDP per capita", "National · GDP per capita", National, None, "fact_country",
          "MAX(f.gdp)*1.0/NULLIF(MAX(f.population),0)", Flat),
        m("n_gdp_pc_growth", "GDP per capita growth %", "National · GDP per capita", National, None, "fact_country",
          "MAX(f.gdp)*1.0/NULLIF(MAX(f.population),0)", GrowthPct),
        // Literacy
        m("n_lit", "Literacy rate", "National · Literacy", National, None, "fact_country", "AVG(f.literacy)", Flat),
        m("n_lit_change", "Literacy rate change %", "National · Literacy", National, None, "fact_country", "AVG(f.literacy)", GrowthPct),
        m("n_lit_poptype", "Literacy by pop type", "National · Literacy", National, PopType, "fact_pop",
          "SUM(f.literate)*1.0/NULLIF(SUM(f.pop_size),0)", Flat),
        m("n_lit_religion", "Literacy by religion", "National · Literacy", National, Religion, "fact_pop",
          "SUM(f.literate)*1.0/NULLIF(SUM(f.pop_size),0)", Flat),
        // Standard of living
        m("n_sol", "Avg standard of living", "National · Standard of living", National, None, "fact_country", "AVG(f.avg_sol)", Flat),
        m("n_sol_change", "Avg SoL change %", "National · Standard of living", National, None, "fact_country", "AVG(f.avg_sol)", GrowthPct),
        m("n_sol_poptype", "SoL by pop type", "National · Standard of living", National, PopType, "fact_pop",
          "SUM(f.wealth*f.pop_size)/NULLIF(SUM(f.pop_size),0)", Flat),
        m("n_sol_religion", "SoL by religion", "National · Standard of living", National, Religion, "fact_pop",
          "SUM(f.wealth*f.pop_size)/NULLIF(SUM(f.pop_size),0)", Flat),
        // Population
        m("n_pop", "Population", "National · Population", National, None, "fact_country", "MAX(f.population)", Flat),
        m("n_pop_growth", "Population growth %", "National · Population", National, None, "fact_country", "MAX(f.population)", GrowthPct),
        m("n_pop_strata", "Population by strata", "National · Population", National, Cols(STRATA), "fact_country", "", Flat),
        m("n_pop_employment", "Population by employment", "National · Population", National, Cols(EMPLOYMENT), "fact_country", "", Flat),
        m("n_pop_poptype", "Population by pop type", "National · Population", National, PopType, "fact_pop", "SUM(f.pop_size)", Flat),
        m("n_pop_religion", "Population by religion", "National · Population", National, Religion, "fact_pop", "SUM(f.pop_size)", Flat),
        m("n_pop_culture", "Population by culture", "National · Population", National, Culture, "fact_pop", "SUM(f.pop_size)", Flat),
        m("n_lit_culture", "Literacy by culture", "National · Literacy", National, Culture, "fact_pop",
          "SUM(f.literate)*1.0/NULLIF(SUM(f.pop_size),0)", Flat),
        m("n_sol_culture", "SoL by culture", "National · Standard of living", National, Culture, "fact_pop",
          "SUM(f.wealth*f.pop_size)/NULLIF(SUM(f.pop_size),0)", Flat),
    ];
    CATALOG
}

fn find_metric(id: &str) -> Option<&'static Metric> {
    catalog().iter().find(|m| m.id == id)
}

/// SQL expression producing a bucket key from `snapshots s`. Doubles as the
/// `dates` array element returned to the frontend.
fn bucket_expr(freq: &str) -> &'static str {
    match freq {
        "monthly" => "strftime('%Y-%m', s.game_date)",
        "5yearly" => "CAST(CAST(s.game_year / 5 AS INTEGER) * 5 AS TEXT)",
        _ => "strftime('%Y', s.game_date)", // yearly
    }
}

pub fn serve(db_path: &str, port: u16) -> Result<()> {
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| anyhow!("opening {db_path} read-only: {e}"))?;

    // Saved views persist in a sibling JSON file (NOT the read-only DB). The
    // tiny_http loop is single-threaded, so file read-modify-write needs no lock.
    let views_path = format!("{db_path}.views.json");

    let server = Server::http(("127.0.0.1", port)).map_err(|e| anyhow!("binding port {port}: {e}"))?;
    println!("dashboard running at http://127.0.0.1:{port}  (Ctrl-C to stop)");

    for mut req in server.incoming_requests() {
        let url = req.url().to_string();
        let method = req.method().clone();
        let mut body = String::new();
        if matches!(method, Method::Post | Method::Delete) {
            let _ = req.as_reader().read_to_string(&mut body);
        }
        let (out, content_type) = match handle(&conn, &views_path, &method, &url, &body) {
            Ok(pair) => pair,
            Err(e) => (json!({ "error": e.to_string() }).to_string(), "application/json"),
        };
        let header = Header::from_bytes(&b"Content-Type"[..], content_type.as_bytes()).unwrap();
        let _ = req.respond(Response::from_string(out).with_header(header));
    }
    Ok(())
}

fn handle(
    conn: &Connection,
    views_path: &str,
    method: &Method,
    url: &str,
    body: &str,
) -> Result<(String, &'static str)> {
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let params = parse_query(query);
    let json_body = match (method, path) {
        (Method::Get, "/") | (Method::Get, "/index.html") => {
            return Ok((INDEX_HTML.to_string(), "text/html; charset=utf-8"))
        }
        (Method::Get, "/api/metrics") => api_metrics(),
        (Method::Get, "/api/campaigns") => api_campaigns(conn)?,
        (Method::Get, "/api/members") => api_members(conn, &params)?,
        (Method::Get, "/api/chart") => api_chart(conn, &params)?,
        (Method::Get, "/api/views") => json!({ "views": read_views(views_path) }),
        (Method::Post, "/api/views") => views_post(views_path, body)?,
        (Method::Delete, "/api/views") => views_delete(views_path, &params)?,
        _ => return Ok((json!({ "error": "not found" }).to_string(), "application/json")),
    };
    Ok((json_body.to_string(), "application/json"))
}

// ───────────────────────── Saved views (sidecar JSON) ─────────────────────────
// Persisted in a file beside the DB so the dashboard's DB connection stays
// read-only. A view is an opaque chart-state object; the server only assigns ids.
// Missing or corrupt file ⇒ empty list (never an error).

fn read_views(path: &str) -> Vec<Value> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
}

fn write_views(path: &str, views: &[Value]) -> Result<()> {
    std::fs::write(path, serde_json::to_string_pretty(&json!(views))?)?;
    Ok(())
}

fn views_post(path: &str, body: &str) -> Result<Value> {
    let mut view: Value = serde_json::from_str(body).map_err(|e| anyhow!("bad view json: {e}"))?;
    let mut views = read_views(path);
    let next_id = views.iter().filter_map(|v| v["id"].as_i64()).max().unwrap_or(0) + 1;
    view["id"] = json!(next_id);
    views.push(view.clone());
    write_views(path, &views)?;
    Ok(view)
}

fn views_delete(path: &str, params: &[(String, String)]) -> Result<Value> {
    let id: i64 = get(params, "id")
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| anyhow!("missing or bad view id"))?;
    let mut views = read_views(path);
    views.retain(|v| v["id"].as_i64() != Some(id));
    write_views(path, &views)?;
    Ok(json!({ "ok": true }))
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

fn get<'a>(params: &'a [(String, String)], k: &str) -> Option<&'a str> {
    params.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
}

fn api_metrics() -> Value {
    let metrics: Vec<Value> = catalog()
        .iter()
        .map(|m| {
            let mut v = json!({
                "id": m.id, "label": m.label, "group": m.group,
                "scope": if m.scope == Scope::Global { "global" } else { "national" },
                "src": m.series_src(),
                "needs_country": m.needs_country(),
                "stackable": m.stackable(),
            });
            if let Some(cols) = m.cols() {
                v["members"] = Value::Array(
                    cols.iter().map(|(k, l, _)| json!({ "key": k, "label": l })).collect(),
                );
            }
            v
        })
        .collect();
    json!({ "metrics": metrics })
}

fn api_campaigns(conn: &Connection) -> Result<Value> {
    let mut stmt = conn.prepare(
        "SELECT dc.campaign_id, dc.name, MIN(s.game_year), MAX(s.game_year), COUNT(s.snapshot_id)
         FROM dim_campaign dc LEFT JOIN snapshots s ON s.campaign_id = dc.campaign_id
         GROUP BY dc.campaign_id ORDER BY dc.campaign_id",
    )?;
    let rows: Vec<Value> = stmt
        .query_map([], |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?, "name": r.get::<_, Option<String>>(1)?,
                "year_min": r.get::<_, Option<i64>>(2)?, "year_max": r.get::<_, Option<i64>>(3)?,
                "snapshots": r.get::<_, i64>(4)?,
            }))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(json!({ "campaigns": rows }))
}

fn default_campaign(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("SELECT MIN(campaign_id) FROM dim_campaign", [], |r| r.get(0))?)
}

fn campaign_param(conn: &Connection, params: &[(String, String)]) -> Result<i64> {
    match get(params, "campaign").and_then(|v| v.parse::<i64>().ok()) {
        Some(c) => Ok(c),
        None => default_campaign(conn),
    }
}

/// Members `[{key,label}]` for a series source, campaign-scoped. `country` lists
/// tags (by GDP); `pop_type`/`religion`/`goods` list the breakdown categories.
fn api_members(conn: &Connection, params: &[(String, String)]) -> Result<Value> {
    let src = get(params, "src").unwrap_or("country");
    let campaign = campaign_param(conn, params)?;
    let sql = match src {
        "country" => {
            "SELECT d.tag, d.tag FROM fact_country f
             JOIN snapshots s ON s.snapshot_id = f.snapshot_id
             JOIN dim_country d ON d.country_id = f.country_id
             WHERE s.campaign_id = ? GROUP BY d.tag ORDER BY MAX(f.gdp) DESC NULLS LAST"
        }
        "pop_type" => {
            "SELECT DISTINCT f.pop_type, f.pop_type FROM fact_pop f
             JOIN snapshots s ON s.snapshot_id = f.snapshot_id
             WHERE s.campaign_id = ? AND f.pop_type <> '' ORDER BY f.pop_type"
        }
        "religion" => {
            "SELECT DISTINCT f.religion, f.religion FROM fact_pop f
             JOIN snapshots s ON s.snapshot_id = f.snapshot_id
             WHERE s.campaign_id = ? AND f.religion <> '' ORDER BY f.religion"
        }
        "goods" => {
            "SELECT DISTINCT CAST(f.goods_id AS TEXT), 'goods #' || f.goods_id FROM fact_market_price f
             JOIN snapshots s ON s.snapshot_id = f.snapshot_id
             WHERE s.campaign_id = ? ORDER BY f.goods_id"
        }
        "culture_name" => {
            "SELECT DISTINCT f.culture_name, f.culture_name FROM fact_culture f
             JOIN snapshots s ON s.snapshot_id = f.snapshot_id
             WHERE s.campaign_id = ? AND f.culture_name <> '' ORDER BY f.culture_name"
        }
        _ => return Ok(json!({ "src": src, "members": [json!({"key":"Global","label":"World"})] })),
    };
    let mut stmt = conn.prepare(sql)?;
    let members: Vec<Value> = {
        let rows: Vec<Value> = stmt
            .query_map([campaign], |r| {
                Ok(json!({ "key": r.get::<_, String>(0)?, "label": r.get::<_, String>(1)? }))
            })?
            .collect::<rusqlite::Result<_>>()?;
        rows
    };
    Ok(json!({ "src": src, "members": members }))
}

/// A `(key, label)` series row plus its bucketed values. Built during the pivot.
struct Series {
    key: String,
    label: String,
    values: Vec<Value>,
}

/// The chart endpoint. Returns `{ metric, dates, series:[{key,label,values}] }`.
fn api_chart(conn: &Connection, params: &[(String, String)]) -> Result<Value> {
    let metric_id = get(params, "metric").unwrap_or("g_gdp");
    let metric = find_metric(metric_id).ok_or_else(|| anyhow!("unknown metric '{metric_id}'"))?;
    let freq = get(params, "freq").unwrap_or("yearly");
    let campaign = campaign_param(conn, params)?;
    let bucket = bucket_expr(freq);
    let members: Vec<&str> =
        get(params, "members").unwrap_or("").split(',').filter(|s| !s.is_empty()).collect();
    let country = get(params, "country").unwrap_or("");

    // Per-bucket representative snapshot: the latest snapshot in each bucket. All
    // aggregation happens against just that snapshot, so global sums aren't
    // inflated by the multiple snapshots a bucket contains.
    let rep = format!(
        "(SELECT {bucket} AS b, MAX(s.snapshot_id) AS sid FROM snapshots s WHERE s.campaign_id = ? GROUP BY {bucket})"
    );

    let (dates, series) = if let Brk::Cols(cols) = metric.brk {
        cols_chart(conn, metric, cols, &rep, campaign, &members, country)?
    } else {
        keyed_chart(conn, metric, &rep, campaign, &members, country)?
    };

    let series: Vec<Value> = series
        .into_iter()
        .map(|s| {
            let values = apply_xform(metric.xform, s.values);
            json!({ "key": s.key, "label": s.label, "values": values })
        })
        .collect();
    Ok(json!({ "metric": metric_id, "dates": dates, "series": series }))
}

/// Build the per-bucket distinct dates and the index map from a sorted bucket list.
fn date_index(dates: &[String]) -> HashMap<String, usize> {
    dates.iter().enumerate().map(|(i, d)| (d.clone(), i)).collect()
}

/// Keyed breakdowns (`None`/`PopType`/`Religion`/`Goods`): one SELECT yielding
/// `(bucket, key, value)`, pivoted into one series per key.
fn keyed_chart(
    conn: &Connection,
    metric: &Metric,
    rep: &str,
    campaign: i64,
    members: &[&str],
    country: &str,
) -> Result<(Vec<String>, Vec<Series>)> {
    let mut binds: Vec<String> = vec![campaign.to_string()];
    let mut joins = String::new();
    let mut wheres: Vec<String> = Vec::new();

    // Series key + the country/member scoping, per (scope, brk).
    let key_expr: String = match (metric.scope, metric.brk) {
        (Scope::Global, Brk::None) => "'Global'".into(),
        (Scope::National, Brk::None) => {
            joins.push_str(" JOIN dim_country d ON d.country_id = f.country_id");
            if !members.is_empty() {
                wheres.push(format!("d.tag IN ({})", placeholders(members.len())));
                binds.extend(members.iter().map(|s| s.to_string()));
            }
            "d.tag".into()
        }
        (scope, brk) => {
            // A breakdown by pop type / religion / goods.
            let kcol = match brk {
                Brk::PopType => "f.pop_type",
                Brk::Religion => "f.religion",
                Brk::Goods => "CAST(f.goods_id AS TEXT)",
                Brk::CultureName => "f.culture_name",
                Brk::Culture => "dc.code",
                _ => unreachable!(),
            };
            if brk == Brk::Culture {
                joins.push_str(" JOIN dim_culture dc ON dc.culture_id = f.culture_id");
            }
            // National breakdown charts a single country: roll pop facts up via fact_state.
            if scope == Scope::National {
                joins.push_str(
                    " JOIN fact_state fs ON fs.snapshot_id = f.snapshot_id AND fs.state_id = f.state_id",
                );
                wheres.push("fs.country_id = (SELECT country_id FROM dim_country WHERE tag = ?)".into());
                binds.push(country.to_string());
            }
            if !members.is_empty() {
                wheres.push(format!("{kcol} IN ({})", placeholders(members.len())));
                binds.extend(members.iter().map(|s| s.to_string()));
            }
            kcol.to_string()
        }
    };

    let where_sql = if wheres.is_empty() { String::new() } else { format!("WHERE {}", wheres.join(" AND ")) };
    let sql = format!(
        "SELECT rep.b AS bucket, {key_expr} AS k, {expr} AS val
         FROM {table} f JOIN {rep} rep ON rep.sid = f.snapshot_id
         {joins} {where_sql}
         GROUP BY rep.b, k ORDER BY rep.b",
        expr = metric.expr,
        table = metric.table,
    );

    let mut stmt = conn.prepare(&sql)?;
    let rows: Vec<(String, String, Option<f64>)> = stmt
        .query_map(rusqlite::params_from_iter(binds.iter()), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<f64>>(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;

    let mut dates: Vec<String> = Vec::new();
    for (b, _, _) in &rows {
        if dates.last().map(|d| d != b).unwrap_or(true) {
            dates.push(b.clone());
        }
    }
    let idx = date_index(&dates);
    let mut order: Vec<String> = Vec::new();
    let mut map: HashMap<String, Vec<Value>> = HashMap::new();
    for (b, k, v) in &rows {
        let entry = map.entry(k.clone()).or_insert_with(|| {
            order.push(k.clone());
            vec![Value::Null; dates.len()]
        });
        if let Some(&i) = idx.get(b) {
            entry[i] = json!(v);
        }
    }
    let series = order
        .iter()
        .map(|k| Series { key: k.clone(), label: k.clone(), values: map.remove(k).unwrap() })
        .collect();
    Ok((dates, series))
}

/// `Cols` breakdowns (strata / employment): one series per selected fact column,
/// summed (Global) or taken per chosen country (National).
fn cols_chart(
    conn: &Connection,
    metric: &Metric,
    cols: &'static [Col],
    rep: &str,
    campaign: i64,
    members: &[&str],
    country: &str,
) -> Result<(Vec<String>, Vec<Series>)> {
    // Selected columns (all if none chosen), preserving catalog order.
    let chosen: Vec<&Col> = cols
        .iter()
        .filter(|(k, _, _)| members.is_empty() || members.contains(k))
        .collect();
    if chosen.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let agg = if metric.scope == Scope::Global { "SUM" } else { "MAX" };
    let selects: String = chosen
        .iter()
        .enumerate()
        .map(|(i, (_, _, col))| format!("{agg}(f.{col}) AS c{i}"))
        .collect::<Vec<_>>()
        .join(", ");

    let mut binds: Vec<String> = vec![campaign.to_string()];
    let mut where_sql = String::new();
    if metric.scope == Scope::National {
        where_sql = "JOIN dim_country d ON d.country_id = f.country_id WHERE d.tag = ?".into();
        binds.push(country.to_string());
    }
    let sql = format!(
        "SELECT rep.b AS bucket, {selects}
         FROM {table} f JOIN {rep} rep ON rep.sid = f.snapshot_id
         {where_sql}
         GROUP BY rep.b ORDER BY rep.b",
        table = metric.table,
    );

    let n = chosen.len();
    let mut stmt = conn.prepare(&sql)?;
    let mut dates: Vec<String> = Vec::new();
    let mut series: Vec<Series> = chosen
        .iter()
        .map(|(k, l, _)| Series { key: k.to_string(), label: l.to_string(), values: Vec::new() })
        .collect();
    let mut rows = stmt.query(rusqlite::params_from_iter(binds.iter()))?;
    while let Some(row) = rows.next()? {
        dates.push(row.get::<_, String>(0)?);
        for (i, s) in series.iter_mut().enumerate().take(n) {
            s.values.push(json!(row.get::<_, Option<f64>>(i + 1)?));
        }
    }
    Ok((dates, series))
}

/// Apply a post-aggregation transform to one series' values.
fn apply_xform(xform: Xform, values: Vec<Value>) -> Vec<Value> {
    match xform {
        Xform::Flat => values,
        Xform::GrowthPct => {
            let nums: Vec<Option<f64>> = values.iter().map(|v| v.as_f64()).collect();
            nums.iter()
                .enumerate()
                .map(|(i, cur)| match (i, cur, i.checked_sub(1).and_then(|j| nums[j])) {
                    (0, _, _) => Value::Null,
                    (_, Some(c), Some(p)) if p != 0.0 => json!((c - p) / p.abs() * 100.0),
                    _ => Value::Null,
                })
                .collect()
        }
    }
}

fn placeholders(n: usize) -> String {
    std::iter::repeat("?").take(n).collect::<Vec<_>>().join(",")
}
