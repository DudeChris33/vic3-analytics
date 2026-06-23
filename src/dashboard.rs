//! A tiny self-contained analytics dashboard for `analysis.db`.
//!
//! `victoria3-etl dashboard [port]` starts a local HTTP server that serves a
//! single HTML page (an interactive graph builder — hand-rolled SVG charts, no
//! external/CDN dependencies) plus a small JSON API backed by read-only SQLite
//! queries. The page lets the user pick a chart type, a y-axis metric, a time
//! frequency and a set of country tags; the unified `/api/chart` endpoint
//! returns one pre-bucketed `dates` array shared by every series so line,
//! stacked-area and stream charts can all be drawn from the same payload.

use anyhow::{anyhow, Result};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use tiny_http::{Header, Response, Server};

const INDEX_HTML: &str = include_str!("../dashboard/index.html");

/// How a chart metric's country dimension is reached.
#[derive(Clone, Copy, PartialEq)]
enum Join {
    /// No country dimension — a single "World" series (market prices, globals).
    World,
    /// The fact table carries `country_id` directly (fact_country/military/ig/…).
    Direct,
    /// The fact is per-state; join `fact_state` on (snapshot_id, state_id) to get
    /// the country (fact_pop / fact_building).
    ViaState,
}

/// How a whitelisted metric maps to the database. `expr` is a full SQL aggregate
/// expression over the aliased fact table `f` (e.g. `MAX(f.gdp)` or a ratio) and
/// is taken only from this whitelist — never from request input.
struct MetricSpec {
    table: &'static str,
    expr: &'static str,
    join: Join,
    /// Optional `(query-param-name, SQL predicate with one ?)` sub-filter.
    filter: Option<(&'static str, &'static str)>,
    /// Whether the filter predicate needs the `dim_building_type bt` join.
    needs_bt_join: bool,
    /// Raw scatter metric: `expr` is a bare column (no aggregate); `/api/chart`
    /// returns one `{x, y}` point per row instead of a bucketed series.
    raw: bool,
}

/// The single metric whitelist. `/api/chart` routes `metric` through here before
/// building any SQL — column/expression text is never taken from request input.
fn chart_metric(metric: &str) -> Option<MetricSpec> {
    use Join::*;
    let m = |table, expr, join| MetricSpec {
        table,
        expr,
        join,
        filter: None,
        needs_bt_join: false,
        raw: false,
    };
    let mf = |table, expr, join, filter, bt| MetricSpec {
        table,
        expr,
        join,
        filter: Some(filter),
        needs_bt_join: bt,
        raw: false,
    };
    // Raw scatter metric (World, one point per row). `expr` is a bare column.
    let ms = |table, expr| MetricSpec {
        table,
        expr,
        join: World,
        filter: None,
        needs_bt_join: false,
        raw: true,
    };
    Some(match metric {
        // ── Country core (fact_country) ──
        "gdp" => m("fact_country", "MAX(f.gdp)", Direct),
        "population" => m("fact_country", "MAX(f.population)", Direct),
        "literacy" => m("fact_country", "AVG(f.literacy)", Direct),
        "prestige" => m("fact_country", "MAX(f.prestige)", Direct),
        "gold_reserves" => m("fact_country", "MAX(f.gold_reserves)", Direct),
        "avg_sol" => m("fact_country", "AVG(f.avg_sol)", Direct),
        "state_count" => m("fact_country", "MAX(f.state_count)", Direct),
        "industry_ratio" => m("fact_country", "AVG(f.industry_ratio)", Direct),
        "mil_strength" => m("fact_country", "MAX(f.mil_strength)", Direct),
        // ── Country budget / pop_statistics / rankings / tech / events ──
        "weekly_income" => m("fact_country", "MAX(f.weekly_income)", Direct),
        "weekly_expenses" => m("fact_country", "MAX(f.weekly_expenses)", Direct),
        "base_wage" => m("fact_country", "AVG(f.base_wage)", Direct),
        "avg_productivity" => m("fact_country", "AVG(f.avg_productivity)", Direct),
        "credit" => m("fact_country", "MAX(f.credit)", Direct),
        "total_wealth" => m("fact_country", "MAX(f.total_wealth)", Direct),
        "population_lower" => m("fact_country", "MAX(f.population_lower)", Direct),
        "population_middle" => m("fact_country", "MAX(f.population_middle)", Direct),
        "population_upper" => m("fact_country", "MAX(f.population_upper)", Direct),
        "pop_participants" => m("fact_country", "MAX(f.pop_participants)", Direct),
        "primary_pop" => m("fact_country", "MAX(f.primary_pop)", Direct),
        "workforce_salaried" => m("fact_country", "MAX(f.workforce_salaried)", Direct),
        "workforce_laborer" => m("fact_country", "MAX(f.workforce_laborer)", Direct),
        "workforce_subsist" => m("fact_country", "MAX(f.workforce_subsist)", Direct),
        "workforce_unemployed" => m("fact_country", "MAX(f.workforce_unemployed)", Direct),
        "workforce_gov" => m("fact_country", "MAX(f.workforce_gov)", Direct),
        "workforce_military" => m("fact_country", "MAX(f.workforce_military)", Direct),
        "population_radicals" => m("fact_country", "MAX(f.population_radicals)", Direct),
        "population_loyalists" => m("fact_country", "MAX(f.population_loyalists)", Direct),
        "pop_eligible_voters" => m("fact_country", "MAX(f.pop_eligible_voters)", Direct),
        "military_pol_strength" => m("fact_country", "MAX(f.military_pol_strength)", Direct),
        "population_slaves" => m("fact_country", "MAX(f.population_slaves)", Direct),
        "slave_sol" => m("fact_country", "AVG(f.slave_sol)", Direct),
        // Phase 3 (Tier A) headline / budget scalars.
        "infamy" => m("fact_country", "MAX(f.infamy)", Direct),
        "merchant_marine_shortage" => m("fact_country", "MAX(f.merchant_marine_shortage)", Direct),
        "gov_cash_reserves" => m("fact_country", "AVG(f.gov_cash_reserves)", Direct),
        "building_income" => m("fact_country", "MAX(f.building_income)", Direct),
        "building_expense" => m("fact_country", "MAX(f.building_expense)", Direct),
        "ranking_score" => m("fact_country", "MAX(f.ranking_score)", Direct),
        "ranking_prestige" => m("fact_country", "MAX(f.ranking_prestige)", Direct),
        "tech_count" => m("fact_country", "MAX(f.tech_count)", Direct),
        "diplo_play_count" => m("fact_country", "MAX(f.diplo_play_count)", Direct),
        "party_active_count" => m("fact_country", "MAX(f.party_active_count)", Direct),
        "decree_count" => m("fact_country", "MAX(f.decree_count)", Direct),
        "treaty_count" => m("fact_country", "MAX(f.treaty_count)", Direct),
        // ── Military (fact_military) ──
        "army_units" => m("fact_military", "MAX(f.army_units)", Direct),
        "navy_units" => m("fact_military", "MAX(f.navy_units)", Direct),
        "army_power" => m("fact_military", "MAX(f.army_power)", Direct),
        "navy_power" => m("fact_military", "MAX(f.navy_power)", Direct),
        "total_manpower" => m("fact_military", "MAX(f.total_manpower)", Direct),
        "avg_veterancy" => m("fact_military", "AVG(f.avg_veterancy)", Direct),
        "formation_count" => m("fact_military", "MAX(f.formation_count)", Direct),
        "avg_organization" => m("fact_military", "AVG(f.avg_organization)", Direct),
        // ── State (fact_state, country_id direct) ──
        "state_infrastructure" => m("fact_state", "SUM(f.infrastructure)", Direct),
        "state_infrastructure_usage" => m("fact_state", "SUM(f.infrastructure_usage)", Direct),
        "state_trade_capacity" => m("fact_state", "SUM(f.trade_capacity)", Direct),
        "state_trade_capacity_usage" => m("fact_state", "SUM(f.trade_capacity_usage)", Direct),
        "state_wage" => m("fact_state", "AVG(f.wage)", Direct),
        "state_arable_land" => m("fact_state", "SUM(f.arable_land)", Direct),
        "state_devastation" => m("fact_state", "AVG(f.devastation)", Direct),
        "state_colony_progress" => m("fact_state", "AVG(f.colony_progress)", Direct),
        "state_land" => m("fact_state", "SUM(f.land)", Direct),
        "state_bureaucracy_cost" => m("fact_state", "SUM(f.base_pop_bureaucracy_cost)", Direct),
        // ── Interest groups (fact_ig, filter ig_type) ──
        "ig_clout" => mf("fact_ig", "AVG(f.clout)", Direct, ("ig_type", "f.ig_type = ?"), false),
        "ig_political_strength" => {
            mf("fact_ig", "SUM(f.political_strength)", Direct, ("ig_type", "f.ig_type = ?"), false)
        }
        "ig_approval" => {
            mf("fact_ig", "AVG(f.approval)", Direct, ("ig_type", "f.ig_type = ?"), false)
        }
        "ig_in_government" => {
            mf("fact_ig", "SUM(f.in_government)", Direct, ("ig_type", "f.ig_type = ?"), false)
        }
        // ── Companies (fact_company) ──
        "company_count" => m("fact_company", "MAX(f.company_count)", Direct),
        "company_profit" => m("fact_company", "MAX(f.total_profit)", Direct),
        "company_revenue" => m("fact_company", "MAX(f.total_revenue)", Direct),
        // ── Population (fact_pop via state, filter pop_type) ──
        "pop_size" => mf("fact_pop", "SUM(f.pop_size)", ViaState, ("pop_type", "f.pop_type = ?"), false),
        "pop_literate" => {
            mf("fact_pop", "SUM(f.literate)", ViaState, ("pop_type", "f.pop_type = ?"), false)
        }
        "pop_count" => {
            mf("fact_pop", "SUM(f.pop_count)", ViaState, ("pop_type", "f.pop_type = ?"), false)
        }
        "pop_literacy_rate" => mf(
            "fact_pop",
            "SUM(f.literate)*1.0/NULLIF(SUM(f.pop_size),0)",
            ViaState,
            ("pop_type", "f.pop_type = ?"),
            false,
        ),
        "pop_wealth" => {
            mf("fact_pop", "AVG(f.wealth)", ViaState, ("pop_type", "f.pop_type = ?"), false)
        }
        "pop_food_security" => {
            mf("fact_pop", "AVG(f.food_security)", ViaState, ("pop_type", "f.pop_type = ?"), false)
        }
        "pop_political_strength" => mf(
            "fact_pop",
            "SUM(f.political_strength)",
            ViaState,
            ("pop_type", "f.pop_type = ?"),
            false,
        ),
        // ── Buildings (fact_building via state, filter building_type) ──
        "building_levels" => {
            mf("fact_building", "SUM(f.levels)", ViaState, ("building_type", "bt.code = ?"), true)
        }
        "building_count" => mf(
            "fact_building",
            "SUM(f.building_count)",
            ViaState,
            ("building_type", "bt.code = ?"),
            true,
        ),
        "building_profit" => {
            mf("fact_building", "SUM(f.profit)", ViaState, ("building_type", "bt.code = ?"), true)
        }
        "building_staffing" => mf(
            "fact_building",
            "AVG(f.staffing)",
            ViaState,
            ("building_type", "bt.code = ?"),
            true,
        ),
        "building_income_taxes" => mf(
            "fact_building",
            "SUM(f.income_taxes)",
            ViaState,
            ("building_type", "bt.code = ?"),
            true,
        ),
        "building_dividends" => mf(
            "fact_building",
            "SUM(f.dividends)",
            ViaState,
            ("building_type", "bt.code = ?"),
            true,
        ),
        "building_goods_cost" => mf(
            "fact_building",
            "SUM(f.goods_cost)",
            ViaState,
            ("building_type", "bt.code = ?"),
            true,
        ),
        // ── Budget line items (Tier B; filter line_item) ──
        "budget_line" => {
            mf("fact_country_budget", "SUM(f.amount)", Direct, ("line_item", "f.line_item = ?"), false)
        }
        // ── Elections / institutions / diplomacy (Tier C) ──
        "election_confidence" => m("fact_election", "AVG(f.electoral_confidence)", Direct),
        "institution_investment" => mf(
            "fact_institution",
            "SUM(f.investment)",
            Direct,
            ("institution", "f.institution = ?"),
            false,
        ),
        "institution_growth" => mf(
            "fact_institution",
            "AVG(f.growth)",
            Direct,
            ("institution", "f.institution = ?"),
            false,
        ),
        "relation_tension_max" => m("fact_relation", "MAX(f.max_tension)", Direct),
        "relation_tension_avg" => m("fact_relation", "AVG(f.avg_tension)", Direct),
        "war_support_max" => m("fact_war", "MAX(f.max_war_support)", Direct),
        "war_support_avg" => m("fact_war", "AVG(f.avg_war_support)", Direct),
        // ── Battles (Tier C; raw scatter, World) ──
        "battle_attacker_battalions" => ms("fact_battle", "f.attacker_battalions"),
        "battle_defender_battalions" => ms("fact_battle", "f.defender_battalions"),
        "battle_attacker_manpower" => ms("fact_battle", "f.attacker_manpower"),
        "battle_defender_manpower" => ms("fact_battle", "f.defender_manpower"),
        "battle_power_ratio" => ms("fact_battle", "f.power_ratio"),
        // ── World-level: market / straits / cultures / globals ──
        "market_goods_price" => mf(
            "fact_market_price",
            "AVG(f.price)",
            World,
            ("goods_type", "f.goods_id = ?"),
            false,
        ),
        "strait_first_toll" => mf(
            "fact_strait",
            "MAX(f.first_toll_rate)",
            World,
            ("strait_name", "f.strait_definition = ?"),
            false,
        ),
        "strait_second_toll" => mf(
            "fact_strait",
            "MAX(f.second_toll_rate)",
            World,
            ("strait_name", "f.strait_definition = ?"),
            false,
        ),
        "culture_fervor" => mf(
            "fact_culture",
            "AVG(f.current_fervor)",
            World,
            ("culture_name", "f.culture_name = ?"),
            false,
        ),
        "culture_casualties" => mf(
            "fact_culture",
            "MAX(f.war_casualties)",
            World,
            ("culture_name", "f.culture_name = ?"),
            false,
        ),
        "global_num_countries" => m("snapshots", "MAX(f.num_countries)", World),
        "global_wars" => m("snapshots", "MAX(f.cumulative_wars)", World),
        "global_power_blocs" => m("snapshots", "MAX(f.num_power_blocs)", World),
        "global_avg_prestige" => m("snapshots", "AVG(f.avg_prestige)", World),
        "global_highest_prestige" => m("snapshots", "MAX(f.highest_prestige)", World),
        _ => return None,
    })
}

/// Raw scatter endpoint for `raw` metrics (World-level, one point per fact row).
/// Returns `{ metric, scatter: true, points: [{ x, y }, …] }` where `x` is the
/// fractional game year and `y` the bare metric column. An optional whitelisted
/// sub-filter still applies; the column text comes only from the `MetricSpec`.
fn api_scatter(
    conn: &Connection,
    metric: &str,
    spec: &MetricSpec,
    params: &[(String, String)],
) -> Result<Value> {
    let get = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    let mut binds: Vec<String> = Vec::new();
    let mut where_parts: Vec<String> = vec![format!("{} IS NOT NULL", spec.expr)];
    if let Some((param, pred)) = spec.filter {
        if let Some(val) = get(param) {
            if !val.is_empty() {
                where_parts.push(pred.to_string());
                binds.push(val.to_string());
            }
        }
    }
    let where_sql = where_parts.join(" AND ");
    let sql = format!(
        "SELECT s.game_year + (CAST(strftime('%m', s.game_date) AS REAL) - 1) / 12.0 AS x,
                {expr} AS y
         FROM {table} f
         JOIN snapshots s ON s.snapshot_id = f.snapshot_id
         WHERE {where_sql}
         ORDER BY x",
        expr = spec.expr,
        table = spec.table,
    );
    let mut stmt = conn.prepare(&sql)?;
    let points: Vec<Value> = stmt
        .query_map(rusqlite::params_from_iter(binds.iter()), |r| {
            Ok(json!({ "x": r.get::<_, f64>(0)?, "y": r.get::<_, Option<f64>>(1)? }))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(json!({ "metric": metric, "scatter": true, "points": points }))
}

/// SQL expression producing the bucket key for a frequency. The key doubles as
/// the `dates` array element returned to the frontend.
fn bucket_expr(freq: &str) -> &'static str {
    match freq {
        "yearly" => "strftime('%Y', s.game_date)",
        "5yearly" => "CAST(CAST(s.game_year / 5 AS INTEGER) * 5 AS TEXT)",
        // default: monthly
        _ => "strftime('%Y-%m', s.game_date)",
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

    let json_body = match path {
        "/" | "/index.html" => return Ok((INDEX_HTML.to_string(), "text/html; charset=utf-8")),
        "/api/summary" => api_summary(conn)?,
        "/api/tags" => api_tags(conn)?,
        "/api/filters" => api_filters(conn)?,
        "/api/chart" => api_chart(conn, &params)?,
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

/// All country tags ordered by latest GDP (descending). The first 12 are
/// flagged `top12` so the country picker can pre-select a sensible default.
fn api_tags(conn: &Connection) -> Result<Value> {
    let mut stmt = conn.prepare(
        "SELECT c.tag FROM fact_country f JOIN dim_country c ON c.country_id=f.country_id
         WHERE f.snapshot_id=(SELECT MAX(snapshot_id) FROM snapshots)
         ORDER BY f.gdp DESC NULLS LAST",
    )?;
    let tags: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<_>>()?;
    let out: Vec<Value> = tags
        .iter()
        .enumerate()
        .map(|(i, t)| json!({ "tag": t, "top12": i < 12 }))
        .collect();
    Ok(json!({ "tags": out }))
}

/// Distinct values for every filterable dimension, so the frontend can populate
/// its sub-dropdowns without hardcoding. `ig_types` / `strait_names` are empty
/// until those entities are extracted (Phase 2); `goods_codes` is empty until
/// `dim_goods` is populated.
fn api_filters(conn: &Connection) -> Result<Value> {
    let distinct = |sql: &str| -> Result<Vec<String>> {
        let mut stmt = conn.prepare(sql)?;
        let v: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    };
    Ok(json!({
        "pop_types": distinct("SELECT DISTINCT pop_type FROM fact_pop WHERE pop_type<>'' ORDER BY pop_type")?,
        "religions": distinct("SELECT DISTINCT religion FROM fact_pop WHERE religion<>'' ORDER BY religion")?,
        "building_types": distinct("SELECT code FROM dim_building_type ORDER BY code")?,
        // dim_goods is unpopulated; market prices are keyed by raw goods_id.
        "goods_codes": distinct("SELECT DISTINCT CAST(goods_id AS TEXT) FROM fact_market_price ORDER BY goods_id")?,
        "ig_types": distinct("SELECT DISTINCT ig_type FROM fact_ig ORDER BY ig_type")?,
        "strait_names": distinct("SELECT DISTINCT strait_definition FROM fact_strait ORDER BY strait_definition")?,
        "culture_names": distinct("SELECT DISTINCT culture_name FROM fact_culture ORDER BY culture_name")?,
        "budget_lines": distinct("SELECT DISTINCT line_item FROM fact_country_budget ORDER BY line_item")?,
        "institutions": distinct("SELECT DISTINCT institution FROM fact_institution ORDER BY institution")?,
    }))
}

/// The unified time-series endpoint. Returns
/// `{ dates: [bucket, …], series: [{ tag, values: [f64|null, …] }, …] }`
/// where every series is aligned to the shared `dates` array (null where a tag
/// has no data in that bucket). Frequency bucketing is done in SQL; the metric
/// is whitelisted via `chart_metric` so request input never reaches the column.
fn api_chart(conn: &Connection, params: &[(String, String)]) -> Result<Value> {
    let get = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    let metric = get("metric").unwrap_or("gdp");
    let tags_csv = get("tags").unwrap_or("");
    let freq = get("freq").unwrap_or("monthly");

    let spec = chart_metric(metric).ok_or_else(|| anyhow!("unknown metric '{metric}'"))?;
    if spec.raw {
        return api_scatter(conn, metric, &spec, params);
    }
    let bucket = bucket_expr(freq);

    // Country-dimension SQL pieces per join mode.
    let (tag_sel, country_join, use_tags) = match spec.join {
        Join::World => ("'World'", String::new(), false),
        Join::Direct => ("c.tag", "JOIN dim_country c ON c.country_id = f.country_id".into(), true),
        Join::ViaState => (
            "c.tag",
            "JOIN fact_state s2 ON s2.snapshot_id = f.snapshot_id AND s2.state_id = f.state_id \
             JOIN dim_country c ON c.country_id = s2.country_id"
                .into(),
            true,
        ),
    };
    let bt_join = if spec.needs_bt_join {
        "JOIN dim_building_type bt ON bt.building_type_id = f.building_type_id"
    } else {
        ""
    };

    // Bind values in order: tags…, then optional filter value.
    let mut binds: Vec<String> = Vec::new();
    let mut where_parts: Vec<String> = Vec::new();
    let tags: Vec<&str> = tags_csv.split(',').filter(|s| !s.is_empty()).collect();
    if use_tags {
        if tags.is_empty() {
            return Ok(json!({ "metric": metric, "dates": [], "series": [] }));
        }
        let ph = tags.iter().map(|_| "?").collect::<Vec<_>>().join(",");
        where_parts.push(format!("c.tag IN ({ph})"));
        binds.extend(tags.iter().map(|t| t.to_string()));
    }
    if let Some((param, pred)) = spec.filter {
        if let Some(val) = get(param) {
            if !val.is_empty() {
                where_parts.push(pred.to_string());
                binds.push(val.to_string());
            }
        }
    }
    let where_sql = if where_parts.is_empty() { "1=1".into() } else { where_parts.join(" AND ") };

    let sql = format!(
        "SELECT {bucket} AS bucket, {tag_sel} AS tag, {expr} AS val
         FROM {table} f
         JOIN snapshots s ON s.snapshot_id = f.snapshot_id
         {country_join} {bt_join}
         WHERE {where_sql}
         GROUP BY bucket, tag
         ORDER BY bucket",
        expr = spec.expr,
        table = spec.table,
    );

    let mut stmt = conn.prepare(&sql)?;
    let rows: Vec<(String, String, Option<f64>)> = stmt
        .query_map(rusqlite::params_from_iter(binds.iter()), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<f64>>(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;

    // Shared dates array: distinct buckets in sorted (query) order.
    let mut dates: Vec<String> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    for (b, _, _) in &rows {
        if seen.insert(b.as_str()) {
            dates.push(b.clone());
        }
    }
    let date_idx: HashMap<&str, usize> =
        dates.iter().enumerate().map(|(i, d)| (d.as_str(), i)).collect();

    // Series tags: requested tags for per-country joins, else a single "World".
    let series_tags: Vec<String> =
        if use_tags { tags.iter().map(|t| t.to_string()).collect() } else { vec!["World".into()] };

    let mut series = Vec::new();
    for tag in &series_tags {
        let mut values: Vec<Value> = vec![Value::Null; dates.len()];
        let mut any = false;
        for (b, t, v) in &rows {
            if t == tag {
                if let Some(&i) = date_idx.get(b.as_str()) {
                    values[i] = json!(v);
                    any = true;
                }
            }
        }
        if any {
            series.push(json!({ "tag": tag, "values": values }));
        }
    }

    Ok(json!({ "metric": metric, "dates": dates, "series": series }))
}
